//! `cw tray` — background workspace daemon, single-instance tracker, daily
//! `cw update all` scheduler, and optional system tray / shortcut helpers.
//!
//! Native Rust port of `src/crossweave/tray.py` without requiring Python or
//! `pystray`/`Pillow` for headless / daemon operation.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use cw_core::common::StorePaths;
use crate::web::{
    self, available_tools, load_gui_env, open_app_window, recent_directories, start_web_server,
    WebServerHandle, LAUNCH_TOOLS,
};
use cw_core::zcode::which_on_path;

pub const UPDATE_INTERVAL_SECS: u64 = 86_400;
pub const UPDATE_LOG_MAX_BYTES: u64 = 1_000_000;

fn tray_state_file(home: &Path) -> PathBuf {
    home.join(".cache")
        .join("crossweave")
        .join("tray.json")
}

fn update_state_file(home: &Path) -> PathBuf {
    home.join(".cache")
        .join("crossweave")
        .join("daily-update.json")
}

fn update_log_file(home: &Path) -> PathBuf {
    home.join(".cache")
        .join("crossweave")
        .join("daily-update.log")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrayStateRecord {
    pub pid: u32,
    pub url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UpdateStateRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
}

pub fn now_unix_secs_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        // On Windows, fall back to conservative false when not running via Win32 FFI.
        let _ = pid;
        false
    }
}

pub fn read_running_instance(home: &Path) -> Option<String> {
    let path = tray_state_file(home);
    let raw = fs::read_to_string(&path).ok()?;
    let rec: TrayStateRecord = serde_json::from_str(&raw).ok()?;
    if pid_alive(rec.pid) && rec.url.starts_with("http://") {
        Some(rec.url)
    } else {
        None
    }
}

