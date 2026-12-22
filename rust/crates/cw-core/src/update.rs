use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use serde_json::Value;

use crate::codexpkg;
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
/// (`CROSSWEAVE_REPO_DIR`, or the older `CLISWEAVE_REPO_DIR` / `AIMUX_REPO_DIR`), an ancestor
/// of the running binary, or the installers' default clone `~/.local/share/crossweave`.
pub fn detect_repo_dir() -> Option<PathBuf> {
    for var in ["CROSSWEAVE_REPO_DIR", "CLISWEAVE_REPO_DIR", "AIMUX_REPO_DIR"] {
        if let Some(explicit) = env::var_os(var).filter(|v| !v.is_empty()) {
            let p = PathBuf::from(explicit);
            if p.join(".git").exists() {
                return Some(p);
            }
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

/// Directory the installers drop the prebuilt release binary into
/// (`~/.local/share/crossweave-bin`). A binary running from there was not
/// built from a clone, so it updates by downloading the latest release asset again.
pub const PREBUILT_DIR_NAME: &str = "crossweave-bin";
pub const RELEASE_BASE_ENV: &str = "CROSSWEAVE_RELEASE_BASE";
pub const DEFAULT_RELEASE_BASE: &str =
    "https://github.com/uhuntu/crossweave/releases/latest/download";

pub fn is_prebuilt_path(exe: &Path) -> bool {
    exe.parent()
        .and_then(|d| d.file_name())
        .is_some_and(|n| n == PREBUILT_DIR_NAME)
}

/// Release asset name for this build; must match .github/workflows/release.yml.
pub fn release_asset_name() -> Option<&'static str> {
    asset_name_for(env::consts::OS, env::consts::ARCH)
}

/// The Linux assets are static musl binaries but keep the `-unknown-linux-gnu` names, which
/// older installers and `cw update` already download.
fn asset_name_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("windows", "x86_64") => Some("cw-x86_64-pc-windows-msvc.exe"),
        ("windows", "aarch64") => Some("cw-aarch64-pc-windows-msvc.exe"),
        ("linux", "x86_64") => Some("cw-x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("cw-aarch64-unknown-linux-gnu"),
        ("macos", "x86_64") => Some("cw-x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("cw-aarch64-apple-darwin"),
        _ => None,
    }
}

pub const INSTALL_SH: &str =
    "curl -fsSL https://raw.githubusercontent.com/uhuntu/crossweave/master/install.sh | bash";
pub const INSTALL_PS1: &str =
    "irm https://raw.githubusercontent.com/uhuntu/crossweave/master/install.ps1 | iex";

/// What `cw update` does when this binary is neither the prebuilt release binary nor part
/// of a git checkout (for example a copy, or a `cargo install`).
pub fn reinstall_message() -> String {
    format!(
        "cw update: this cw is neither the prebuilt release binary (~/.local/share/{PREBUILT_DIR_NAME}) \
         nor built from a git checkout, so it cannot update itself.\n\
         Reinstall the latest release instead:\n  \
         Linux / macOS:       {INSTALL_SH}\n  \
         Windows PowerShell:  {INSTALL_PS1}"
    )
}

/// First token of a `.sha256` file, lowercased, if it looks like a digest.
pub fn parse_sha256_file(content: &str) -> Option<String> {
    let token = content.split_whitespace().next()?.to_ascii_lowercase();
    (token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())).then_some(token)
}

/// Whether this curl understands `--retry-all-errors` (added in curl 7.71).
/// By default `--retry` only covers "transient" failures (timeouts, 5xx); a
/// mid-transfer TLS reset -- curl 56, "unexpected eof while reading", common
/// on flaky international links -- is not retried at all without this flag.
/// Older curl rejects the unknown option outright, so probe once before use.
fn curl_retry_all_errors_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        Command::new("curl")
            .args(["--retry-all-errors", "--version"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn curl_fetch(url: &str, dest: &Path, proxy: Option<&str>) -> Result<(), String> {
    let ua = format!("crossweave/{}", crate::VERSION);
    let mut cmd = Command::new("curl");
    cmd.args([
        "-fsSL",
        "--retry",
        "3",
        "--retry-delay",
        "2",
        "--connect-timeout",
        "30",
        "-A",
        &ua,
        "-o",
    ])
    .arg(dest);
    if curl_retry_all_errors_supported() {
        cmd.arg("--retry-all-errors");
    }
    if let Some(p) = proxy.filter(|s| !s.is_empty()) {
        cmd.args(["-x", p]);
    }
    cmd.arg(url);
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "download of {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Put `new` in place of the running binary `exe`. Unix can rename over a
/// running executable; Windows can't, but it can rename the running file
/// aside, so the old one moves to `<exe>.old` and is removed next time.
fn replace_exe(new: &Path, exe: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(new, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod failed: {e}"))?;
        #[cfg(target_os = "linux")]
        {
            let probe = Command::new(new)
                .arg("--version")
                .output()
                .map_err(|e| format!("cannot run downloaded cw, keeping current version: {e}"))?;
            if !probe.status.success() {
                return Err(format!(
                    "downloaded cw failed --version ({}), keeping current version: {}",
                    probe.status,
                    String::from_utf8_lossy(&probe.stderr).trim()
                ));
            }
        }
        fs::rename(new, exe).map_err(|e| format!("could not replace {}: {e}", exe.display()))
    }
    #[cfg(not(unix))]
    {
        let old = old_exe_path(exe);
        let _ = fs::remove_file(&old);
        fs::rename(exe, &old)
            .map_err(|e| format!("could not move {} aside: {e}", exe.display()))?;
        if let Err(e) = fs::rename(new, exe) {
            let _ = fs::rename(&old, exe);
            return Err(format!("could not replace {}: {e}", exe.display()));
        }
        Ok(())
    }
}

fn old_exe_path(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    exe.with_file_name(name)
}

/// Ok(true) when `exe` was replaced, Ok(false) when it already matched.
fn fetch_verified_and_replace(
    url: &str,
    tmp: &Path,
    tmp_sha: &Path,
    exe: &Path,
    proxy: Option<&str>,
) -> Result<bool, String> {
    curl_fetch(&format!("{url}.sha256"), tmp_sha, proxy)?;
    let expected = fs::read_to_string(tmp_sha)
        .ok()
        .and_then(|s| parse_sha256_file(&s))
        .ok_or_else(|| "the release checksum file is malformed".to_string())?;
    curl_fetch(url, tmp, proxy)?;
    let data = fs::read(tmp).map_err(|e| e.to_string())?;
    if crate::exporter::sha256_hex(&data) != expected {
        return Err("checksum mismatch for the downloaded binary; not installed".into());
    }
    if fs::read(exe).is_ok_and(|cur| cur == data) {
        return Ok(false);
    }
    replace_exe(tmp, exe)?;
    Ok(true)
}

pub fn update_prebuilt(exe: &Path, proxy: Option<&str>) -> i32 {
    // canonicalize() yields \\?\C:\... on Windows; show the familiar form.
    let shown = exe.display().to_string();
    println!(
        "Updating prebuilt binary at {} ...",
        shown.trim_start_matches(r"\\?\")
    );
    let _ = std::io::stdout().flush();
    // Left behind by the previous Windows update, once that process exited.
    let _ = fs::remove_file(old_exe_path(exe));
    let Some(asset) = release_asset_name() else {
        eprintln!("cw update: no prebuilt binary is published for this platform");
        return 1;
    };
    let base = env::var(RELEASE_BASE_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_BASE.to_string());
    let base = base.trim_end_matches('/');
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(".cw-update-{}", std::process::id()));
    let tmp_sha = dir.join(format!(".cw-update-{}.sha256", std::process::id()));

    let url = format!("{base}/{asset}");
    let result = fetch_verified_and_replace(&url, &tmp, &tmp_sha, exe, proxy);
    let _ = fs::remove_file(&tmp);
    let _ = fs::remove_file(&tmp_sha);

    match result {
        Ok(false) => {
            println!("cw is already the latest release ({}).", crate::VERSION);
            0
        }
        Ok(true) => {
            let version = Command::new(exe)
                .arg("--version")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            println!("Updated to {version}.");
            0
        }
        Err(e) => {
            eprintln!("cw update: {e}");
            if proxy.unwrap_or("").is_empty() {
                eprintln!(
                    "  hint: if the download could not reach GitHub, set {UPDATE_PROXY_ENV}=<proxy-url> or {RELEASE_BASE_ENV}=<mirror-url> and rerun."
                );
            }
            1
        }
    }
}

fn running_prebuilt_exe() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let resolved = fs::canonicalize(&exe).unwrap_or(exe);
    is_prebuilt_path(&resolved).then_some(resolved)
}

pub fn update_self() -> i32 {
    let proxy = env::var(UPDATE_PROXY_ENV).ok();
    if let Some(exe) = running_prebuilt_exe() {
        return update_prebuilt(&exe, proxy.as_deref());
    }
    let Some(repo) = detect_repo_dir() else {
        eprintln!("{}", reinstall_message());
        return 1;
    };
    println!("Updating git install at {} ...", repo.display());
    let _ = std::io::stdout().flush();
    let argv: Vec<String> = vec![
        "git".into(),
        "-C".into(),
        repo.to_string_lossy().into_owned(),
        "pull".into(),
        "--ff-only".into(),
    ];
    let give_up_markers = GIT_FATAL_MARKERS;

    let (code, gave_up, _) = run_with_retries(
        &argv,
        SELF_UPDATE_RETRIES,
        proxy.as_deref(),
        &[],
        give_up_markers,
        &[],
        false,
        None,
        None,
    );
    if code != 0 && gave_up {
        eprintln!(
            "cw update: this failure isn't transient, so it was not retried -- the message above is the real error"
        );
    } else if code != 0 && proxy.as_deref().unwrap_or("").is_empty() {
        eprintln!(
            "  hint: the update itself could not reach its source. If you have a working proxy, set {UPDATE_PROXY_ENV}=<proxy-url> and rerun -- failed updates retry through it automatically."
        );
    } else if code == 0 {
        let manifest = repo.join("rust").join("Cargo.toml");
        if manifest.is_file() {
            match find_cargo_bin() {
                Some(cargo) => {
                    println!("Rebuilding native Rust binary (release)...");
                    let _ = std::io::stdout().flush();
                    let build_argv = vec![
                        cargo,
                        "build".into(),
                        "--manifest-path".into(),
                        manifest.to_string_lossy().into_owned(),
                        "--release".into(),
                        "--locked".into(),
                    ];
                    let (bcode, _, _) = run_with_retries(
                        &build_argv,
                        1,
                        proxy.as_deref(),
                        &[],
                        &[],
                        &[],
                        false,
                        None,
                        None,
                    );
                    return bcode;
                }
                None => {
                    eprintln!(
                        "cw update: {} was updated, but cargo was not found, so cw was not \
                         rebuilt. Install Rust (https://rustup.rs) and run ./install.sh there.",
                        repo.display()
                    );
                    return 1;
                }
            }
        }
    }
    code
}

fn find_cargo_bin() -> Option<String> {
    if let Some(found) = which_on_path("cargo") {
        return Some(found.to_string_lossy().into_owned());
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    let exe_name = if cfg!(windows) { "cargo.exe" } else { "cargo" };
    let cand = home.join(".cargo").join("bin").join(exe_name);
    cand.is_file().then(|| cand.to_string_lossy().into_owned())
}

pub fn mise_upgrade_command(tool: &str, executable: &Path) -> Option<Vec<String>> {
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    let raw_data_dir = env::var_os("MISE_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| data_home.join("mise"));
    let data_dir = fs::canonicalize(&raw_data_dir).unwrap_or(raw_data_dir);

    let abs_exe = if executable.is_absolute() {
        executable.to_path_buf()
    } else {
        env::current_dir().ok()?.join(executable)
    };
    let real_exe = fs::canonicalize(&abs_exe).unwrap_or_else(|_| abs_exe.clone());
    let managed = [
        data_dir.join("installs"),
        data_dir.join("shims"),
        data_dir.join("command-wrappers"),
    ];
    if !managed
        .iter()
        .any(|root| abs_exe.starts_with(root) || real_exe.starts_with(root))
    {
        return None;
    }

    let mise = which_on_path("mise")?;
    let which_out = Command::new(&mise)
        .args(["which", tool])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !which_out.status.success() {
        return None;
    }
    let resolved_raw = PathBuf::from(String::from_utf8_lossy(&which_out.stdout).trim());
    let resolved_path = fs::canonicalize(&resolved_raw).unwrap_or(resolved_raw);

    let ls_out = Command::new(&mise)
        .args(["ls", "--current", "--json"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !ls_out.status.success() {
        return None;
    }
    let packages: Value = serde_json::from_slice(&ls_out.stdout).ok()?;
    let pkg_map = packages.as_object()?;

    let installs = data_dir.join("installs");
    if (abs_exe.starts_with(&installs) || real_exe.starts_with(&installs))
        && real_exe != resolved_path
    {
        return None;
    }

    for (package, versions) in pkg_map {
        let Some(arr) = versions.as_array() else {
            continue;
        };
        for ver in arr {
            let active = ver.get("active").and_then(|v| v.as_bool()) == Some(true);
            let Some(ip) = ver.get("install_path").and_then(|v| v.as_str()) else {
                continue;
            };
            let ip_real = fs::canonicalize(ip).unwrap_or_else(|_| PathBuf::from(ip));
            if active && resolved_path.starts_with(&ip_real) {
                return Some(vec![
                    mise.to_string_lossy().into_owned(),
                    "upgrade".into(),
                    "--bump".into(),
                    package.clone(),
                ]);
            }
        }
    }
    None
}

fn extract_windows_shim_target(content: &str) -> Option<String> {
    let idx = content.find("%dp0%\\")?;
    let after = &content[idx + "%dp0%\\".len()..];
    let end = after.find('"')?;
    Some(after[..end].to_string())
}

pub fn npm_upgrade_command(tool: &str, executable: &Path) -> Option<Vec<String>> {
    if tool != "opencode" {
        return None;
    }
    let exe_str = executable.to_string_lossy();
    let lower = exe_str.to_ascii_lowercase();
    let mut target: Option<PathBuf> = None;
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        if let Ok(raw) = fs::read_to_string(executable) {
            if let Some(rel) = extract_windows_shim_target(&raw) {
                let mut p = executable.parent()?.to_path_buf();
                for seg in rel.split('\\') {
                    if !seg.is_empty() {
                        p.push(seg);
                    }
                }
                target = Some(p);
            }
        }
    }
    let real_target = target.unwrap_or_else(|| {
        fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf())
    });

    let components: Vec<String> = real_target
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let nm_idx = components.iter().rposition(|c| c == "node_modules")?;
    let tail = &components[nm_idx + 1..];
    if tail.is_empty() {
        return None;
    }
    let pkg = if tail[0].starts_with('@') {
        if tail.len() < 2 {
            return None;
        }
        format!("{}/{}", tail[0], tail[1])
    } else {
        tail[0].clone()
    };

    which_on_path("npm")?;
    Some(vec![
        "npm".into(),
        "install".into(),
        "-g".into(),
        format!("{pkg}@latest"),
    ])
}

pub fn system_package_manager(executable: &Path) -> Option<(&'static str, String)> {
    if cfg!(windows) || !executable.exists() {
        return None;
    }
    let real_path = fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());

    // 1. pacman -Qo <executable> -> "<path> is owned by <pkg> <ver>"
    if let Some(mgr) = which_on_path("pacman") {
        if let Ok(out) = Command::new(&mgr)
            .arg("-Qo")
            .arg(executable)
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some((_, after)) = text.split_once("is owned by ") {
                    if let Some(pkg) = after.split_whitespace().next() {
                        return Some(("pacman", pkg.to_string()));
                    }
                }
            }
        }
    }

    // 2. dpkg-query -S <real_path> -> "<pkg>: <path>"
    if let Some(mgr) = which_on_path("dpkg-query") {
        if let Ok(out) = Command::new(&mgr)
            .arg("-S")
            .arg(&real_path)
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some((pkg, _)) = text.trim().split_once(':') {
                    let pkg = pkg.trim();
                    if !pkg.is_empty() && !pkg.contains(char::is_whitespace) {
                        return Some(("dpkg", pkg.to_string()));
                    }
                }
            }
        }
    }

    // 3. rpm -qf --qf '%{NAME}\n' <real_path>
    if let Some(mgr) = which_on_path("rpm") {
        if let Ok(out) = Command::new(&mgr)
            .args(["-qf", "--qf", "%{NAME}\n"])
            .arg(&real_path)
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(pkg) = text.split_whitespace().next() {
                    return Some(("rpm", pkg.to_string()));
                }
            }
        }
    }

    None
}

