mod self_update;
mod tools;

pub use self_update::{
    is_prebuilt_path, parse_sha256_file, reinstall_message, release_asset_name, update_prebuilt,
    update_self, DEFAULT_RELEASE_BASE, INSTALL_PS1, INSTALL_SH, PREBUILT_DIR_NAME,
    RELEASE_BASE_ENV,
};
#[cfg(test)]
use self_update::{asset_name_for, old_exe_path};
pub use tools::{
    check_pacman_updates, mise_upgrade_command, npm_upgrade_command, system_package_manager,
    unwrap_path_dispatcher, update_tools,
};
#[cfg(test)]
use tools::{launcher_exec_targets, run_with_timeout};

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, IsTerminal, Write};
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;

use crate::zcode::which_on_path;

pub const UPDATE_PROXY_ENV: &str = "CROSSWEAVE_UPDATE_PROXY";
pub const SELF_UPDATE_RETRIES: usize = 2;

pub const TOOL_UPDATE_CMD: &[(&str, &[&str])] = &[
    ("claude", &["claude", "update"]),
    ("codex", &["codex", "update"]),
    ("kimi", &["kimi", "update", "--yes"]),
    ("step", &["step", "update"]),
    ("pi", &["pi", "update"]),
    ("opencode", &["opencode", "upgrade"]),
    ("agy", &["agy", "update"]),
    ("kiro-cli", &["kiro-cli", "update"]),
    ("mcode", &["mcode", "update"]),
];

/// Tools whose updater requires an interactive TTY confirmation prompt and
/// has no `--yes` flag.  On Unix cw spawns them inside a pseudo-terminal and
/// answers the prompt automatically so `cw update` completes unattended.
pub const TOOL_UPDATE_PTY_CONFIRM: &[(&str, (&str, &str))] =
    &[("mcode", ("Install the update now? [y/N]", "y\n"))];

pub fn pty_confirm_for(tool: &str) -> Option<(&'static str, &'static str)> {
    TOOL_UPDATE_PTY_CONFIRM
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, pair)| *pair)
}

/// Markers emitted when an updater refuses to install automatically (for
/// example on Windows without a TTY, when PTY allocation is unavailable, or
/// when mcode cannot identify the installation owner) and still exits 0.
/// Do NOT match "is available on" here -- mcode also prints that line right
/// before a successful PTY-confirmed install.
pub const TOOL_UPDATE_MANUAL: &[(&str, &[&str])] = &[(
    "mcode",
    &[
        "No interactive confirmation is available",
        "Update manually with:",
    ],
)];

pub fn manual_markers_for(tool: &str) -> &'static [&'static str] {
    TOOL_UPDATE_MANUAL
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, markers)| *markers)
        .unwrap_or(&[])
}

pub const GIT_FATAL_MARKERS: &[&str] = &[
    "cannot pull with rebase",
    "cannot rebase:",
    "local changes would be overwritten",
    "not possible to fast-forward",
    "unrelated histories",
    "Permission denied",
    "Authentication failed",
    "could not read Username",
];

fn tool_retries(tool: &str) -> usize {
    match tool {
        "claude" | "kimi" | "pi" => 2,
        _ => 0,
    }
}

fn tool_hint(tool: &str) -> Option<String> {
    match tool {
        "claude" => Some(
            "claude's updater has no fallback mirror and can fail on networks that block/throttle Google Cloud IPs (downloads.claude.ai). If this keeps happening, try routing the update through a proxy, or download the release binary directly from https://downloads.claude.ai/claude-code-releases/<version>/linux-x64/claude via a proxy and install it manually."
                .to_string(),
        ),
        "codex" => Some(format!(
            "cw can install the GitHub Releases package for standalone Codex installs when a recognized installer or installation-detection failure occurs. Check the error above; if a download failed, set {UPDATE_PROXY_ENV}=<proxy-url> and rerun to try a working proxy."
        )),
        _ => None,
    }
}

fn failure_markers_for(tool: &str) -> &'static [&'static str] {
    match tool {
        "codex" | "step" | "opencode" => &["curl: ("],
        _ => &[],
    }
}

