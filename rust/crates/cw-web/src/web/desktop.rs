use std::collections::HashSet;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use cw_core::common::StorePaths;
use cw_core::zcode::{which_on_path, zcode_cli_on_path};

use super::{list_sessions, ICON_SVG, LAUNCH_TOOLS};

const DESKTOP_ENV_VARS: &[&str] = &[
    "PATH",
    "CW_LLM_WIKI",
    "CW_LLM_WIKI_API",
    "LLM_WIKI_API_TOKEN",
    "CW_VAULT",
    "CROSSWEAVE_EXTRA_HOMES",
];

fn app_profile_dir(home: &Path) -> PathBuf {
    home.join(".cache").join("crossweave").join("gui-profile")
}

pub(super) fn gui_env_file(home: &Path) -> PathBuf {
    home.join(".config").join("crossweave").join("gui-env.json")
}

pub(super) fn desktop_file(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join("applications")
        .join("crossweave.desktop")
}

pub(super) fn icon_file(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join("icons")
        .join("hicolor")
        .join("scalable")
        .join("apps")
        .join("crossweave.svg")
}


pub fn available_tools() -> Vec<Value> {
    LAUNCH_TOOLS
        .iter()
        .map(|&tool| {
            let installed = if tool == "zcode" {
                zcode_cli_on_path()
            } else {
                which_on_path(tool).is_some()
            };
            json!({ "tool": tool, "installed": installed })
        })
        .collect()
}

pub fn recent_directories(paths: &StorePaths, limit: usize) -> Vec<String> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    for row in list_sessions(paths) {
        let cwd = row.get("cwd").and_then(Value::as_str).unwrap_or("");
        if cwd.is_empty() || !seen.insert(cwd.to_string()) || !Path::new(cwd).is_dir() {
            continue;
        }
        dirs.push(cwd.to_string());
        if dirs.len() >= limit {
            break;
        }
    }
    dirs
}

fn cw_exec_prefix(home: &Path) -> Vec<String> {
    if let Ok(cur) = env::current_exe() {
        if cur.is_file() {
            return vec![cur.to_string_lossy().into_owned()];
        }
    }
    let local_bin = home.join(".local").join("bin").join("cw");
    if local_bin.is_file() {
        return vec![local_bin.to_string_lossy().into_owned()];
    }
    if let Some(found) = which_on_path("cw") {
        return vec![found.to_string_lossy().into_owned()];
    }
    vec!["cw".to_string()]
}