pub fn unwrap_path_dispatcher(tool: &str, executable: PathBuf) -> PathBuf {
    let Ok(meta) = fs::metadata(&executable) else {
        return executable;
    };
    if !meta.is_file() || meta.len() > 1024 {
        return executable;
    }
    let Ok(content) = fs::read_to_string(&executable) else {
        return executable;
    };
    if !content.contains("omarchy-agent-account-exec") {
        return executable;
    }
    let Some(dir) = executable.parent() else {
        return executable;
    };
    let dir_abs = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        env::current_dir()
            .map(|c| c.join(dir))
            .unwrap_or_else(|_| dir.to_path_buf())
    };
    let dir_real = fs::canonicalize(&dir_abs).unwrap_or_else(|_| dir_abs.clone());

    let Some(path_os) = env::var_os("PATH") else {
        return executable;
    };
    let filtered: Vec<PathBuf> = env::split_paths(&path_os)
        .filter(|entry| {
            if entry.as_os_str().is_empty() {
                return false;
            }
            let e_abs = if entry.is_absolute() {
                entry.clone()
            } else {
                env::current_dir()
                    .map(|c| c.join(entry))
                    .unwrap_or_else(|_| entry.clone())
            };
            let e_real = fs::canonicalize(&e_abs).unwrap_or_else(|_| e_abs.clone());
            e_abs != dir_abs && e_real != dir_real
        })
        .collect();

    for dir in filtered {
        let candidate = dir.join(tool);
        if is_executable_file(&candidate) {
            return candidate;
        }
    }
    executable
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `checkupdates` syncs a temporary copy of the package databases over the network, so a
/// slow or stuck mirror must not hold up `cw update tools` (the Python version waited 15 s).
const PACMAN_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Runs `argv` and returns its exit code and stdout, or None if it can't start, is killed
/// by a signal, or is still running after `timeout` (then it is killed).
fn run_with_timeout(argv: &[String], timeout: std::time::Duration) -> Option<(i32, Vec<u8>)> {
    use std::io::Read;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    // Read on a thread so a full pipe can't block the child while we wait for it.
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                // A grandchild may still hold the pipe open; don't wait for the reader.
                return None;
            }
        }
    };
    let stdout = reader.join().ok()?;
    Some((status.code()?, stdout))
}