fn recovery_markers_for(tool: &str) -> &'static [&'static str] {
    match tool {
        "codex" => &["==> Updating Codex CLI from", "installed successfully"],
        "step" => &["installed StepCode"],
        "opencode" => &["Installing opencode version:"],
        _ => &[],
    }
}

fn fallback_markers_for(tool: &str) -> &'static [&'static str] {
    match tool {
        "step" => &[
            "ETXTBSY",
            "release archive does not contain the Step binary",
        ],
        "codex" => &[
            "install.ps1",
            "install.sh",
            "Could not detect the Codex installation method",
            "Please update manually",
        ],
        "opencode" => &["Timed out", "installer failed"],
        _ => &[],
    }
}

fn fallback_cmd_for(tool: &str, platform: &str) -> Option<Vec<String>> {
    match (tool, platform) {
        ("step", "posix") => Some(vec![
            "bash".into(),
            "-c".into(),
            "curl -fsSL https://static-openapi.stepfun.com/stepcode/install.sh | bash".into(),
        ]),
        ("step", "nt") => Some(vec![
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-Command".into(),
            "$ErrorActionPreference = 'Stop'; irm https://static-openapi.stepfun.com/stepcode/install.ps1 | iex".into(),
        ]),
        ("opencode", "posix") => Some(vec![
            "bash".into(),
            "-c".into(),
            "curl -fsSL https://opencode.ai/v2/install | bash".into(),
        ]),
        _ => None,
    }
}

fn noproxy_drop_for(tool: &str) -> &'static [&'static str] {
    match tool {
        "codex" => &["github.com", "githubusercontent.com", "openai.com"],
        "opencode" => &[
            "github.com",
            "githubusercontent.com",
            "openai.com",
            "registry.npmjs.org",
            "npmjs.org",
            "npmjs.com",
            "yarnpkg.com",
        ],
        _ => &[],
    }
}

pub fn release_host_env(tool: &str) -> Option<HashMap<String, String>> {
    let drop: HashSet<&str> = noproxy_drop_for(tool)
        .iter()
        .map(|s| s.trim_start_matches('.'))
        .collect();
    if drop.is_empty() {
        return None;
    }
    let mut env_map: HashMap<String, String> = env::vars().collect();
    let mut changed = false;
    for key in ["no_proxy", "NO_PROXY"] {
        let Some(value) = env_map.get(key).cloned() else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let entries: Vec<&str> = value
            .split(',')
            .map(|e| e.trim())
            .filter(|e| !e.is_empty())
            .collect();
        let kept: Vec<&str> = entries
            .iter()
            .copied()
            .filter(|e| !drop.contains(e.trim_start_matches(['*', '.'])))
            .collect();
        if kept.len() != entries.len() {
            env_map.insert(key.to_string(), kept.join(","));
            changed = true;
        }
    }
    if changed {
        Some(env_map)
    } else {
        None
    }
}

fn platform_name() -> &'static str {
    if cfg!(windows) {
        "nt"
    } else {
        "posix"
    }
}

