use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use cw_core::codexpkg::{repoint_current, safe_extract, validate_package};
use serde_json::{json, Value};

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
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
        for tool in ["python3", "env", "sh", "echo", "cat"] {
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
        .env("CW_PY_BIN", "/nonexistent/python")
        .env("TZ", "UTC")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("MISE_DATA_DIR")
        .env_remove("HERDR_ENV")
        .env_remove("CW_PY_REPO")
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

fn run_python(env: &TestEnv, args: &[&str], extra_envs: &[(&str, &str)], iso_path: bool) -> Output {
    let mut cmd = Command::new("python3");
    cmd.args([repo_root().join("bin").join("cw").to_str().unwrap()])
        .args(args)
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
        .env("PYTHONPATH", repo_root().join("src"))
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("MISE_DATA_DIR")
        .env_remove("HERDR_ENV")
        .env_remove("CW_PY_REPO")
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
    let py_env = TestEnv::new("chat_py");
    let rs_env = TestEnv::new("chat_rs");

    // 1. Usage / invalid tool parity
    let p_use = run_python(&py_env, &["chat"], &[], true);
    let r_use = run_rust(&rs_env, &["chat"], &[], true);
    assert_eq!(p_use.status.code(), Some(1));
    assert_eq!(p_use.status.code(), r_use.status.code());
    assert_eq!(stderr_str(&p_use), stderr_str(&r_use));

    let p_bad = run_python(&py_env, &["chat", "opencode", "abc"], &[], true);
    let r_bad = run_rust(&rs_env, &["chat", "opencode", "abc"], &[], true);
    assert_eq!(p_bad.status.code(), Some(1));
    assert_eq!(stderr_str(&p_bad), stderr_str(&r_bad));

    // 2. Non-TTY rejection parity
    let p_nontty = run_python(&py_env, &["chat", "claude", "abc"], &[], true);
    let r_nontty = run_rust(&rs_env, &["chat", "claude", "abc"], &[], true);
    assert_eq!(p_nontty.status.code(), Some(1));
    assert_eq!(p_nontty.status.code(), r_nontty.status.code());
    assert_eq!(stderr_str(&p_nontty), stderr_str(&r_nontty));

    // 3. Interactive PTY test via Python `pty` driving Rust `cw chat claude ...`
    let sid = "12121212-3434-4567-8901-abcdefabcdef";
    write_claude_session(&rs_env.home, sid, &rs_env.work);
    let call_log = rs_env.root.join("claude_calls.log");
    let fake_claude = format!(
        r#"#!/usr/bin/env python3
import json, sys
with open({log:?}, "a") as fh:
    fh.write(json.dumps(sys.argv[1:]) + "\n")
if sys.argv[-1] == "trigger_fail":
    sys.exit(2)
print("MOCK_ASSISTANT_OK")
"#,
        log = call_log.to_string_lossy()
    );
    install_executable(&rs_env.mock_bin, "claude", &fake_claude);

    let driver = r#"
import os, pty, select, subprocess, sys, time

cw_bin, home, path, cwd, sid = sys.argv[1:6]
pid, fd = pty.fork()
if pid == 0:
    os.chdir(cwd)
    os.environ["HOME"] = home
    os.environ["PATH"] = path
    os.environ["CW_AUTO"] = "off"
    os.environ["CW_CONTEXT"] = "off"
    os.environ["CW_PY_BIN"] = "/nonexistent/python"
    os.execvp(cw_bin, [cw_bin, "chat", "claude", sid[:12]])

buf = b""
def read_until(marker, timeout=5.0):
    global buf
    end = time.monotonic() + timeout
    while marker not in buf:
        left = end - time.monotonic()
        if left <= 0:
            raise AssertionError(f"timeout waiting for {marker!r}; got {buf!r}")
        r, _, _ = select.select([fd], [], [], min(left, 0.2))
        if r:
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk

read_until(b"You> ")
os.write(fd, b"hello first\n")
read_until(b"MOCK_ASSISTANT_OK")
read_until(b"You> ")
os.write(fd, b"trigger_fail\n")
read_until(b"exited with status 2; enter another message to retry")
read_until(b"You> ")
os.write(fd, b"/quit\n")
_, status = os.waitpid(pid, 0)
os.close(fd)
rc = os.waitstatus_to_exitcode(status)
assert rc == 0, f"unexpected rc={rc}, buf={buf!r}"
"#;
    let out = Command::new("python3")
        .args([
            "-c",
            driver,
            cw_bin(),
            rs_env.home.to_str().unwrap(),
            &isolated_path(&rs_env),
            rs_env.work.to_str().unwrap(),
            sid,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "pty driver failed: stdout={} stderr={}",
        stdout_str(&out),
        stderr_str(&out)
    );
    let logged = fs::read_to_string(&call_log).unwrap();
    assert!(logged.contains("\"hello first\""));
    assert!(logged.contains("\"trigger_fail\""));
}

#[test]
fn stage5a_herdr_inside_and_outside_parity() {
    let py_env = TestEnv::new("herdr_py");
    let rs_env = TestEnv::new("herdr_rs");

    // 1. Missing herdr on PATH parity
    let p_miss = run_python(&py_env, &["herdr"], &[], true);
    let r_miss = run_rust(&rs_env, &["herdr"], &[], true);
    assert_eq!(p_miss.status.code(), Some(1));
    assert_eq!(p_miss.status.code(), r_miss.status.code());
    assert_eq!(stderr_str(&p_miss), stderr_str(&r_miss));

    // 2. Fake herdr binary installed in both envs
    for e in [&py_env, &rs_env] {
        let log = e.root.join("herdr_calls.log");
        let state = e.root.join("herdr_server_up");
        let fake_herdr = format!(
            r#"#!/usr/bin/env python3
import json, os, sys
log_path = {log:?}
state_path = {state:?}
args = sys.argv[1:]
with open(log_path, "a") as fh:
    fh.write(json.dumps(args) + "\n")
if not args:
    sys.exit(0)
if args == ["status", "server"]:
    if os.path.exists(state_path):
        print("status: running")
        sys.exit(0)
    sys.exit(1)
if args == ["server"]:
    open(state_path, "w").close()
    sys.exit(0)
if args[:2] == ["pane", "split"]:
    print(json.dumps({{"result": {{"pane": {{"pane_id": "w1-2"}}}}}}))
    sys.exit(0)
if args[:2] == ["workspace", "create"]:
    print(json.dumps({{"result": {{"workspace": {{"workspace_id": "w9"}}, "root_pane": {{"pane_id": "w9:p1"}}}}}}))
    sys.exit(0)
sys.exit(0)
"#,
            log = log.to_string_lossy(),
            state = state.to_string_lossy()
        );
        install_executable(&e.mock_bin, "herdr", &fake_herdr);
    }

    // Inside herdr: split + rename + shell-quoted run
    let p_in = run_python(
        &py_env,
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
    let p_log = fs::read_to_string(py_env.root.join("herdr_calls.log")).unwrap();
    let r_log = fs::read_to_string(rs_env.root.join("herdr_calls.log")).unwrap();
    assert_eq!(p_log, r_log);
    assert!(r_log.contains("cw show kiro 'a b;rm'"));

    // Outside herdr: server not running -> starts server, creates workspace, runs `cw ui`, attaches `herdr`
    let _ = fs::remove_file(py_env.root.join("herdr_calls.log"));
    let _ = fs::remove_file(rs_env.root.join("herdr_calls.log"));
    let p_out = run_python(&py_env, &["herdr"], &[], true);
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
    let py_env = TestEnv::new("upd_py");
    let rs_env = TestEnv::new("upd_rs");

    // 1. Unexpected arg parity
    let p_bad = run_python(&py_env, &["update", "bogus"], &[], true);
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
    let fake_git = format!(
        r#"#!/usr/bin/env python3
import json, os, sys
log_p = {log:?}
mode_p = {mode:?}
args = sys.argv[1:]
with open(log_p, "a") as fh:
    fh.write(json.dumps({{"args": args, "https_proxy": os.environ.get("https_proxy"), "no_proxy": os.environ.get("no_proxy")}}) + "\n")
mode = open(mode_p).read().strip() if os.path.exists(mode_p) else "transient"
if mode == "fatal":
    print("error: local changes would be overwritten by merge")
    sys.exit(1)
n = sum(1 for _ in open(log_p))
if n == 1:
    sys.exit(1)
sys.exit(0)
"#,
        log = git_log.to_string_lossy(),
        mode = git_mode.to_string_lossy()
    );
    install_executable(&rs_env.mock_bin, "git", &fake_git);

    let r_self_ok = run_rust(
        &rs_env,
        &["update"],
        &[
            ("CW_PY_REPO", fake_repo.to_str().unwrap()),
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
        &[("CW_PY_REPO", fake_repo.to_str().unwrap())],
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
        r#"#!/usr/bin/env python3
import sys
if sys.argv[1] == "-Qo":
    if sys.argv[2] == {real_claude:?}:
        print(f"{{sys.argv[2]}} is owned by claude-code 2.1.1-1")
        sys.exit(0)
    sys.exit(1)
sys.exit(1)
"#,
        real_claude = real_claude.to_string_lossy()
    );
    install_executable(&tools_env.mock_bin, "pacman", &fake_pacman);
    let _ = pac_log;

    install_executable(
        &tools_env.mock_bin,
        "checkupdates",
        "#!/bin/sh\necho 'claude-code 2.1.1-1 -> 2.1.2-1'\n",
    );

    let codex_env_log = tools_env.root.join("codex_env.log");
    let fake_codex = format!(
        r#"#!/usr/bin/env python3
import os, sys
with open({log:?}, "w") as fh:
    fh.write(os.environ.get("no_proxy", ""))
sys.exit(0)
"#,
        log = codex_env_log.to_string_lossy()
    );
    install_executable(&tools_env.mock_bin, "codex", &fake_codex);

    let step_log = tools_env.root.join("step_fb.log");
    install_executable(
        &tools_env.mock_bin,
        "step",
        "#!/bin/sh\necho 'Step update failed: ETXTBSY: text file is busy'\nexit 1\n",
    );
    let fake_bash = format!(
        r#"#!/usr/bin/env python3
import sys
with open({log:?}, "w") as fh:
    fh.write(" ".join(sys.argv[1:]))
print("installed StepCode 0.1.4")
sys.exit(0)
"#,
        log = step_log.to_string_lossy()
    );
    install_executable(&tools_env.mock_bin, "bash", &fake_bash);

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
    let mk_tar = r##"
import io, json, sys, tarfile

archive = sys.argv[1]
manifest = json.dumps({"layoutVersion": 1, "version": "0.165.0", "entrypoint": "bin/codex"}).encode()
bin_bytes = b"#!/bin/sh\necho codex-ok\n"

with tarfile.open(archive, "w:gz") as tf:
    ti_dir = tarfile.TarInfo("bin")
    ti_dir.type = tarfile.DIRTYPE
    ti_dir.mode = 0o755
    tf.addfile(ti_dir)

    ti_bin = tarfile.TarInfo("bin/codex")
    ti_bin.size = len(bin_bytes)
    ti_bin.mode = 0o755
    tf.addfile(ti_bin, io.BytesIO(bin_bytes))

    ti_man = tarfile.TarInfo("codex-package.json")
    ti_man.size = len(manifest)
    ti_man.mode = 0o644
    tf.addfile(ti_man, io.BytesIO(manifest))

    ti_sym = tarfile.TarInfo("bin/evil_sym")
    ti_sym.type = tarfile.SYMTYPE
    ti_sym.linkname = "/etc/passwd"
    tf.addfile(ti_sym)

    ti_esc = tarfile.TarInfo("../escape.txt")
    ti_esc.size = 4
    tf.addfile(ti_esc, io.BytesIO(b"nope"))
"##;
    let out = Command::new("python3")
        .args(["-c", mk_tar, archive.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_str(&out));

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
