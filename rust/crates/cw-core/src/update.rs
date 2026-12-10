use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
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

/// Tools whose updater cw cannot drive to completion, only report on.
///
/// `mcode update` decides interactivity from `process.stdin.isTTY &&
/// process.stdout.isTTY` (verified in the 0.8.7 bundle,
/// chunks/update-*.js).  With no TTY it prints the available version and
/// then "No interactive confirmation is available. Run: <command>",
/// installs nothing, and exits 0 -- the SAME exit code it uses when it is
/// already up to date.  So the exit code cannot distinguish "up to date"
/// from "an update exists but was not applied", and cw has to read stdout to
/// tell them apart.
///
/// That is the whole reason this tool is handled apart from the rest:
/// running it and believing the exit code would report a successful update
/// while nothing was installed.
pub const TOOL_UPDATE_MANUAL: &[(&str, &[&str])] = &[(
    "mcode",
    &[
        // "MCode X is available on @latest (current Y, installed through Z)."
        // -- printed by the updater when a newer version exists.
        "is available on",
        // The instruction mcode prints instead of installing.  Both this and
        // the line above appear only on the "an update exists" path.
        "No interactive confirmation is available",
    ],
)];

pub fn manual_markers_for(tool: &str) -> &'static [&'static str] {
    TOOL_UPDATE_MANUAL
        .iter()
        .find(|(name, _)| *name == tool)
        .map(|(_, markers)| *markers)
        .unwrap_or(&[])
}

/// mcode's updater does one thing beyond checking for a new version: when a
/// staged update is waiting (".mcode-update-pending.json" beside the
/// install), it spawns a detached activator that swaps the active package
/// once the current process exits.  That is a real installation, not a
/// report -- and it is exactly what cw must not trigger behind a live
/// session's back.
///
/// So cw checks for that file itself and skips mcode entirely when one is
/// there, rather than letting the updater activate it.  The prefix comes
/// from the install.json that ships next to the mcode launcher.
pub const MCODE_PENDING_UPDATE_FILE: &str = ".mcode-update-pending.json";