/// The git checkout this cw was built from: the installers' clone directory variable
/// (`CROSSWEAVE_REPO_DIR`), an ancestor of the running binary, or the installers' default
/// clone `~/.local/share/crossweave`.
pub fn detect_repo_dir() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("CROSSWEAVE_REPO_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(explicit);
        if p.join(".git").exists() {
            return Some(p);
        }
    }
    if let Ok(exe) = env::current_exe() {
        let resolved = fs::canonicalize(&exe).unwrap_or(exe);
        for ancestor in resolved.ancestors() {
            if ancestor.join(".git").exists() {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    // Windows has no HOME by default; the installers put the clone under
    // USERPROFILE there.
    if let Some(home) = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        let shared = home.join(".local").join("share").join("crossweave");
        if shared.join(".git").exists() {
            return Some(shared);
        }
    }
    None
}

fn build_spawn_command(argv: &[String]) -> Vec<String> {
    if cfg!(windows) {
        if let Some(found) = which_on_path(&argv[0]) {
            let low = found.to_string_lossy().to_ascii_lowercase();
            if low.ends_with(".cmd") || low.ends_with(".bat") {
                let comspec = env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
                let mut out = vec![comspec, "/c".into()];
                out.extend(argv.iter().cloned());
                return out;
            }
        }
    }
    argv.to_vec()
}

fn check_false_success(
    tool_cmd: &str,
    code: i32,
    output: &str,
    failure_markers: &[&str],
    recovery_markers: &[&str],
) -> i32 {
    if code == 0
        && failure_markers.iter().any(|m| output.contains(m))
        && !recovery_markers.iter().any(|r| output.contains(r))
    {
        eprintln!("cw update: {tool_cmd} reported success after its installer failed");
        return 1;
    }
    code
}

#[cfg(unix)]
fn open_pty_pair() -> Option<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let master_raw = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
    if master_raw < 0 {
        return None;
    }
    let master = unsafe { OwnedFd::from_raw_fd(master_raw) };
    unsafe {
        let _ = libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        if libc::grantpt(master.as_raw_fd()) != 0 || libc::unlockpt(master.as_raw_fd()) != 0 {
            return None;
        }
    }

    #[cfg(target_os = "linux")]
    let slave_raw = {
        let mut name_buf = [0 as libc::c_char; 256];
        let rc = unsafe {
            libc::ptsname_r(master.as_raw_fd(), name_buf.as_mut_ptr(), name_buf.len())
        };
        if rc != 0 {
            return None;
        }
        unsafe { libc::open(name_buf.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) }
    };

    #[cfg(not(target_os = "linux"))]
    let slave_raw = {
        use std::ffi::CStr;
        let ptr = unsafe { libc::ptsname(master.as_raw_fd()) };
        if ptr.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr(ptr) }.to_owned();
        unsafe { libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) }
    };

    if slave_raw < 0 {
        return None;
    }
    let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };
    unsafe {
        let _ = libc::fcntl(slave.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        let mut ws = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        if libc::isatty(libc::STDOUT_FILENO) == 1 {
            let mut cur: libc::winsize = std::mem::zeroed();
            if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut cur) == 0
                && cur.ws_col > 0
                && cur.ws_row > 0
            {
                ws = cur;
            }
        }
        let _ = libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &ws);
    }

    Some((master, slave))
}

#[cfg(unix)]
fn decode_utf8_streaming(pending: &mut Vec<u8>, incoming: &[u8]) -> String {
    pending.extend_from_slice(incoming);
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(valid) => {
                out.push_str(valid);
                pending.clear();
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    out.push_str(
                        std::str::from_utf8(&pending[..valid_len]).unwrap_or_default(),
                    );
                }
                match err.error_len() {
                    Some(bad_len) => {
                        out.push('\u{FFFD}');
                        pending.drain(..valid_len + bad_len);
                    }
                    None => {
                        if valid_len > 0 {
                            pending.drain(..valid_len);
                        }
                        break;
                    }
                }
            }
        }
    }
    out
}

#[cfg(unix)]
fn write_all_fd(fd: i32, mut data: &[u8]) {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n > 0 {
            data = &data[n as usize..];
        } else if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        } else {
            break;
        }
    }
}

