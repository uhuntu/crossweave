//! Replays golden outputs recorded on Linux (see tests/fixtures/README.md) and drives
//! POSIX sh fake tools, so it runs on Unix only.
#![cfg(unix)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use cw_core::codexpkg::{repoint_current, safe_extract, validate_package};
use serde_json::{json, Value};

mod common;
use common::{install_sh, Golden};

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}


struct TestEnv {
    root: PathBuf,
    home: PathBuf,
    mock_bin: PathBuf,
    sys_bin: PathBuf,
    work: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cw_stage5a_{tag}_{nanos}"));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let mock_bin = root.join("mock_bin");
        let sys_bin = root.join("sys_bin");
        let work = root.join("board");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&mock_bin).unwrap();
        fs::create_dir_all(&sys_bin).unwrap();
        fs::create_dir_all(&work).unwrap();
        for tool in ["env", "sh", "echo", "cat", "sed", "awk"] {
            for dir in ["/usr/bin", "/bin"] {
                let candidate = Path::new(dir).join(tool);
                if candidate.exists() {
                    let _ = symlink(&candidate, sys_bin.join(tool));
                    break;
                }
            }
        }
        Self {
            root,
            home,
            mock_bin,
            sys_bin,
            work,
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn path_with_mock(mock_bin: &Path) -> String {
    let orig = std::env::var("PATH").unwrap_or_default();
    format!("{}:{orig}", mock_bin.display())
}

fn isolated_path(env: &TestEnv) -> String {
    format!("{}:{}", env.mock_bin.display(), env.sys_bin.display())
}

fn run_rust(env: &TestEnv, args: &[&str], extra_envs: &[(&str, &str)], iso_path: bool) -> Output {
    let mut cmd = Command::new(cw_bin());
    cmd.args(args)
        .current_dir(&env.work)
        .env("HOME", &env.home)
        .env(
            "PATH",
            if iso_path {
                isolated_path(env)
            } else {
                path_with_mock(&env.mock_bin)
            },
        )
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("CW_AUTO", "off")
        .env("CW_CONTEXT", "off")
        .env("TZ", "UTC")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("MISE_DATA_DIR")
        .env_remove("HERDR_ENV")
        .env_remove("CROSSWEAVE_UPDATE_PROXY")
        .env_remove("no_proxy")
        .env_remove("NO_PROXY")
        .env_remove("http_proxy")
        .env_remove("https_proxy");
    for &(k, v) in extra_envs {
        if v == "__UNSET__" {
            cmd.env_remove(k);
        } else {
            cmd.env(k, v);
        }
    }
    cmd.output().unwrap()
}

/// The reference output, recorded from the Python implementation before it was removed.
/// `CW_BLESS=1` re-records it from the Rust binary.
fn reference(
    g: &mut Golden,
    env: &TestEnv,
    args: &[&str],
    extra_envs: &[(&str, &str)],
    iso_path: bool,
) -> Output {
    g.sub("$ROOT", &env.root);
    let label = format!("{args:?} {extra_envs:?} iso_path={iso_path}");
    g.output(&label, || run_reference(env, args, extra_envs, iso_path))
}

fn run_reference(
    env: &TestEnv,
    args: &[&str],
    extra_envs: &[(&str, &str)],
    iso_path: bool,
) -> Output {
    run_rust(env, args, extra_envs, iso_path)
}

/// Appends one ustar entry. The name is written raw, so `..` entries can be built.
fn tar_entry(tar: &mut Vec<u8>, name: &str, kind: u8, mode: u32, data: &[u8], link: &str) {
    let mut h = [0u8; 512];
    let field = |h: &mut [u8; 512], at: usize, len: usize, value: &[u8]| {
        h[at..at + value.len().min(len)].copy_from_slice(&value[..value.len().min(len)]);
    };
    field(&mut h, 0, 100, name.as_bytes());
    field(&mut h, 100, 8, format!("{mode:07o}\0").as_bytes());
    field(&mut h, 108, 8, b"0000000\0");
    field(&mut h, 116, 8, b"0000000\0");
    field(&mut h, 124, 12, format!("{:011o}\0", data.len()).as_bytes());
    field(&mut h, 136, 12, b"00000000000\0");
    field(&mut h, 148, 8, b"        ");
    h[156] = kind;
    field(&mut h, 157, 100, link.as_bytes());
    field(&mut h, 257, 8, b"ustar\x0000");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    field(&mut h, 148, 8, format!("{sum:06o}\0 ").as_bytes());
    tar.extend_from_slice(&h);
    tar.extend_from_slice(data);
    tar.resize(tar.len().div_ceil(512) * 512, 0);
}

/// A child process on a pseudo-terminal, for driving interactive commands.
struct Pty {
    master: std::fs::File,
    child: std::process::Child,
    buf: Vec<u8>,
}

impl Pty {
    fn spawn(mut cmd: Command) -> Self {
        use std::os::fd::{FromRawFd, OwnedFd};
        use std::os::unix::process::CommandExt;
        let (mut master, mut slave) = (0, 0);
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        cmd.stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        drop(slave);
        drop(cmd);
        let master = unsafe { std::fs::File::from_raw_fd(master) };
        Self { master, child, buf: Vec::new() }
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.buf).into_owned()
    }

    /// Reads until `marker` appears after the previous match, failing after 5 seconds.
    fn read_until(&mut self, marker: &str) {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(at) = find(&self.buf, marker.as_bytes()) {
                self.buf.drain(..at + marker.len());
                return;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "timeout waiting for {marker:?}; got {:?}", self.output());
            let mut fds = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = left.as_millis().min(200) as libc::c_int;
            if unsafe { libc::poll(&mut fds, 1, ms) } <= 0 {
                continue;
            }
            let mut chunk = [0u8; 4096];
            match self.master.read(&mut chunk) {
                Ok(0) | Err(_) => {
                    panic!("pty closed waiting for {marker:?}; got {:?}", self.output())
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
            }
        }
    }

    fn write(&mut self, text: &str) {
        self.master.write_all(text.as_bytes()).unwrap();
    }

    fn wait(&mut self) -> std::process::ExitStatus {
        self.child.wait().unwrap()
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn install_executable(dir: &Path, name: &str, script: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, script).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

fn write_claude_session(home: &Path, sid: &str, cwd: &Path) {
    let dir = home.join(".claude").join("projects").join("-proj-board");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{sid}.jsonl"));
    let mut fh = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(file)
        .unwrap();
    let u = json!({
        "type": "user",
        "sessionId": sid,
        "cwd": cwd.to_string_lossy(),
        "timestamp": "2026-11-01T10:00:00Z",
        "message": {"role": "user", "content": "Investigate bus reset"},
    });
    let a = json!({
        "type": "assistant",
        "sessionId": sid,
        "cwd": cwd.to_string_lossy(),
        "timestamp": "2026-11-01T10:00:30Z",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "Fixed."}]},
    });
    writeln!(fh, "{u}").unwrap();
    writeln!(fh, "{a}").unwrap();
}