#[cfg(target_os = "macos")]
fn sh_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%_+=:,./-".contains(&b))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn spawn_terminal_command(target_cwd: &str, cmd: &[String]) -> Result<(), String> {
    #[cfg(windows)]
    {
        if let Some(wt) = which_on_path("wt.exe").or_else(|| which_on_path("wt")) {
            let mut c = Command::new(wt);
            c.arg("-d")
                .arg(target_cwd)
                .args(cmd)
                .current_dir(target_cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            c.spawn().map_err(|e| format!("启动失败: {e}"))?;
            return Ok(());
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let mut c = Command::new("cmd.exe");
        c.arg("/k")
            .args(cmd)
            .current_dir(target_cwd)
            .creation_flags(CREATE_NEW_CONSOLE)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c.spawn().map_err(|e| format!("启动失败: {e}"))?;
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        let joined = cmd
            .iter()
            .map(|a| sh_quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        let shell_cmd = format!("cd {} && {}", sh_quote(target_cwd), joined);
        let escaped = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
        Command::new("osascript")
            .args([
                "-e",
                &format!("tell application \"Terminal\" to do script \"{escaped}\""),
                "-e",
                "tell application \"Terminal\" to activate",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("启动失败: {e}"))?;
        return Ok(());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::os::unix::process::CommandExt;
        let terms = [
            "x-terminal-emulator",
            "gnome-terminal",
            "konsole",
            "xfce4-terminal",
            "alacritty",
            "kitty",
            "wezterm",
            "xterm",
        ];
        for term in terms {
            let Some(found) = which_on_path(term) else {
                continue;
            };
            let mut c = Command::new(&found);
            match term {
                "gnome-terminal" => {
                    c.args(["--working-directory", target_cwd, "--"]).args(cmd);
                }
                "konsole" => {
                    c.args(["--workdir", target_cwd, "-e"]).args(cmd);
                }
                "wezterm" => {
                    c.args(["start", "--cwd", target_cwd, "--"]).args(cmd);
                }
                "alacritty" => {
                    c.args(["--working-directory", target_cwd, "-e"]).args(cmd);
                }
                _ => {
                    c.arg("-e").args(cmd).current_dir(target_cwd);
                }
            }
            c.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0);
            c.spawn().map_err(|e| format!("启动失败: {e}"))?;
            return Ok(());
        }
        Err("未找到可用的终端模拟器".to_string())
    }
}

pub fn launch_agent_terminal(
    paths: &StorePaths,
    tool: &str,
    cwd: Option<&str>,
    yolo: bool,
) -> Result<Value, String> {
    if !LAUNCH_TOOLS.contains(&tool) {
        return Err(format!("不支持的工具: {tool}"));
    }
    let target_cwd = cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| paths.home.to_string_lossy().into_owned());
    if !Path::new(&target_cwd).is_dir() {
        return Err(format!("目录不存在: {target_cwd}"));
    }
    let mut cmd = cw_exec_prefix(&paths.home);
    cmd.push(tool.to_string());
    if yolo && tool != "zcode" {
        cmd.push("-y".to_string());
    }
    if tool == "zcode" {
        let mut c = Command::new(&cmd[0]);
        c.args(&cmd[1..])
            .current_dir(&target_cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            c.process_group(0);
        }
        c.spawn().map_err(|e| format!("启动失败: {e}"))?;
    } else {
        spawn_terminal_command(&target_cwd, &cmd)?;
    }
    Ok(json!({ "ok": true, "tool": tool, "cwd": target_cwd }))
}

fn find_app_browser() -> Option<PathBuf> {
    let names = [
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
        "microsoft-edge",
        "microsoft-edge-stable",
        "brave-browser",
    ];
    for name in names {
        if let Some(found) = which_on_path(name) {
            return Some(found);
        }
    }
    #[cfg(target_os = "macos")]
    {
        for p in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ] {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }
    #[cfg(windows)]
    {
        let roots = [
            env::var("PROGRAMFILES").unwrap_or_default(),
            env::var("PROGRAMFILES(X86)").unwrap_or_default(),
            env::var("LOCALAPPDATA").unwrap_or_default(),
        ];
        let rels = [
            r"Google\Chrome\Application\chrome.exe",
            r"Microsoft\Edge\Application\msedge.exe",
            r"BraveSoftware\Brave-Browser\Application\brave.exe",
        ];
        for r in roots.iter().filter(|s| !s.is_empty()) {
            for rel in rels {
                let pb = Path::new(r).join(rel);
                if pb.is_file() {
                    return Some(pb);
                }
            }
        }
    }
    None
}

pub(super) fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("cmd")
            .args(["/c", "start", "", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(opener) = which_on_path("xdg-open") {
            let _ = Command::new(opener)
                .arg(url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }
}

pub fn open_app_window(home: &Path, url: &str) -> Option<Child> {
    if let Some(browser) = find_app_browser() {
        let profile = app_profile_dir(home);
        let _ = fs::create_dir_all(&profile);
        let mut c = Command::new(browser);
        c.arg(format!("--app={url}"))
            .arg(format!("--user-data-dir={}", profile.to_string_lossy()))
            .args([
                "--window-size=1280,840",
                "--disable-features=Translate",
                "--no-first-run",
                "--no-default-browser-check",
            ]);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            c.arg("--class=crossweave");
            c.process_group(0);
        }
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Ok(child) = c.spawn() {
            return Some(child);
        }
    }
    open_browser(url);
    None
}

#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub(super) fn desktop_quote(arg: &str) -> String {
    if arg.is_empty()
        || arg
            .chars()
            .any(|ch| " \t\n\"'\\><~|&;$*?#()`".contains(ch))
    {
        let escaped = arg
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "\\$")
            .replace('`', "\\`");
        format!("\"{escaped}\"")
    } else {
        arg.to_string()
    }
}