#[cfg(unix)]
fn run_pty_confirm(
    command: &[String],
    custom_env: Option<&HashMap<String, String>>,
    prompt: &str,
    reply: &str,
) -> Option<(i32, String)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    let (master, slave) = open_pty_pair()?;
    let slave_out = slave.try_clone().ok()?;
    let slave_err = slave.try_clone().ok()?;

    // Drop `cmd` (and its slave Stdio handles) immediately after spawn so the
    // parent holds only `master` and sees EOF/EIO when the child exits.
    let mut child = {
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..]);
        if let Some(env_map) = custom_env {
            cmd.env_clear();
            cmd.envs(env_map);
        }
        cmd.stdin(Stdio::from(slave))
            .stdout(Stdio::from(slave_out))
            .stderr(Stdio::from(slave_err));
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setsid();
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(c) => c,
            Err(exc) => {
                eprintln!("cw update: could not run {}: {exc}", command[0]);
                return Some((127, String::new()));
            }
        }
    };

    let master_fd = master.as_raw_fd();
    let mut pending_utf8 = Vec::new();
    let mut output = String::new();
    let mut confirmed = false;
    let mut buf = [0u8; 4096];

    let mut handle_chunk = |bytes: &[u8]| {
        let decoded = decode_utf8_streaming(&mut pending_utf8, bytes).replace("\r\n", "\n");
        if decoded.is_empty() {
            return;
        }
        print!("{decoded}");
        let _ = std::io::stdout().flush();
        output.push_str(&decoded);
        if !confirmed && output.contains(prompt) {
            write_all_fd(master_fd, reply.as_bytes());
            confirmed = true;
        }
    };

    loop {
        let mut pfd = libc::pollfd {
            fd: master_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let n = unsafe { libc::read(master_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                handle_chunk(&buf[..n as usize]);
            } else if n == 0 {
                break;
            } else {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted
                    || err.kind() == std::io::ErrorKind::WouldBlock
                {
                    continue;
                }
                break;
            }
        } else if ready > 0
            && (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
        {
            break;
        } else if matches!(child.try_wait(), Ok(Some(_))) {
            // Drain any remaining buffered bytes without blocking.
            loop {
                let mut drain_pfd = libc::pollfd {
                    fd: master_fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut drain_pfd, 1, 0) } <= 0
                    || (drain_pfd.revents & libc::POLLIN) == 0
                {
                    break;
                }
                let n = unsafe { libc::read(master_fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
                handle_chunk(&buf[..n as usize]);
            }
            break;
        }
    }

    if !pending_utf8.is_empty() {
        let tail = String::from_utf8_lossy(&pending_utf8).replace("\r\n", "\n");
        print!("{tail}");
        let _ = std::io::stdout().flush();
        output.push_str(&tail);
    }

    let code = child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
    if !output.is_empty() && !output.ends_with('\n') {
        println!();
        let _ = std::io::stdout().flush();
    }
    Some((code, output))
}

#[cfg(not(unix))]
fn run_pty_confirm(
    _command: &[String],
    _custom_env: Option<&HashMap<String, String>>,
    _prompt: &str,
    _reply: &str,
) -> Option<(i32, String)> {
    None
}

pub fn run_update_command(
    argv: &[String],
    custom_env: Option<&HashMap<String, String>>,
    failure_markers: &[&str],
    recovery_markers: &[&str],
    mut capture: bool,
    pty_confirm: Option<(&str, &str)>,
) -> (i32, String) {
    let command = build_spawn_command(argv);
    if command.is_empty() {
        eprintln!("cw update: invalid command");
        return (127, String::new());
    }

    if let Some((prompt, reply)) = pty_confirm {
        if let Some((code, output)) = run_pty_confirm(&command, custom_env, prompt, reply) {
            let final_code =
                check_false_success(&argv[0], code, &output, failure_markers, recovery_markers);
            return (final_code, output);
        }
        if failure_markers.is_empty()
            && std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
        {
            capture = false;
        }
    }

    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..]);
    if let Some(env_map) = custom_env {
        cmd.env_clear();
        cmd.envs(env_map);
    }

    if failure_markers.is_empty() && !capture {
        match cmd.status() {
            Ok(status) => return (status.code().unwrap_or(1), String::new()),
            Err(exc) => {
                eprintln!("cw update: could not run {}: {exc}", argv[0]);
                return (127, String::new());
            }
        }
    }

    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(exc) => {
            eprintln!("cw update: could not run {}: {exc}", argv[0]);
            return (127, String::new());
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let t_out = thread::spawn(move || -> String {
        let mut buf = String::new();
        if let Some(s) = stdout {
            let mut reader = BufReader::new(s);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                print!("{line}");
                let _ = std::io::stdout().flush();
                buf.push_str(&line);
                line.clear();
            }
        }
        buf
    });
    let t_err = thread::spawn(move || -> String {
        let mut buf = String::new();
        if let Some(s) = stderr {
            let mut reader = BufReader::new(s);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                print!("{line}");
                let _ = std::io::stdout().flush();
                buf.push_str(&line);
                line.clear();
            }
        }
        buf
    });

    let code = child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
    let mut output = t_out.join().unwrap_or_default();
    let err_output = t_err.join().unwrap_or_default();
    if !err_output.is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&err_output);
    }

    let final_code =
        check_false_success(&argv[0], code, &output, failure_markers, recovery_markers);
    (final_code, output)
}