pub fn write_running_instance(home: &Path, url: &str) {
    let path = tray_state_file(home);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let rec = TrayStateRecord {
        pid: std::process::id(),
        url: url.to_string(),
    };
    if let Ok(encoded) = serde_json::to_string(&rec) {
        if fs::write(&tmp, encoded).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn clear_running_instance(home: &Path) {
    let path = tray_state_file(home);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(rec) = serde_json::from_str::<TrayStateRecord>(&raw) {
            if rec.pid != 0 && rec.pid != std::process::id() {
                return;
            }
        }
    }
    let _ = fs::remove_file(&path);
}

pub fn dir_label(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name = Path::new(trimmed)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.is_empty() && name != trimmed {
        format!("{name} ({path})")
    } else {
        path.to_string()
    }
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

fn open_url_in_browser(url: &str) {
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

pub fn read_update_state(home: &Path) -> UpdateStateRecord {
    let path = update_state_file(home);
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<UpdateStateRecord>(&raw).ok())
        .unwrap_or_default()
}

pub fn write_update_state(home: &Path, rec: &UpdateStateRecord) {
    let path = update_state_file(home);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    if let Ok(encoded) = serde_json::to_string_pretty(rec) {
        if fs::write(&tmp, encoded).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

pub fn update_due(home: &Path, now_secs: f64) -> bool {
    let last_run = read_update_state(home).last_run.unwrap_or(0.0);
    (now_secs - last_run) >= UPDATE_INTERVAL_SECS as f64
}

fn format_mmdd_hhmm(unix_secs: f64) -> String {
    let secs = unix_secs.max(0.0) as i64;
    let day_secs = secs.rem_euclid(86_400);
    let hour = day_secs / 3600;
    let min = (day_secs % 3600) / 60;
    // Civil date from epoch days (Howard Hinnant algorithm)
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let day = doy - (153 * mp + 2) / 5 + 1;
    format!("{month:02}-{day:02} {hour:02}:{min:02}")
}

#[derive(Debug, Clone, Serialize)]
pub struct MenuDescriptor {
    pub workspace_url: String,
    pub update_status: String,
    pub is_updating: bool,
    pub tools: Vec<Value>,
    pub recent_dirs: Vec<String>,
}

pub struct TrayController {
    pub paths: StorePaths,
    pub requested_port: Option<u16>,
    pub home: String,
    pub app_mode: bool,
    inner: Mutex<TrayInner>,
    updating: AtomicBool,
    stop_flag: Arc<AtomicBool>,
    scheduler_join: Mutex<Option<JoinHandle<()>>>,
}

struct TrayInner {
    server: Option<WebServerHandle>,
    dirs_cache: Vec<String>,
    dirs_cache_at: Option<Instant>,
}

impl TrayController {
    pub fn new(paths: StorePaths, port: Option<u16>, home: Option<String>, app_mode: bool) -> Self {
        Self {
            paths,
            requested_port: port,
            home: home.unwrap_or_default(),
            app_mode,
            inner: Mutex::new(TrayInner {
                server: None,
                dirs_cache: Vec::new(),
                dirs_cache_at: None,
            }),
            updating: AtomicBool::new(false),
            stop_flag: Arc::new(AtomicBool::new(false)),
            scheduler_join: Mutex::new(None),
        }
    }

    pub fn url(&self) -> String {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .server
            .as_ref()
            .map(|h| format!("http://127.0.0.1:{}", h.port))
            .unwrap_or_default()
    }

    pub fn is_updating(&self) -> bool {
        self.updating.load(Ordering::SeqCst)
    }

    pub fn start_server(&self) -> Result<String, String> {
        let env_file = self.paths.home.join(".config").join("crossweave").join("gui-env.json");
        load_gui_env(&self.paths.home, &env_file);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref h) = guard.server {
            return Ok(format!("http://127.0.0.1:{}", h.port));
        }
        let eff = StorePaths::from_env().with_extra_home((!self.home.is_empty()).then_some(self.home.as_str()));
        let handle = match self.requested_port {
            Some(p) => start_web_server(eff, p, self.home.clone())?,
            None => match start_web_server(eff.clone(), 8765, self.home.clone()) {
                Ok(h) => h,
                Err(_) => start_web_server(eff, 0, self.home.clone())?,
            },
        };
        let url = format!("http://127.0.0.1:{}", handle.port);
        guard.server = Some(handle);
        Ok(url)
    }

    pub fn stop_server(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let handle = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.server.take()
        };
        if let Some(mut h) = handle {
            h.shutdown();
        }
    }

    pub fn restart_server(&self) -> Result<String, String> {
        self.stop_server();
        self.stop_flag.store(false, Ordering::SeqCst);
        self.start_server()
    }

    pub fn open_workspace(&self, app_mode: Option<bool>) -> Result<String, String> {
        let current = self.url();
        let url = if current.is_empty() {
            self.start_server()?
        } else {
            current
        };
        let use_app = app_mode.unwrap_or(self.app_mode);
        if use_app {
            let _ = open_app_window(&self.paths.home, &url);
        } else {
            open_url_in_browser(&url);
        }
        Ok(url)
    }

    pub fn recent_dirs(&self, limit: usize, ttl: Duration) -> Vec<String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = guard.dirs_cache_at {
            if !guard.dirs_cache.is_empty() && at.elapsed() < ttl {
                return guard.dirs_cache.iter().take(limit).cloned().collect();
            }
        }
        let dirs = recent_directories(&self.paths, limit);
        guard.dirs_cache = dirs.clone();
        guard.dirs_cache_at = Some(Instant::now());
        dirs
    }

    pub fn launch_agent(&self, tool: &str, cwd: Option<&str>) -> Result<Value, String> {
        web::launch_agent_terminal(&self.paths, tool, cwd, false)
    }

    pub fn update_status_label(&self) -> String {
        if self.is_updating() {
            return "每日更新: 正在运行…".to_string();
        }
        match read_update_state(&self.paths.home).last_summary {
            Some(summary) if !summary.is_empty() => format!("每日更新: {summary}"),
            _ => "每日更新: 尚未运行".to_string(),
        }
    }

    pub fn run_update_now(&self) -> Option<i32> {
        if self
            .updating
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }

        let log_path = update_log_file(&self.paths.home);
        if let Some(parent) = log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(meta) = fs::metadata(&log_path) {
            if meta.len() > UPDATE_LOG_MAX_BYTES {
                let _ = fs::write(&log_path, "");
            }
        }

        let mut cmd = cw_exec_prefix(&self.paths.home);
        cmd.push("update".to_string());
        cmd.push("all".to_string());

        let code = match OpenOptions::new().create(true).append(true).open(&log_path) {
            Ok(mut log_fh) => {
                let now = now_unix_secs_f64();
                let _ = writeln!(log_fh, "\n=== [{:.0}] cw update all ===", now);
                let _ = log_fh.flush();
                let out_fh = log_fh.try_clone().ok();
                let mut child_cmd = Command::new(&cmd[0]);
                child_cmd
                    .args(&cmd[1..])
                    .stdin(Stdio::null())
                    .stderr(Stdio::piped());
                if let Some(fh) = out_fh {
                    child_cmd.stdout(Stdio::from(fh));
                } else {
                    child_cmd.stdout(Stdio::null());
                }
                match child_cmd.output() {
                    Ok(output) => {
                        let _ = log_fh.write_all(&output.stderr);
                        output.status.code().unwrap_or(1)
                    }
                    Err(err) => {
                        let _ = writeln!(log_fh, "cw tray: failed to run update: {err}");
                        1
                    }
                }
            }
            Err(_) => 1,
        };

        let finished = now_unix_secs_f64();
        let label = format_mmdd_hhmm(finished);
        let status_text = if code == 0 {
            "成功".to_string()
        } else {
            format!("失败 (退出码 {code})")
        };
        write_update_state(
            &self.paths.home,
            &UpdateStateRecord {
                last_run: Some(finished),
                last_status: Some(if code == 0 {
                    "ok".to_string()
                } else {
                    "failed".to_string()
                }),
                last_code: Some(code),
                last_summary: Some(format!("{label} {status_text}")),
            },
        );
        self.updating.store(false, Ordering::SeqCst);
        Some(code)
    }

    pub fn trigger_update_async(&self) {
        if self.is_updating() {
            return;
        }
        let home = self.paths.home.clone();
        let port = self.requested_port;
        let extra = (!self.home.is_empty()).then_some(self.home.clone());
        let app_mode = self.app_mode;
        thread::spawn(move || {
            let paths = StorePaths::for_home(&home);
            let ctrl = TrayController::new(paths, port, extra, app_mode);
            let _ = ctrl.run_update_now();
        });
    }

    pub fn start_update_scheduler(&self, initial_delay: Duration, check_interval: Duration) {
        let mut join_guard = self.scheduler_join.lock().unwrap_or_else(|e| e.into_inner());
        if join_guard.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        self.stop_flag.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop_flag);
        let home = self.paths.home.clone();
        let port = self.requested_port;
        let home_opt = (!self.home.is_empty()).then_some(self.home.clone());
        let app_mode = self.app_mode;

        let handle = thread::spawn(move || {
            let deadline = Instant::now() + initial_delay;
            while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())));
            }
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let ctrl = TrayController::new(StorePaths::for_home(&home), port, home_opt.clone(), app_mode);
            while !stop.load(Ordering::SeqCst) {
                if update_due(&home, now_unix_secs_f64()) {
                    let _ = ctrl.run_update_now();
                }
                let next_tick = Instant::now() + check_interval;
                while !stop.load(Ordering::SeqCst) && Instant::now() < next_tick {
                    thread::sleep(Duration::from_millis(200).min(next_tick.saturating_duration_since(Instant::now())));
                }
            }
        });
        *join_guard = Some(handle);
    }

    pub fn open_update_log(&self) -> Result<PathBuf, String> {
        let log_path = update_log_file(&self.paths.home);
        if let Some(parent) = log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if !log_path.is_file() {
            fs::write(&log_path, "CrossWeave 每日自动更新日志（尚未运行）\n")
                .map_err(|e| format!("无法创建更新日志: {e}"))?;
        }
        open_url_in_browser(&log_path.to_string_lossy());
        Ok(log_path)
    }

    pub fn menu_descriptor(&self) -> MenuDescriptor {
        let url = self.url();
        let installed: Vec<Value> = available_tools()
            .into_iter()
            .filter(|v| v.get("installed").and_then(Value::as_bool) == Some(true))
            .collect();
        let tools = if installed.is_empty() {
            LAUNCH_TOOLS
                .iter()
                .map(|&t| json!({ "tool": t, "installed": false }))
                .collect()
        } else {
            installed
        };
        MenuDescriptor {
            workspace_url: if url.is_empty() {
                "已停止".to_string()
            } else {
                url
            },
            update_status: self.update_status_label(),
            is_updating: self.is_updating(),
            tools,
            recent_dirs: self.recent_dirs(6, Duration::from_secs(30)),
        }
    }
}