#[test]
fn stage5a_chat_errors_pty_loop_and_parity() {
    let mut g = Golden::new("stage5a/stage5a_chat_errors_pty_loop_and_parity");
    let py_env = TestEnv::new("chat_py");
    let rs_env = TestEnv::new("chat_rs");

    // 1. Usage / invalid tool parity
    let p_use = reference(&mut g, &py_env, &["chat"], &[], true);
    let r_use = run_rust(&rs_env, &["chat"], &[], true);
    assert_eq!(p_use.status.code(), Some(1));
    assert_eq!(p_use.status.code(), r_use.status.code());
    assert_eq!(stderr_str(&p_use), stderr_str(&r_use));

    let p_bad = reference(&mut g, &py_env, &["chat", "opencode", "abc"], &[], true);
    let r_bad = run_rust(&rs_env, &["chat", "opencode", "abc"], &[], true);
    assert_eq!(p_bad.status.code(), Some(1));
    assert_eq!(stderr_str(&p_bad), stderr_str(&r_bad));

    // 2. Non-TTY rejection parity
    let p_nontty = reference(&mut g, &py_env, &["chat", "claude", "abc"], &[], true);
    let r_nontty = run_rust(&rs_env, &["chat", "claude", "abc"], &[], true);
    assert_eq!(p_nontty.status.code(), Some(1));
    assert_eq!(p_nontty.status.code(), r_nontty.status.code());
    assert_eq!(stderr_str(&p_nontty), stderr_str(&r_nontty));

    // 3. Interactive PTY test driving `cw chat claude ...`
    let sid = "12121212-3434-4567-8901-abcdefabcdef";
    write_claude_session(&rs_env.home, sid, &rs_env.work);
    let call_log = rs_env.root.join("claude_calls.log");
    let fake_claude = format!(
        r#"printf '%s\n' "$(json_args "$@")" >>'{log}'
for arg in "$@"; do last=$arg; done
if [ "$last" = trigger_fail ]; then exit 2; fi
echo MOCK_ASSISTANT_OK
"#,
        log = call_log.to_string_lossy()
    );
    install_sh(&rs_env.mock_bin, "claude", &fake_claude);

    let mut cmd = Command::new(cw_bin());
    cmd.args(["chat", "claude", &sid[..12]])
        .current_dir(&rs_env.work)
        .env("HOME", &rs_env.home)
        .env("PATH", isolated_path(&rs_env))
        .env("CW_AUTO", "off")
        .env("CW_CONTEXT", "off");
    let mut pty = Pty::spawn(cmd);
    pty.read_until("You> ");
    pty.write("hello first\n");
    pty.read_until("MOCK_ASSISTANT_OK");
    pty.read_until("You> ");
    pty.write("trigger_fail\n");
    pty.read_until("exited with status 2; enter another message to retry");
    pty.read_until("You> ");
    pty.write("/quit\n");
    let status = pty.wait();
    assert!(status.success(), "unexpected status {status:?}, output={}", pty.output());
    let logged = fs::read_to_string(&call_log).unwrap();
    assert!(logged.contains("\"hello first\""));
    assert!(logged.contains("\"trigger_fail\""));
}