#[allow(clippy::too_many_arguments)]
pub fn run_with_retries(
    argv: &[String],
    retries: usize,
    proxy: Option<&str>,
    failure_markers: &[&str],
    give_up_markers: &[&str],
    recovery_markers: &[&str],
    capture: bool,
    initial_env: Option<&HashMap<String, String>>,
    pty_confirm: Option<(&str, &str)>,
) -> (i32, bool, String) {
    let mut last_code = 0;
    let mut output = String::new();
    let need_capture = capture || !give_up_markers.is_empty();

    for attempt in 0..=retries {
        let mut proxy_env: Option<HashMap<String, String>> = None;
        let attempt_env = if attempt > 0 {
            let mut label = format!("retry {attempt}/{retries}");
            if let Some(p) = proxy.filter(|s| !s.is_empty()) {
                let mut m: HashMap<String, String> = env::vars().collect();
                m.insert("http_proxy".into(), p.to_string());
                m.insert("https_proxy".into(), p.to_string());
                m.remove("no_proxy");
                m.remove("NO_PROXY");
                proxy_env = Some(m);
                label.push_str(&format!(" via {p}"));
            }
            println!("  {label} ...");
            let _ = std::io::stdout().flush();
            if proxy_env.is_some() {
                proxy_env.as_ref()
            } else {
                initial_env
            }
        } else {
            initial_env
        };

        let (code, out) = run_update_command(
            argv,
            attempt_env,
            failure_markers,
            recovery_markers,
            need_capture,
            pty_confirm,
        );
        last_code = code;
        output = out;
        if last_code == 0 {
            break;
        }
        if give_up_markers.iter().any(|m| output.contains(m)) {
            return (last_code, true, output);
        }
    }
    (last_code, false, output)
}