pub fn install_shortcut(home: &Path, autostart: bool, extra_home: Option<&str>) -> Result<(Vec<PathBuf>, PathBuf), String> {
    #[cfg(not(windows))]
    {
        let _ = (home, autostart, extra_home);
        Err("Windows Start Menu shortcuts are only supported on Windows (on Linux use `cw web --install-desktop`)".to_string())
    }

    #[cfg(windows)]
    {
        let appdata = env::var("APPDATA").unwrap_or_default();
        if appdata.trim().is_empty() {
            return Err("APPDATA environment variable is not set".to_string());
        }
        let programs = Path::new(appdata.trim())
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        let start_menu = programs.join("CrossWeave.lnk");
        let startup = programs.join("Startup").join("CrossWeave.lnk");
        let icon_path = home
            .join(".local")
            .join("share")
            .join("crossweave")
            .join("crossweave.svg");
        if let Some(parent) = icon_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&icon_path, web::ICON_SVG).map_err(|e| e.to_string())?;
        let _ = extra_home;

        // Every link that is created is reported, so --autostart lists the Startup link too.
        let installed = if autostart { vec![start_menu, startup] } else { vec![start_menu] };
        let target = cw_exec_prefix(home).into_iter().next().unwrap_or_else(|| "cw.exe".to_string());
        for link in &installed {
            if let Some(parent) = link.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let ps = "$ws = New-Object -ComObject WScript.Shell; \
                      $sc = $ws.CreateShortcut($env:CW_LNK_PATH); \
                      $sc.TargetPath = $env:CW_LNK_TARGET; \
                      $sc.Arguments = 'tray'; \
                      $sc.IconLocation = $env:CW_LNK_ICON; \
                      $sc.Description = 'CrossWeave'; \
                      $sc.Save()";
            let status = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", ps])
                .env("CW_LNK_PATH", link)
                .env("CW_LNK_TARGET", &target)
                .env("CW_LNK_ICON", &icon_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("failed creating Windows shortcut".to_string());
            }
        }
        Ok((installed, icon_path))
    }
}