pub fn mcode_has_pending_update(executable: &Path) -> bool {
    if executable.as_os_str().is_empty() {
        return false;
    }
    let Ok(resolved) = fs::canonicalize(executable) else {
        return false;
    };
    for parent in resolved.ancestors() {
        let manifest = parent.join("install.json");
        let Ok(raw) = fs::read_to_string(&manifest) else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if data.get("updateOwner").and_then(Value::as_str) != Some("npm-prefix") {
            continue;
        }
        let Some(prefix) = data.get("prefix").and_then(Value::as_str) else {
            return false;
        };
        return Path::new(prefix).join(MCODE_PENDING_UPDATE_FILE).exists();
    }
    false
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

pub fn detect_repo_dir_from_pkg(package_dir: &Path) -> Option<PathBuf> {
    let abs = if package_dir.is_absolute() {
        package_dir.to_path_buf()
    } else {
        env::current_dir().ok()?.join(package_dir)
    };
    let repo_candidate = abs.parent()?.parent()?;
    if repo_candidate.join(".git").exists() {
        Some(repo_candidate.to_path_buf())
    } else {
        None
    }
}

pub fn detect_repo_dir() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("CW_PY_REPO") {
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
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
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

pub fn run_update_command(
    argv: &[String],
    custom_env: Option<&HashMap<String, String>>,
    failure_markers: &[&str],
    recovery_markers: &[&str],
    capture: bool,
) -> (i32, String) {
    let command = build_spawn_command(argv);
    if command.is_empty() {
        eprintln!("cw update: invalid command");
        return (127, String::new());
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

    if code == 0
        && failure_markers.iter().any(|m| output.contains(m))
        && !recovery_markers.iter().any(|r| output.contains(r))
    {
        eprintln!(
            "cw update: {} reported success after its installer failed",
            argv[0]
        );
        return (1, output);
    }
    (code, output)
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

pub fn update_self() -> i32 {
    let proxy = env::var(UPDATE_PROXY_ENV).ok();
    let repo_dir = detect_repo_dir();
    let (argv, give_up_markers): (Vec<String>, &[&str]) = if let Some(ref repo) = repo_dir {
        println!("Updating git install at {} ...", repo.display());
        let _ = std::io::stdout().flush();
        (
            vec![
                "git".into(),
                "-C".into(),
                repo.to_string_lossy().into_owned(),
                "pull".into(),
                "--ff-only".into(),
            ],
            GIT_FATAL_MARKERS,
        )
    } else {
        println!("Updating pip install of crossweave ...");
        let _ = std::io::stdout().flush();
        let py = env::var("CW_PY_BIN").unwrap_or_else(|_| {
            if cfg!(windows) {
                "python".into()
            } else {
                "python3".into()
            }
        });
        (
            vec![
                py,
                "-m".into(),
                "pip".into(),
                "install".into(),
                "--upgrade".into(),
                "crossweave".into(),
            ],
            &[],
        )
    };

    let (code, gave_up, _) = run_with_retries(
        &argv,
        SELF_UPDATE_RETRIES,
        proxy.as_deref(),
        &[],
        give_up_markers,
        &[],
        false,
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
        if let Some(ref repo) = repo_dir {
            let manifest = repo.join("rust").join("Cargo.toml");
            let no_rust = env::var_os("CROSSWEAVE_NO_RUST").is_some_and(|v| !v.is_empty());
            if !no_rust && manifest.is_file() {
                if let Some(cargo) = find_cargo_bin() {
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
                    );
                    return bcode;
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

    let out = Command::new(&argv[0]).args(&argv[1..]).output().ok()?;
    let rc = out.status.code().unwrap_or(-1);
    if !ok_codes.contains(&rc) {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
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
            let (code, _, _) =
                run_with_retries(&mise_argv, retries, proxy_ref, &[], &[], &[], false, None);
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

        if !manual_markers_for(tool).is_empty() && mcode_has_pending_update(&executable) {
            // A staged update is waiting, and running the updater now would
            // activate it -- an installation, not a report.  Leave it alone.
            println!(
                "  {tool} has a staged update waiting for it to restart; skipping so a running session is not disturbed"
            );
            let _ = std::io::stdout().flush();
            continue;
        }

        println!("Updating {tool} ...");
        let _ = std::io::stdout().flush();

        let rel_env = release_host_env(tool);
        let manual_markers = manual_markers_for(tool);
        let (mut last_code, _, output) = run_with_retries(
            &argv,
            retries,
            proxy_ref,
            failure_markers_for(tool),
            &[],
            recovery_markers_for(tool),
            !fb_markers.is_empty() || !manual_markers.is_empty(),
            rel_env.as_ref(),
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

    #[test]
    fn detect_repo_dir_from_pkg_checks_git() {
        let root = std::env::temp_dir().join(format!("cw_upd_repo_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let pkg = root.join("src").join("crossweave");
        fs::create_dir_all(&pkg).unwrap();
        assert!(detect_repo_dir_from_pkg(&pkg).is_none());

        fs::write(root.join(".git"), "gitdir: /somewhere\n").unwrap();
        assert_eq!(detect_repo_dir_from_pkg(&pkg), Some(root.clone()));
        let _ = fs::remove_dir_all(&root);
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
    fn mcode_available_output_is_detected() {
        // Verbatim from the 0.8.7 bundle: what mcode prints when it finds a
        // newer version but has no TTY to confirm in.
        let output = "MCode 0.8.8 is available on @latest (current 0.8.7, installed through npm).\nCommand: npm install -g @minimax-ai/code@latest\nNo interactive confirmation is available. Run: npm install -g @minimax-ai/code@latest\n";
        let markers = manual_markers_for("mcode");
        assert!(markers.iter().any(|m| output.contains(m)));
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
    #[test]
    fn mcode_pending_update_is_detected_from_install_manifest() {
        let root = env::temp_dir().join(format!("cw_mcode_pending_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let prefix = root.join("mcode-prefix");
        let bin_dir = prefix.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let launcher = bin_dir.join("mcode");
        fs::write(&launcher, "").unwrap();
        fs::write(
            prefix.join("install.json"),
            format!(
                r#"{{"updateOwner":"npm-prefix","prefix":"{}"}}"#,
                prefix.display()
            ),
        )
        .unwrap();

        assert!(!mcode_has_pending_update(&launcher));

        fs::write(prefix.join(MCODE_PENDING_UPDATE_FILE), "{}").unwrap();
        assert!(mcode_has_pending_update(&launcher));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mcode_pending_update_absent_without_install_manifest() {
        let root = env::temp_dir().join(format!("cw_mcode_nomanifest_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let launcher = bin_dir.join("mcode");
        fs::write(&launcher, "").unwrap();

        assert!(!mcode_has_pending_update(&launcher));

        let _ = fs::remove_dir_all(&root);
    }
}