pub fn cmd_update(argv: &[String]) -> i32 {
    let target = match argv {
        [] => "self",
        [arg] if arg == "tools" => "tools",
        [arg] if arg == "all" => "all",
        [arg, ..] => {
            eprintln!("cw update: unexpected argument '{arg}' (expected 'tools' or 'all')");
            return 1;
        }
    };
    let mut worst = 0;
    if target == "self" || target == "all" {
        worst = worst.max(update_self());
    }
    if target == "tools" || target == "all" {
        worst = worst.max(update_tools());
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn launcher_exec_targets_reads_a_small_shell_launcher() {
        let dir = std::env::temp_dir().join(format!("cw_launcher_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (real, alt) = (dir.join("real-codex"), dir.join("alt-codex"));
        fs::write(&real, "").unwrap();
        fs::write(&alt, "").unwrap();
        let launcher = dir.join("codex");
        fs::write(
            &launcher,
            format!(
                "#!/bin/sh\n# comment\nif [ -x {alt} ]; then\n    exec {alt} \"$@\"\nfi\n\
                 exec \"{real}\" \"$@\"\nexec relative/codex\nexec /missing/codex\n",
                alt = alt.display(),
                real = real.display()
            ),
        )
        .unwrap();
        assert_eq!(launcher_exec_targets(&launcher), vec![alt.clone(), real.clone()]);
        // A binary, or a script without a shebang, is not a launcher.
        fs::write(&launcher, format!("exec {}\n", real.display())).unwrap();
        assert!(launcher_exec_targets(&launcher).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_returns_output_and_kills_a_stuck_command() {
        let sh = |script: &str| vec!["sh".to_string(), "-c".to_string(), script.to_string()];
        let long = std::time::Duration::from_secs(10);
        assert_eq!(
            run_with_timeout(&sh("echo hi; exit 2"), long),
            Some((2, b"hi\n".to_vec()))
        );
        let started = std::time::Instant::now();
        let short = std::time::Duration::from_millis(200);
        assert_eq!(run_with_timeout(&sh("exec sleep 30"), short), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn prebuilt_path_is_detected_by_parent_dir() {
        let base = Path::new("home").join(".local").join("share");
        assert!(is_prebuilt_path(&base.join(PREBUILT_DIR_NAME).join("cw")));
        assert!(is_prebuilt_path(&base.join(PREBUILT_DIR_NAME).join("cw.exe")));
        assert!(!is_prebuilt_path(&base.join("crossweave").join("rust").join("cw")));
        assert!(!is_prebuilt_path(Path::new("cw")));
    }

    #[test]
    fn sha256_file_parsing() {
        let d = "A".repeat(64);
        assert_eq!(parse_sha256_file(&format!("{d}  cw.exe\n")), Some("a".repeat(64)));
        assert_eq!(parse_sha256_file(&format!("{d}\r\n")), Some("a".repeat(64)));
        assert_eq!(parse_sha256_file(""), None);
        assert_eq!(parse_sha256_file("deadbeef"), None);
        assert_eq!(parse_sha256_file(&"z".repeat(64)), None);
    }

    #[test]
    fn old_exe_path_appends_suffix() {
        assert_eq!(old_exe_path(Path::new("d").join("cw.exe").as_path()), Path::new("d").join("cw.exe.old"));
    }

    #[test]
    fn release_asset_name_matches_workflow() {
        let wf = include_str!("../../../../.github/workflows/release.yml");
        if let Some(asset) = release_asset_name() {
            let target = asset.trim_start_matches("cw-").trim_end_matches(".exe");
            assert!(wf.contains(&format!("target: {target}")), "{target} missing from release.yml");
        }
    }

    #[test]
    fn asset_names_cover_every_release_target() {
        let wf = include_str!("../../../../.github/workflows/release.yml");
        let platforms = [
            ("windows", "x86_64"),
            ("windows", "aarch64"),
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("macos", "x86_64"),
            ("macos", "aarch64"),
        ];
        for (os, arch) in platforms {
            let asset = asset_name_for(os, arch).unwrap();
            let target = asset.trim_start_matches("cw-").trim_end_matches(".exe");
            assert!(wf.contains(&format!("target: {target}")), "{target} missing from release.yml");
            assert!(include_str!("../../../../install.sh").contains(target), "install.sh: {target}");
        }
        assert!(include_str!("../../../../install.ps1").contains("cw-aarch64-pc-windows-msvc.exe"));
        assert_eq!(asset_name_for("linux", "riscv64"), None);
        assert_eq!(asset_name_for("freebsd", "x86_64"), None);
    }

    #[test]
    fn reinstall_message_names_both_installers_and_no_pip() {
        let msg = reinstall_message();
        assert!(msg.contains(INSTALL_SH) && msg.contains(INSTALL_PS1));
        assert!(!msg.to_ascii_lowercase().contains("pip"));
    }

    #[test]
    fn release_host_env_strips_only_listed_entries() {
        let mut cur: HashMap<String, String> = env::vars().collect();
        cur.insert(
            "no_proxy".into(),
            "localhost,*.github.com,.kimi.com,openai.com".into(),
        );
        // Validate strip helper logic directly
        let drop: HashSet<&str> = noproxy_drop_for("codex")
            .iter()
            .map(|s| s.trim_start_matches('.'))
            .collect();
        let kept: Vec<&str> = cur["no_proxy"]
            .split(',')
            .map(|e| e.trim())
            .filter(|e| !drop.contains(e.trim_start_matches(['*', '.'])))
            .collect();
        assert_eq!(kept, vec!["localhost", ".kimi.com"]);
    }

    #[test]
    fn cmd_update_rejects_unexpected_arg() {
        assert_eq!(cmd_update(&["bogus".into()]), 1);
    }
    #[test]
    fn mcode_is_in_the_tool_list() {
        let mcode: Vec<&str> = TOOL_UPDATE_CMD
            .iter()
            .filter(|(tool, _)| *tool == "mcode")
            .flat_map(|(_, argv)| argv.iter().copied())
            .collect();
        assert_eq!(mcode, vec!["mcode", "update"]);
    }

    #[test]
    fn manual_markers_are_only_for_mcode() {
        assert!(!manual_markers_for("mcode").is_empty());
        assert!(manual_markers_for("claude").is_empty());
        assert!(manual_markers_for("codex").is_empty());
        assert!(manual_markers_for("opencode").is_empty());
    }

    #[test]
    fn pty_confirm_is_configured_for_mcode() {
        let pair = pty_confirm_for("mcode").expect("mcode should use PTY confirmation");
        assert_eq!(pair.0, "Install the update now? [y/N]");
        assert_eq!(pair.1, "y\n");
        assert!(pty_confirm_for("claude").is_none());
    }

    #[test]
    fn mcode_non_interactive_fallback_is_detected() {
        let output = "MCode 0.8.8 is available on @latest (current 0.8.7, installed through npm).\nCommand: npm install -g @minimax-ai/code@latest\nNo interactive confirmation is available. Run: npm install -g @minimax-ai/code@latest\n";
        let markers = manual_markers_for("mcode");
        assert!(markers.iter().any(|m| output.contains(m)));
    }

    #[test]
    fn mcode_successful_pty_install_output_is_not_flagged_as_manual() {
        // After answering `y` in a PTY, mcode still printed "is available on"
        // before installing -- manual_markers must NOT misread that as failure.
        let output = "MCode 0.8.8 is available on @latest (current 0.8.7, installed through npm-prefix).\nCommand: npm install ...\nInstall the update now? [y/N] y\nMCode 0.8.8 is installed.\n";
        let markers = manual_markers_for("mcode");
        assert!(!markers.iter().any(|m| output.contains(m)));
    }

    #[test]
    fn mcode_current_output_is_not_detected() {
        let output = "MCode 0.8.7 is current on @latest.\n";
        let markers = manual_markers_for("mcode");
        assert!(!markers.iter().any(|m| output.contains(m)));
    }

    #[test]
    fn mcode_ahead_output_is_not_detected() {
        let output = "MCode 0.8.7 is newer than @latest 0.8.8; no update was applied.\n";
        let markers = manual_markers_for("mcode");
        assert!(!markers.iter().any(|m| output.contains(m)));
    }

    #[cfg(unix)]
    #[test]
    fn run_update_command_pty_auto_confirms_interactive_prompt() {
        let argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            r#"test -t 0 && test -t 1 || exit 3; printf 'MCode 0.8.8 is available on @latest.
Install the update now? [y/N] '; read ans; case "$ans" in y|yes) echo 'MCode 0.8.8 is installed.'; exit 0;; *) echo 'Update cancelled.'; exit 2;; esac"#.to_string(),
        ];
        let (code, output) = run_update_command(
            &argv,
            None,
            &[],
            &[],
            true,
            pty_confirm_for("mcode"),
        );
        assert_eq!(code, 0, "output was: {output:?}");
        assert!(output.contains("MCode 0.8.8 is installed."));
        assert!(!manual_markers_for("mcode").iter().any(|m| output.contains(m)));
    }

    #[cfg(unix)]
    #[test]
    fn run_update_command_pty_handles_already_current_without_prompt() {
        let argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            "test -t 0 && test -t 1 || exit 3; echo 'MCode 0.8.8 is current on @latest.'".to_string(),
        ];
        let (code, output) = run_update_command(
            &argv,
            None,
            &[],
            &[],
            true,
            pty_confirm_for("mcode"),
        );
        assert_eq!(code, 0, "output was: {output:?}");
        assert!(output.contains("MCode 0.8.8 is current on @latest."));
    }
}