pub fn uninstall_shortcut(home: &Path) -> Result<Vec<PathBuf>, String> {
    #[cfg(not(windows))]
    {
        let _ = home;
        Ok(Vec::new())
    }

    #[cfg(windows)]
    {
        let appdata = env::var("APPDATA").unwrap_or_default();
        if appdata.trim().is_empty() {
            return Err("APPDATA environment variable is not set".to_string());
        }
        let programs = Path::new(appdata.trim())
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs");
        let mut removed = Vec::new();
        for p in [
            programs.join("CrossWeave.lnk"),
            programs.join("Startup").join("CrossWeave.lnk"),
            home.join(".local")
                .join("share")
                .join("crossweave")
                .join("crossweave.svg"),
        ] {
            if p.is_file() && fs::remove_file(&p).is_ok() {
                removed.push(p);
            }
        }
        Ok(removed)
    }
}

struct TrayCliOpts {
    port: Option<u16>,
    home: Option<String>,
    open: bool,
    browser: bool,
    install_shortcut: bool,
    uninstall_shortcut: bool,
    autostart: bool,
    no_icon: bool,
}

fn parse_tray_args(args: &[String]) -> Result<Option<TrayCliOpts>, String> {
    let mut opts = TrayCliOpts {
        port: None,
        home: None,
        open: false,
        browser: false,
        install_shortcut: false,
        uninstall_shortcut: false,
        autostart: false,
        no_icon: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: cw tray [--port N] [--home DIR] [--open] [--browser] [--no-icon] [--install-shortcut] [--uninstall-shortcut] [--autostart]\n\n\
                     CrossWeave 系统托盘常驻工作台 (native Rust background daemon).\n\
                     --no-icon  run in the background without a tray icon"
                );
                return Ok(None);
            }
            "--open" => opts.open = true,
            "--browser" => opts.browser = true,
            "--install-shortcut" => opts.install_shortcut = true,
            "--uninstall-shortcut" => opts.uninstall_shortcut = true,
            "--autostart" => opts.autostart = true,
            "--no-icon" => opts.no_icon = true,
            "--port" => {
                i += 1;
                let raw = args.get(i).ok_or("--port requires a value")?;
                let p: i32 = raw
                    .parse()
                    .map_err(|_| "--port must be between 0 and 65535".to_string())?;
                if !(0..=65535).contains(&p) {
                    return Err("--port must be between 0 and 65535".to_string());
                }
                opts.port = Some(p as u16);
            }
            "--home" => {
                i += 1;
                let raw = args.get(i).ok_or("--home requires a value")?;
                opts.home = Some(raw.clone());
            }
            other => {
                if let Some(val) = other.strip_prefix("--port=") {
                    let p: i32 = val
                        .parse()
                        .map_err(|_| "--port must be between 0 and 65535".to_string())?;
                    if !(0..=65535).contains(&p) {
                        return Err("--port must be between 0 and 65535".to_string());
                    }
                    opts.port = Some(p as u16);
                } else if let Some(val) = other.strip_prefix("--home=") {
                    opts.home = Some(val.to_string());
                } else {
                    return Err(format!("unrecognized argument: {other}"));
                }
            }
        }
        i += 1;
    }
    Ok(Some(opts))
}