#[test]
fn stage5a_herdr_inside_and_outside_parity() {
    let mut g = Golden::new("stage5a/stage5a_herdr_inside_and_outside_parity");
    let py_env = TestEnv::new("herdr_py");
    let rs_env = TestEnv::new("herdr_rs");

    // 1. Missing herdr on PATH parity
    let p_miss = reference(&mut g, &py_env, &["herdr"], &[], true);
    let r_miss = run_rust(&rs_env, &["herdr"], &[], true);
    assert_eq!(p_miss.status.code(), Some(1));
    assert_eq!(p_miss.status.code(), r_miss.status.code());
    assert_eq!(stderr_str(&p_miss), stderr_str(&r_miss));

    // 2. Fake herdr binary installed in both envs
    for e in [&py_env, &rs_env] {
        let log = e.root.join("herdr_calls.log");
        let state = e.root.join("herdr_server_up");
        let fake_herdr = format!(
            r#"printf '%s\n' "$(json_args "$@")" >>'{log}'
if [ $# -eq 0 ]; then exit 0; fi
if [ $# -eq 2 ] && [ "$1" = status ] && [ "$2" = server ]; then
    if [ -e '{state}' ]; then echo "status: running"; exit 0; fi
    exit 1
fi
if [ $# -eq 1 ] && [ "$1" = server ]; then : >'{state}'; exit 0; fi
if [ "$1" = pane ] && [ "$2" = split ]; then
    echo '{{"result": {{"pane": {{"pane_id": "w1-2"}}}}}}'
    exit 0
fi
if [ "$1" = workspace ] && [ "$2" = create ]; then
    echo '{{"result": {{"workspace": {{"workspace_id": "w9"}}, "root_pane": {{"pane_id": "w9:p1"}}}}}}'
    exit 0
fi
exit 0
"#,
            log = log.to_string_lossy(),
            state = state.to_string_lossy()
        );
        install_sh(&e.mock_bin, "herdr", &fake_herdr);
    }

    // Inside herdr: split + rename + shell-quoted run
    let p_in = reference(&mut g, &py_env,
        &["herdr", "show", "kiro", "a b;rm"],
        &[("HERDR_ENV", "1")],
        true,
    );
    let r_in = run_rust(
        &rs_env,
        &["herdr", "show", "kiro", "a b;rm"],
        &[("HERDR_ENV", "1")],
        true,
    );
    assert_eq!(p_in.status.code(), Some(0));
    assert_eq!(r_in.status.code(), Some(0));
    assert_eq!(stdout_str(&p_in), stdout_str(&r_in));
    assert_eq!(stderr_str(&p_in), stderr_str(&r_in));
    let p_log = g.text("herdr_calls.log", || {
        fs::read_to_string(py_env.root.join("herdr_calls.log")).unwrap()
    });
    let r_log = fs::read_to_string(rs_env.root.join("herdr_calls.log")).unwrap();
    assert_eq!(p_log, r_log);
    assert!(r_log.contains("cw show kiro 'a b;rm'"));

    // Outside herdr: server not running -> starts server, creates workspace, runs `cw ui`, attaches `herdr`
    let _ = fs::remove_file(py_env.root.join("herdr_calls.log"));
    let _ = fs::remove_file(rs_env.root.join("herdr_calls.log"));
    let p_out = reference(&mut g, &py_env, &["herdr"], &[], true);
    let r_out = run_rust(&rs_env, &["herdr"], &[], true);
    assert_eq!(p_out.status.code(), Some(0));
    assert_eq!(r_out.status.code(), Some(0));
    assert_eq!(stderr_str(&p_out), stderr_str(&r_out));
    assert!(stderr_str(&r_out).contains("opened a workspace; attaching herdr"));
    let r_calls = fs::read_to_string(rs_env.root.join("herdr_calls.log")).unwrap();
    assert!(r_calls.contains("\"workspace\", \"create\""));
    assert!(r_calls.contains("\"cw ui\""));
    assert!(r_calls.contains("[]\n")); // final execvp("herdr", [])
}

#[test]
fn stage5a_update_self_tools_wrappers_and_fallbacks_parity() {
    let mut g = Golden::new("stage5a/stage5a_update_self_tools_wrappers_and_fallbacks_parity");
    let py_env = TestEnv::new("upd_py");
    let rs_env = TestEnv::new("upd_rs");

    // 1. Unexpected arg parity
    let p_bad = reference(&mut g, &py_env, &["update", "bogus"], &[], true);
    let r_bad = run_rust(&rs_env, &["update", "bogus"], &[], true);
    assert_eq!(p_bad.status.code(), Some(1));
    assert_eq!(p_bad.status.code(), r_bad.status.code());
    assert_eq!(stderr_str(&p_bad), stderr_str(&r_bad));

    // 2. Self-update git retry with proxy fallback vs fatal marker short-circuit
    let fake_repo = rs_env.root.join("fake_repo");
    fs::create_dir_all(&fake_repo).unwrap();
    fs::write(fake_repo.join(".git"), "gitdir: /dev/null\n").unwrap();
    let git_log = rs_env.root.join("git_calls.log");
    let git_mode = rs_env.root.join("git_mode.txt");
    // Logs each call as JSON (args and the proxy variables, null when unset). In "fatal" mode
    // it fails like a real merge conflict; otherwise only the first call fails.
    let fake_git = format!(
        r#"opt() {{
    if eval "[ \"\${{$1+set}}\" = set ]"; then
        eval "printf '\"%s\"' \"\$(json_str \"\${{$1}}\")\""
    else
        printf null
    fi
}}
printf '{{"args": %s, "https_proxy": %s, "no_proxy": %s}}\n' \
    "$(json_args "$@")" "$(opt https_proxy)" "$(opt no_proxy)" >>'{log}'
mode=transient
if [ -f '{mode}' ]; then mode=$(sed 's/^[[:space:]]*//; s/[[:space:]]*$//' '{mode}'); fi
if [ "$mode" = fatal ]; then
    echo "error: local changes would be overwritten by merge"
    exit 1
fi
n=$(awk 'END {{ print NR }}' '{log}')
if [ "$n" = 1 ]; then exit 1; fi
exit 0
"#,
        log = git_log.to_string_lossy(),
        mode = git_mode.to_string_lossy()
    );
    install_sh(&rs_env.mock_bin, "git", &fake_git);

    let r_self_ok = run_rust(
        &rs_env,
        &["update"],
        &[
            ("CROSSWEAVE_REPO_DIR", fake_repo.to_str().unwrap()),
            ("CROSSWEAVE_UPDATE_PROXY", "http://127.0.0.1:7897"),
            ("no_proxy", "example.invalid"),
        ],
        true,
    );
    assert_eq!(r_self_ok.status.code(), Some(0));
    let g_lines: Vec<Value> = fs::read_to_string(&git_log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(g_lines.len(), 2);
    assert!(g_lines[0]["https_proxy"].is_null());
    assert_eq!(g_lines[1]["https_proxy"], "http://127.0.0.1:7897");
    assert!(g_lines[1]["no_proxy"].is_null());

    // Fatal git marker stops immediately after 1 attempt without proxy hint
    fs::write(&git_mode, "fatal").unwrap();
    let _ = fs::remove_file(&git_log);
    let r_self_fatal = run_rust(
        &rs_env,
        &["update"],
        &[("CROSSWEAVE_REPO_DIR", fake_repo.to_str().unwrap())],
        true,
    );
    assert_eq!(r_self_fatal.status.code(), Some(1));
    assert!(stderr_str(&r_self_fatal).contains("not retried"));
    assert!(!stderr_str(&r_self_fatal).contains("CROSSWEAVE_UPDATE_PROXY"));
    assert_eq!(fs::read_to_string(&git_log).unwrap().lines().count(), 1);

    // 3. `cw update tools`: missing skipped + omarchy wrapper -> pacman -> checkupdates + step ETXTBSY -> install.sh + codex no_proxy drop
    let tools_env = TestEnv::new("upd_tools");
    let wrap_dir = tools_env.root.join("wrappers");
    fs::create_dir_all(&wrap_dir).unwrap();
    install_executable(
        &wrap_dir,
        "claude",
        "#!/bin/bash\nexec omarchy-agent-account-exec claude \"$@\"\n",
    );
    let real_claude = tools_env.mock_bin.join("claude");
    install_executable(&tools_env.mock_bin, "claude", "#!/bin/sh\nexit 0\n");

    let pac_log = tools_env.root.join("pac_calls.log");
    let fake_pacman = format!(
        r#"if [ "$1" = -Qo ] && [ "$2" = '{real_claude}' ]; then
    echo "$2 is owned by claude-code 2.1.1-1"
    exit 0
fi
exit 1
"#,
        real_claude = real_claude.to_string_lossy()
    );
    install_sh(&tools_env.mock_bin, "pacman", &fake_pacman);
    let _ = pac_log;

    install_executable(
        &tools_env.mock_bin,
        "checkupdates",
        "#!/bin/sh\necho 'claude-code 2.1.1-1 -> 2.1.2-1'\n",
    );

    let codex_env_log = tools_env.root.join("codex_env.log");
    let fake_codex = format!(
        "printf '%s' \"${{no_proxy-}}\" >'{log}'\nexit 0\n",
        log = codex_env_log.to_string_lossy()
    );
    install_sh(&tools_env.mock_bin, "codex", &fake_codex);

    let step_log = tools_env.root.join("step_fb.log");
    install_executable(
        &tools_env.mock_bin,
        "step",
        "#!/bin/sh\necho 'Step update failed: ETXTBSY: text file is busy'\nexit 1\n",
    );
    let fake_bash = format!(
        "printf '%s' \"$*\" >'{log}'\necho 'installed StepCode 0.1.4'\nexit 0\n",
        log = step_log.to_string_lossy()
    );
    install_sh(&tools_env.mock_bin, "bash", &fake_bash);

    let custom_path = format!("{}:{}", wrap_dir.display(), isolated_path(&tools_env));
    let r_tools = run_rust(
        &tools_env,
        &["update", "tools"],
        &[
            ("PATH", &custom_path),
            ("no_proxy", "localhost,*.github.com,openai.com,.kimi.com"),
        ],
        true,
    );
    assert_eq!(r_tools.status.code(), Some(0));
    let out = stdout_str(&r_tools);
    assert!(out.contains("claude: managed by pacman (claude-code), skipping"));
    assert!(out.contains("Updates available via pacman:"));
    assert!(out.contains("claude (claude-code): 2.1.1-1 -> 2.1.2-1"));
    assert!(out.contains("kimi: not installed, skipping"));
    assert!(out.contains("step's own updater cannot install this release"));
    assert!(fs::read_to_string(&step_log).unwrap().contains("install.sh"));
    assert_eq!(fs::read_to_string(&codex_env_log).unwrap(), "localhost,.kimi.com");
}

#[test]
fn stage5a_codexpkg_safe_extract_validate_and_repoint() {
    let env = TestEnv::new("codexpkg");
    let archive = env.root.join("codex.tar.gz");
    let extract_dir = env.root.join("extract");
    fs::create_dir_all(&extract_dir).unwrap();

    // Build tar.gz with safe regular file, directory, plus evil ../escape and symlink entries
    let manifest =
        json!({"layoutVersion": 1, "version": "0.165.0", "entrypoint": "bin/codex"}).to_string();
    let mut tar = Vec::new();
    tar_entry(&mut tar, "bin", b'5', 0o755, b"", "");
    tar_entry(&mut tar, "bin/codex", b'0', 0o755, b"#!/bin/sh\necho codex-ok\n", "");
    tar_entry(&mut tar, "codex-package.json", b'0', 0o644, manifest.as_bytes(), "");
    tar_entry(&mut tar, "bin/evil_sym", b'2', 0o644, b"", "/etc/passwd");
    tar_entry(&mut tar, "../escape.txt", b'0', 0o644, b"nope", "");
    tar.extend_from_slice(&[0u8; 1024]);
    let mut gzip = Command::new("gzip")
        .arg("-c")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    gzip.stdin.take().unwrap().write_all(&tar).unwrap();
    let out = gzip.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", stderr_str(&out));
    fs::write(&archive, &out.stdout).unwrap();

    safe_extract(&archive, &extract_dir).unwrap();
    let manifest = validate_package(&extract_dir).unwrap();
    assert_eq!(manifest["version"], "0.165.0");
    assert!(extract_dir.join("bin/codex").is_file());
    assert!(!extract_dir.join("bin/evil_sym").exists());
    assert!(!env.root.join("escape.txt").exists());

    // Repoint standalone/current symlink safely
    let standalone = env.root.join("standalone");
    let r1 = standalone.join("releases/0.164.0-x86_64");
    let r2 = standalone.join("releases/0.165.0-x86_64");
    fs::create_dir_all(&r1).unwrap();
    fs::create_dir_all(&r2).unwrap();
    symlink(&r1, standalone.join("current")).unwrap();

    repoint_current(&standalone, &r2).unwrap();
    assert_eq!(fs::read_link(standalone.join("current")).unwrap(), r2);
}