pub fn save_gui_env(env_path: &Path) -> io::Result<()> {
    let mut saved = serde_json::Map::new();
    for &k in DESKTOP_ENV_VARS {
        if let Ok(v) = env::var(k) {
            if !v.is_empty() {
                saved.insert(k.to_string(), Value::String(v));
            }
        }
    }
    if saved.is_empty() {
        return Ok(());
    }
    if let Some(parent) = env_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = env_path.with_extension(format!("{}.tmp", std::process::id()));
    let data = serde_json::to_string_pretty(&Value::Object(saved)).unwrap_or_default();
    fs::write(&tmp, data)?;
    fs::rename(&tmp, env_path)?;
    Ok(())
}

fn ensure_default_judge_on_path(home: &Path) {
    let step_bin = home.join(".stepcode").join("bin");
    if !step_bin.is_dir() {
        return;
    }
    let cur = env::var_os("PATH").unwrap_or_default();
    let mut parts: Vec<PathBuf> = env::split_paths(&cur).collect();
    if !parts.iter().any(|p| p == &step_bin) {
        parts.push(step_bin);
        if let Ok(joined) = env::join_paths(parts) {
            env::set_var("PATH", joined);
        }
    }
}

pub fn load_gui_env(home: &Path, env_path: &Path) {
    ensure_default_judge_on_path(home);
    let Ok(raw) = fs::read_to_string(env_path) else {
        return;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    for &k in DESKTOP_ENV_VARS {
        let Some(val) = map.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        if k == "PATH" {
            let cur = env::var_os("PATH").unwrap_or_default();
            let mut cur_parts: Vec<PathBuf> = env::split_paths(&cur).collect();
            let mut changed = false;
            for p in env::split_paths(val) {
                if !p.as_os_str().is_empty() && !cur_parts.iter().any(|x| x == &p) {
                    cur_parts.push(p);
                    changed = true;
                }
            }
            if changed {
                if let Ok(joined) = env::join_paths(cur_parts) {
                    env::set_var("PATH", joined);
                }
            }
        } else if env::var(k).ok().filter(|s| !s.is_empty()).is_none() {
            env::set_var(k, val);
        }
    }
}

pub fn install_desktop(home: &Path, extra_home: Option<&str>) -> Result<(PathBuf, PathBuf), String> {
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    {
        let _ = (home, extra_home);
        return Err(".desktop 仅适用于 Linux 桌面环境".to_string());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let d_file = desktop_file(home);
        let i_file = icon_file(home);
        let e_file = gui_env_file(home);
        if let Some(parent) = i_file.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&i_file, ICON_SVG).map_err(|e| e.to_string())?;
        save_gui_env(&e_file).map_err(|e| e.to_string())?;

        let mut cmd = cw_exec_prefix(home);
        cmd.push("gui".to_string());
        if let Some(h) = extra_home.filter(|s| !s.is_empty()) {
            cmd.push("--home".to_string());
            cmd.push(h.to_string());
        }
        let exec_line = cmd
            .iter()
            .map(|p| desktop_quote(p))
            .collect::<Vec<_>>()
            .join(" ");
        let desktop = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=CrossWeave\n\
             Comment=Local AI coding-agent session workspace\n\
             Exec={exec_line}\n\
             Icon={}\n\
             Terminal=false\n\
             Categories=Development;Utility;\n\
             StartupWMClass=crossweave\n",
            i_file.to_string_lossy()
        );
        if let Some(parent) = d_file.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&d_file, desktop).map_err(|e| e.to_string())?;
        if let Some(updater) = which_on_path("update-desktop-database") {
            if let Some(parent) = d_file.parent() {
                let _ = Command::new(updater)
                    .arg(parent)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        Ok((d_file, i_file))
    }
}

pub fn uninstall_desktop(home: &Path) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for path in [desktop_file(home), icon_file(home)] {
        if path.exists() && fs::remove_file(&path).is_ok() {
            removed.push(path);
        }
    }
    removed
}

pub fn stop_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        unsafe {
            libc::killpg(pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
        let _ = child.wait();
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