pub fn cmd_tray(paths: &StorePaths, args: &[String]) -> i32 {
    let opts = match parse_tray_args(args) {
        Ok(Some(o)) => o,
        Ok(None) => return 0,
        Err(msg) => {
            eprintln!("cw tray: {msg}");
            return 2;
        }
    };

    if opts.install_shortcut {
        return match install_shortcut(&paths.home, opts.autostart, opts.home.as_deref()) {
            Ok((installed, icon_path)) => {
                for p in installed {
                    println!("Installed shortcut: {}", p.to_string_lossy());
                }
                println!("Icon: {}", icon_path.to_string_lossy());
                0
            }
            Err(e) => {
                eprintln!("cw tray: {e}");
                1
            }
        };
    }

    if opts.uninstall_shortcut {
        return match uninstall_shortcut(&paths.home) {
            Ok(removed) => {
                if removed.is_empty() {
                    println!("No shortcut installed.");
                } else {
                    for p in removed {
                        println!("Removed: {}", p.to_string_lossy());
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("cw tray: {e}");
                1
            }
        };
    }

    if opts.port.is_none() {
        if let Some(existing_url) = read_running_instance(&paths.home) {
            if opts.browser {
                open_url_in_browser(&existing_url);
            } else {
                let _ = open_app_window(&paths.home, &existing_url);
            }
            return 0;
        }
    }

    let eff = paths.with_extra_home(opts.home.as_deref());
    let controller = Arc::new(TrayController::new(eff, opts.port, opts.home, !opts.browser));
    let url = match controller.start_server() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("cw tray: {e}");
            return 1;
        }
    };

    write_running_instance(&paths.home, &url);
    controller.start_update_scheduler(Duration::from_secs(15), Duration::from_secs(3600));
    if opts.open {
        let _ = controller.open_workspace(None);
    }

    println!("CrossWeave tray daemon running at {url}");
    let _ = io::stdout().flush();

    let shown = !opts.no_icon
        && match crate::tray_icon::run(Arc::clone(&controller)) {
            Ok(()) => true, // 退出 was chosen
            Err(e) => {
                eprintln!("cw tray: no tray icon ({e}); running without one");
                false
            }
        };
    if !shown {
        // Keep the background workspace and daily scheduler alive until stdin EOF or a signal.
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
    }

    controller.stop_server();
    clear_running_instance(&paths.home);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_instance_lifecycle_and_stale_pid_cleanup() {
        let tmp = env::temp_dir().join(format!("cw_tray_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        assert_eq!(read_running_instance(&tmp), None);
        write_running_instance(&tmp, "http://127.0.0.1:8765");
        // Current pid is excluded so an orphaned state file for our own PID isn't treated as another daemon.
        assert_eq!(read_running_instance(&tmp), None);

        // PID 999_999_999 is virtually guaranteed not to exist.
        let rec = TrayStateRecord {
            pid: 999_999_999,
            url: "http://127.0.0.1:8765".to_string(),
        };
        let path = tray_state_file(&tmp);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_string(&rec).unwrap()).unwrap();
        assert_eq!(read_running_instance(&tmp), None);

        // When state records a foreign PID, clear_running_instance leaves it intact.
        clear_running_instance(&tmp);
        assert!(path.exists());

        // When state records our own PID, clear_running_instance removes it.
        write_running_instance(&tmp, "http://127.0.0.1:8765");
        clear_running_instance(&tmp);
        assert!(!path.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn update_due_and_label_reflect_state() {
        let tmp = env::temp_dir().join(format!("cw_tray_upd_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let paths = StorePaths::for_home(&tmp);
        let ctrl = TrayController::new(paths, None, None, true);
        assert_eq!(ctrl.update_status_label(), "每日更新: 尚未运行");
        assert!(update_due(&tmp, 1_700_000_000.0));

        write_update_state(
            &tmp,
            &UpdateStateRecord {
                last_run: Some(1_700_000_000.0),
                last_status: Some("ok".to_string()),
                last_code: Some(0),
                last_summary: Some("11-14 22:13 成功".to_string()),
            },
        );
        assert!(!update_due(&tmp, 1_700_000_000.0 + 3600.0));
        assert!(update_due(&tmp, 1_700_000_000.0 + 86_400.0));
        assert_eq!(ctrl.update_status_label(), "每日更新: 11-14 22:13 成功");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn controller_manages_workspace_and_dir_label() {
        let tmp = env::temp_dir().join(format!("cw_tray_srv_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let paths = StorePaths::for_home(&tmp);
        let ctrl = TrayController::new(paths, Some(0), None, true);

        let url = ctrl.start_server().unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert_eq!(ctrl.url(), url);

        let desc = ctrl.menu_descriptor();
        assert_eq!(desc.workspace_url, url);
        assert!(!desc.is_updating);

        ctrl.stop_server();
        assert!(ctrl.url().is_empty());
        assert_eq!(dir_label("/home/hunt/work/crossweave"), "crossweave (/home/hunt/work/crossweave)");

        let _ = fs::remove_dir_all(&tmp);
    }
}