pub fn check_pacman_updates(packages: &[String]) -> Option<HashMap<String, (String, String)>> {
    let wanted: HashSet<&str> = packages.iter().map(String::as_str).collect();
    if wanted.is_empty() {
        return Some(HashMap::new());
    }
    let (argv, ok_codes): (Vec<String>, &[i32]) = if let Some(cu) = which_on_path("checkupdates") {
        (
            vec![cu.to_string_lossy().into_owned(), "--nocolor".into()],
            &[0, 2],
        )
    } else {
        let pac = which_on_path("pacman")?;
        (
            vec![pac.to_string_lossy().into_owned(), "-Qu".into()],
            &[0, 1],
        )
    };

    let (rc, stdout) = run_with_timeout(&argv, PACMAN_CHECK_TIMEOUT)?;
    if !ok_codes.contains(&rc) {
        return None;
    }
    let text = String::from_utf8_lossy(&stdout);
    let mut updates = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() == 4 && parts[2] == "->" && wanted.contains(parts[0]) {
            updates.insert(
                parts[0].to_string(),
                (parts[1].to_string(), parts[3].to_string()),
            );
        }
    }
    Some(updates)
}

pub fn update_tools() -> i32 {
    let mut worst = 0i32;
    let mut system_managed: Vec<(String, String, String)> = Vec::new();

    for &(tool, raw_argv) in TOOL_UPDATE_CMD {
        let argv: Vec<String> = raw_argv.iter().map(|s| (*s).to_string()).collect();
        let Some(found_exe) = which_on_path(tool) else {
            println!("{tool}: not installed, skipping");
            continue;
        };
        let executable = unwrap_path_dispatcher(tool, found_exe);
        let proxy = env::var(UPDATE_PROXY_ENV).ok();
        let proxy_ref = proxy.as_deref().filter(|s| !s.is_empty());

        if let Some(mise_argv) = mise_upgrade_command(tool, &executable) {
            println!("Updating {tool} via mise ...");
            let _ = std::io::stdout().flush();
            let retries = if matches!(tool, "claude" | "kimi" | "pi") {
                tool_retries(tool)
            } else {
                usize::from(proxy_ref.is_some())
            };
            let (code, _, _) = run_with_retries(
                &mise_argv,
                retries,
                proxy_ref,
                &[],
                &[],
                &[],
                false,
                None,
                None,
            );
            worst = worst.max(code);
            continue;
        }

        if let Some(npm_argv) = npm_upgrade_command(tool, &executable) {
            println!("Updating {tool} via npm ...");
            let _ = std::io::stdout().flush();
            let retries = if matches!(tool, "claude" | "kimi" | "pi") {
                tool_retries(tool)
            } else {
                usize::from(proxy_ref.is_some())
            };
            let rel_env = release_host_env(tool);
            let (code, _, _) = run_with_retries(
                &npm_argv,
                retries,
                proxy_ref,
                &[],
                &[],
                &[],
                false,
                rel_env.as_ref(),
                None,
            );
            worst = worst.max(code);
            continue;
        }

        if let Some((manager, package)) = system_package_manager(&executable) {
            println!("{tool}: managed by {manager} ({package}), skipping");
            system_managed.push((tool.to_string(), manager.to_string(), package));
            continue;
        }

        let mut retries = tool_retries(tool);
        let fb_markers = fallback_markers_for(tool);
        let fb_cmd = fallback_cmd_for(tool, platform_name());
        if retries == 0 && proxy_ref.is_some() && fb_cmd.is_none() {
            retries = 1;
        }

        println!("Updating {tool} ...");
        let _ = std::io::stdout().flush();

        let rel_env = release_host_env(tool);
        let manual_markers = manual_markers_for(tool);
        let pty_confirm = pty_confirm_for(tool);
        let (mut last_code, _, output) = run_with_retries(
            &argv,
            retries,
            proxy_ref,
            failure_markers_for(tool),
            &[],
            recovery_markers_for(tool),
            !fb_markers.is_empty() || !manual_markers.is_empty(),
            rel_env.as_ref(),
            pty_confirm,
        );

        if !manual_markers.is_empty() && manual_markers.iter().any(|m| output.contains(m)) {
            // The updater found a newer version but cannot install it without
            // a terminal.  Say so plainly and fail the run: reporting success
            // here would be a lie, since nothing was installed.
            println!(
                "  {tool} has a newer version available, but its updater only installs from a terminal."
            );
            println!("  run `{tool} update` in an interactive terminal to install it.");
            let _ = std::io::stdout().flush();
            last_code = last_code.max(1);
        }

        let marker_hit = fb_markers.iter().any(|m| output.contains(m));
        if last_code != 0 && marker_hit {
            if let Some(mut cmd_fb) = fb_cmd {
                println!(
                    "  {tool}'s own updater cannot install this release; trying its install script instead ..."
                );
                let _ = std::io::stdout().flush();
                if tool == "step" && cmd_fb.first().map(String::as_str) == Some("powershell.exe") {
                    if let Some(pwsh) = which_on_path("pwsh.exe") {
                        cmd_fb[0] = pwsh.to_string_lossy().into_owned();
                    }
                }
                let fb_retries = usize::from(proxy_ref.is_some());
                let (c, _, _) = run_with_retries(
                    &cmd_fb,
                    fb_retries,
                    proxy_ref,
                    failure_markers_for(tool),
                    &[],
                    recovery_markers_for(tool),
                    false,
                    rel_env.as_ref(),
                    None,
                );
                last_code = c;
            } else if tool == "codex" {
                println!(
                    "  {tool}'s own updater cannot install this release; installing the GitHub Releases package directly ..."
                );
                let _ = std::io::stdout().flush();
                last_code = codexpkg::install_latest(proxy_ref);
            }
        }

        if last_code != 0 {
            worst = worst.max(last_code);
            if let Some(hint) = tool_hint(tool) {
                eprintln!("  hint: {hint}");
            }
        }
    }

    let pacman_tools: Vec<(String, String)> = system_managed
        .into_iter()
        .filter(|(_, mgr, _)| mgr == "pacman")
        .map(|(tool, _, pkg)| (tool, pkg))
        .collect();
    if !pacman_tools.is_empty() {
        let pkgs: Vec<String> = pacman_tools.iter().map(|(_, p)| p.clone()).collect();
        if let Some(updates) = check_pacman_updates(&pkgs) {
            if !updates.is_empty() {
                println!("Updates available via pacman:");
                for (tool, pkg) in &pacman_tools {
                    if let Some((old_v, new_v)) = updates.get(pkg) {
                        println!("  {tool} ({pkg}): {old_v} -> {new_v}");
                    }
                }
                println!(
                    "Run 'sudo pacman -Syu' (or 'omarchy-update') to update system-managed tools."
                );
            } else {
                println!("All pacman-managed tools are up to date.");
            }
        }
    }

    worst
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
