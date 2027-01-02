use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::codexpkg;
use crate::zcode::which_on_path;

use super::{
    fallback_cmd_for, fallback_markers_for, failure_markers_for, manual_markers_for,
    platform_name, pty_confirm_for, recovery_markers_for, release_host_env, run_with_retries,
    tool_hint, tool_retries, TOOL_UPDATE_CMD, UPDATE_PROXY_ENV,
};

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

/// The package that owns `executable`, or the package behind it when it is a small launcher
/// script outside any package (e.g. a `~/.local/bin/codex` that `exec`s `/usr/bin/codex`).
/// Without this, a pacman-installed tool behind such a launcher went to the tool's own
/// updater, which refuses package-manager installs.
fn package_owner(executable: &Path) -> Option<(&'static str, String)> {
    system_package_manager(executable).or_else(|| {
        launcher_exec_targets(executable)
            .iter()
            .find_map(|target| system_package_manager(target))
    })
}

/// Absolute paths a small shell launcher `exec`s, in the order they appear. Empty for
/// anything that isn't a short `#!` script.
pub(crate) fn launcher_exec_targets(path: &Path) -> Vec<PathBuf> {
    let Ok(meta) = fs::metadata(path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > 4096 {
        return Vec::new();
    }
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    if !text.starts_with("#!") {
        return Vec::new();
    }
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("exec "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(|target| PathBuf::from(target.trim_matches(['"', '\''])))
        .filter(|target| target.is_absolute() && target != path && target.is_file())
        .collect()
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
pub(super) fn run_with_timeout(argv: &[String], timeout: std::time::Duration) -> Option<(i32, Vec<u8>)> {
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

        if let Some((manager, package)) = package_owner(&executable) {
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

