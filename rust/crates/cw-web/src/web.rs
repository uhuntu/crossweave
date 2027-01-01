//! `cw web` / `cw gui` — loopback-only local browser workspace over the native
//! Rust session readers.
//!
//! Served with `tiny_http`; the page, script and styles in `cw-core/web_assets/` are
//! embedded in the binary.

mod desktop;
mod server;
#[cfg(feature = "vault")]
mod wiki_api;
#[cfg(not(feature = "vault"))]
mod wiki_api {
    use serde_json::{json, Value};

    use cw_core::common::StorePaths;

    const NO_VAULT: &str = "This build of cw does not include the vault feature.";

    pub fn wiki_status(_paths: &StorePaths) -> Value {
        json!({ "configured": false, "available": false, "error": NO_VAULT })
    }

    pub fn list_wiki_pages(_paths: &StorePaths) -> Vec<Value> {
        Vec::new()
    }

    pub fn read_wiki_page(_paths: &StorePaths, _rel: &str) -> Result<Value, String> {
        Err(NO_VAULT.to_string())
    }

    pub fn export_to_wiki(_paths: &StorePaths, _tool: &str, _sid: &str) -> Result<Value, String> {
        Err(NO_VAULT.to_string())
    }

    pub fn rescan_wiki(_paths: &StorePaths) -> Result<Value, String> {
        Err(NO_VAULT.to_string())
    }

    pub fn wiki_graph(_paths: &StorePaths) -> Value {
        json!({ "nodes": [], "edges": [] })
    }
}

pub use desktop::{
    available_tools, install_desktop, launch_agent_terminal, load_gui_env, open_app_window,
    recent_directories, save_gui_env, stop_child, uninstall_desktop,
};
#[cfg(test)]
use desktop::desktop_quote;
use desktop::{gui_env_file, open_browser};
pub use server::{start_web_server, WebServerHandle, WebState};
pub use wiki_api::{
    export_to_wiki, list_wiki_pages, read_wiki_page, rescan_wiki, wiki_graph, wiki_status,
};

use std::collections::HashMap;
#[cfg(test)]
use std::{env, fs};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};

use crate::chat;
use cw_core::common::{StorePaths, INJECTED_PREFIXES, TOOLS};
use cw_core::delete;
use cw_core::model::LightRecord;
use cw_core::rename;
use cw_core::search::DEFAULT_JUDGE;
use cw_core::stores;
use cw_core::ui;

const INDEX_HTML: &str = include_str!("../web_assets/index.html");
const APP_JS: &str = concat!(
    include_str!("../web_assets/memory.js"),
    "\n",
    include_str!("../web_assets/app.js")
);
const STYLE_CSS: &str = concat!(
    include_str!("../web_assets/style.css"),
    "\n",
    include_str!("../web_assets/memory.css")
);

pub const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
  <rect width="128" height="128" rx="28" fill="#1f6956"/>
  <g stroke="#f8faf8" stroke-width="10" stroke-linecap="round">
    <line x1="64" y1="26" x2="64" y2="102"/>
    <line x1="26" y1="64" x2="102" y2="64"/>
    <line x1="37" y1="37" x2="91" y2="91"/>
    <line x1="91" y1="37" x2="37" y2="91"/>
  </g>
</svg>
"##;

const CSP_HEADER: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";

pub const LAUNCH_TOOLS: &[&str] = &[
    "claude", "codex", "kimi", "step", "pi", "opencode", "agy", "zcode", "mcode",
];

const SYSTEM_CONTEXT_PREFIXES: &[&str] = &[
    "Environment\n",
    "# Environment\n",
    "ZCode Desktop Context\n",
    "You are powered by the model named ",
    "Available agent types for the Agent tool:",
    "The following skills are available for use with the Skill tool:",
    "<total_tokens>",
    "Today's date is ",
    "<environment_context>",
    "<INSTRUCTIONS>",
    "# AGENTS.md instructions",
];


pub fn is_system_context(role: &str, text: &str) -> bool {
    if role != "user" {
        return false;
    }
    let stripped = text.trim_start();
    INJECTED_PREFIXES.iter().any(|p| stripped.starts_with(p))
        || SYSTEM_CONTEXT_PREFIXES
            .iter()
            .any(|p| stripped.starts_with(p))
}

pub fn strip_cli_diagnostics(text: &str) -> String {
    let re = Regex::new(r"(?m)^\[claude-code:[^\]]+\]\{[^\n]*\}\r?\n?").expect("valid regex");
    re.replace_all(text, "").into_owned()
}

pub fn list_sessions(paths: &StorePaths) -> Vec<Value> {
    let items = ui::gather(paths);
    let recs: Vec<&LightRecord> = items.iter().map(|(_, rec)| rec).collect();
    let group = stores::link_groups(paths, &recs);
    let mut oldest: HashMap<usize, String> = HashMap::new();
    for (row, _) in &items {
        if let Some(&gid) = group.get(&(row.tool.clone(), row.full_id.clone())) {
            oldest.insert(gid, row.full_id.clone());
        }
    }
    items
        .into_iter()
        .map(|(row, rec)| {
            let topic = group
                .get(&(row.tool.clone(), row.full_id.clone()))
                .and_then(|gid| oldest.get(gid))
                .cloned()
                .unwrap_or_else(|| row.full_id.clone());
            json!({
                "tool": row.tool,
                "id": row.full_id,
                "age": row.when,
                "cwd": row.cwd,
                "title": row.title,
                "extra_home": rec.extra_home.unwrap_or_default(),
                "topic": topic,
            })
        })
        .collect()
}

pub fn conversation(paths: &StorePaths, tool: &str, sid: &str) -> Result<Value, String> {
    if !TOOLS.contains(&tool) || !stores::resolve_tool(paths, tool, sid).iter().any(|x| x == sid) {
        return Err("会话不存在".to_string());
    }
    let record = stores::find_record(paths, tool, sid);
    let Some((cwd, raw_md)) = stores::session_handoff_details(paths, tool, sid) else {
        return Err("无法读取会话原文".to_string());
    };
    let needle = format!("# Crossweave handoff from {tool}");
    let replacement = format!("# {tool} conversation");
    let markdown = raw_md.replacen(&needle, &replacement, 1);

    let msgs = record
        .as_ref()
        .map(|r| stores::session_messages(paths, r))
        .unwrap_or_default();
    let messages: Vec<Value> = msgs
        .into_iter()
        .map(|(role, text)| {
            let mut obj = serde_json::Map::new();
            let sys = is_system_context(&role, &text);
            obj.insert("role".to_string(), Value::String(role));
            obj.insert("text".to_string(), Value::String(text));
            if sys {
                obj.insert("system".to_string(), Value::Bool(true));
            }
            Value::Object(obj)
        })
        .collect();

    let extra_home = record
        .as_ref()
        .and_then(|r| r.extra_home.clone())
        .unwrap_or_default();
    let can_chat = extra_home.is_empty() && chat::available(tool);
    let can_rename = extra_home.is_empty() && rename::RENAMABLE.contains(&tool);
    let can_delete = TOOLS.contains(&tool);

    Ok(json!({
        "tool": tool,
        "id": sid,
        "cwd": cwd,
        "markdown": markdown,
        "messages": messages,
        "extra_home": extra_home,
        "can_chat": can_chat,
        "can_rename": can_rename,
        "can_delete": can_delete,
    }))
}

pub fn rename_session(
    paths: &StorePaths,
    tool: &str,
    sid: &str,
    title: &str,
) -> Result<Value, String> {
    if !TOOLS.contains(&tool) {
        return Err("不支持的工具".to_string());
    }
    let cleaned = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return Err("请输入新标题".to_string());
    }
    let Some(record) = stores::find_record(paths, tool, sid) else {
        return Err("会话不存在".to_string());
    };
    if record.extra_home.as_deref().is_some_and(|s| !s.is_empty()) {
        return Err("外部目录会话为只读，暂不支持重命名".to_string());
    }
    if !rename::RENAMABLE.contains(&tool) {
        return Err(format!("{tool} 暂不支持重命名"));
    }
    if !rename::apply_rename(paths, &record, &cleaned) {
        return Err("重命名失败".to_string());
    }
    Ok(json!({ "ok": true, "title": cleaned }))
}

pub fn propose_session_title(
    paths: &StorePaths,
    tool: &str,
    sid: &str,
) -> Result<Value, String> {
    if !TOOLS.contains(&tool) {
        return Err("不支持的工具".to_string());
    }
    let Some(record) = stores::find_record(paths, tool, sid) else {
        return Err("会话不存在".to_string());
    };
    if record.extra_home.as_deref().is_some_and(|s| !s.is_empty()) {
        return Err("外部目录会话为只读，暂不支持重命名".to_string());
    }
    if !rename::RENAMABLE.contains(&tool) {
        return Err(format!("{tool} 暂不支持重命名"));
    }
    let snippet = rename::digest_for(paths, &record, 0);
    if snippet.is_empty() {
        return Err("该会话暂无足够内容供 AI 拟定标题".to_string());
    }
    let rows = [&record];
    let snippets = [snippet];
    let (titles, _) = rename::propose_titles(paths, &rows, &snippets, DEFAULT_JUDGE, false)
        .map_err(|code| format!("AI 拟定失败 (exit {code})"))?;
    let Some(proposed) = titles.get(&1).cloned() else {
        return Err("AI 未返回有效标题，请重试或手动输入".to_string());
    };
    Ok(json!({ "ok": true, "title": proposed }))
}

pub fn delete_session(paths: &StorePaths, tool: &str, sid: &str) -> Result<Value, String> {
    if !TOOLS.contains(&tool) {
        return Err("不支持的工具".to_string());
    }
    let Some(record) = stores::find_record(paths, tool, sid) else {
        return Err("会话不存在".to_string());
    };
    let backup = delete::delete_record(paths, &record)?;
    Ok(json!({ "ok": true, "backup": backup.to_string_lossy() }))
}


struct WebCliOpts {
    port: Option<u16>,
    no_open: bool,
    app: bool,
    home: Option<String>,
    install_desktop: bool,
    uninstall_desktop: bool,
}

fn parse_web_args(args: &[String]) -> Result<Option<WebCliOpts>, String> {
    let mut opts = WebCliOpts {
        port: None,
        no_open: false,
        app: false,
        home: None,
        install_desktop: false,
        uninstall_desktop: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: cw web [--port N] [--no-open] [--app] [--home DIR] [--install-desktop] [--uninstall-desktop]\n\n\
                     本地会话工作台 (local browser workspace)."
                );
                return Ok(None);
            }
            "--no-open" => opts.no_open = true,
            "--app" => opts.app = true,
            "--install-desktop" => opts.install_desktop = true,
            "--uninstall-desktop" => opts.uninstall_desktop = true,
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

pub fn cmd_web(paths: &StorePaths, args: &[String]) -> i32 {
    let opts = match parse_web_args(args) {
        Ok(Some(o)) => o,
        Ok(None) => return 0,
        Err(msg) => {
            eprintln!("cw web: {msg}");
            return 2;
        }
    };

    if opts.install_desktop {
        return match install_desktop(&paths.home, opts.home.as_deref()) {
            Ok((d, i)) => {
                println!(
                    "Installed desktop entry: {}\nIcon: {}",
                    d.to_string_lossy(),
                    i.to_string_lossy()
                );
                0
            }
            Err(e) => {
                eprintln!("cw gui: {e}");
                1
            }
        };
    }

    if opts.uninstall_desktop {
        let removed = uninstall_desktop(&paths.home);
        if removed.is_empty() {
            println!("No desktop entry installed.");
        } else {
            for p in removed {
                println!("Removed: {}", p.to_string_lossy());
            }
        }
        return 0;
    }

    let env_file = gui_env_file(&paths.home);
    load_gui_env(&paths.home, &env_file);
    let effective_paths = StorePaths::from_env().with_extra_home(opts.home.as_deref());
    let initial_home = opts.home.unwrap_or_default();

    let mut handle = match opts.port {
        Some(p) => match start_web_server(effective_paths, p, initial_home) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("cw web: {e}");
                return 1;
            }
        },
        None => match start_web_server(effective_paths.clone(), 8765, initial_home.clone()) {
            Ok(h) => h,
            Err(_) => match start_web_server(effective_paths, 0, initial_home) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("cw web: {e}");
                    return 1;
                }
            },
        },
    };

    let url = format!("http://127.0.0.1:{}", handle.port);
    println!("CrossWeave: {url}\nCtrl-C stops the local workspace.");

    let mut app_proc = None;
    if !opts.no_open {
        if opts.app {
            app_proc = open_app_window(&paths.home, &url);
        } else {
            open_browser(&url);
        }
    }

    if let Some(mut proc_child) = app_proc {
        let started = Instant::now();
        let _ = proc_child.wait();
        if started.elapsed() < Duration::from_millis(1500) {
            if let Some(j) = handle.join.take() {
                let _ = j.join();
            }
        } else {
            handle.shutdown();
        }
    } else if let Some(j) = handle.join.take() {
        let _ = j.join();
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as IoRead, Write as IoWrite};
    use std::net::TcpStream;

    fn http_raw(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&str>) -> (u16, String, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut has_host = false;
        let mut req_str = format!("{method} {path} HTTP/1.1\r\n");
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("host") {
                has_host = true;
            }
            req_str.push_str(&format!("{k}: {v}\r\n"));
        }
        if !has_host {
            req_str.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
        }
        req_str.push_str("Connection: close\r\n");
        if let Some(b) = body {
            req_str.push_str(&format!("Content-Length: {}\r\n", b.len()));
            req_str.push_str("\r\n");
            req_str.push_str(b);
        } else {
            req_str.push_str("\r\n");
        }
        stream.write_all(req_str.as_bytes()).unwrap();
        let mut resp = Vec::new();
        let _ = stream.read_to_end(&mut resp);
        let text = String::from_utf8_lossy(&resp).into_owned();
        let (head, body_out) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (status, head.to_string(), body_out.to_string())
    }

    #[test]
    fn system_context_detection_marks_injected_messages() {
        let cases = [
            "Environment\n\nYou have been invoked in the following environment:",
            "You are powered by the model named account/model.",
            "Available agent types for the Agent tool:\n- Explore",
            "The following skills are available for use with the Skill tool:\n- foo",
            "<total_tokens>15000000 tokens left</total_tokens>",
            "Today's date is 2026-11-20.",
            "<system-reminder>keep quiet</system-reminder>",
        ];
        for c in cases {
            assert!(is_system_context("user", c), "expected system for: {c}");
        }
        assert!(!is_system_context("user", "Real user question"));
        assert!(!is_system_context("assistant", "Environment\nfoo"));
    }

    #[test]
    fn strip_cli_diagnostics_removes_claude_noise() {
        let raw = "[claude-code:unrecognized_model]{\"model\":\"glm-5.3\"}\n真实回复内容\n";
        assert_eq!(strip_cli_diagnostics(raw), "真实回复内容\n");
    }

    #[test]
    fn second_server_on_a_busy_port_fails() {
        // Python fix 67763b7: on Windows SO_REUSEADDR let a second server share the port,
        // so `cw web` never fell back to a free one. Rust's std never sets SO_REUSEADDR on
        // Windows, so the bind fails on every OS.
        let tmp = env::temp_dir().join(format!("cw_web_busy_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let mut first = start_web_server(StorePaths::for_home(&tmp), 0, String::new()).unwrap();
        let second = start_web_server(StorePaths::for_home(&tmp), first.port, String::new());
        assert!(second.is_err(), "a second server bound busy port {}", first.port);
        first.shutdown();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn install_desktop_writes_entry_icon_and_env_then_uninstalls() {
        let home = env::temp_dir().join(format!("cw_web_desktop_{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let (desktop, icon) = install_desktop(&home, Some("/mnt/win")).unwrap();
        let text = fs::read_to_string(&desktop).unwrap();
        let exec = text.lines().find(|l| l.starts_with("Exec=")).unwrap();
        assert!(exec.ends_with(" gui --home /mnt/win"), "{exec}");
        assert!(text.contains("Name=CrossWeave\n"));
        assert!(text.contains("Terminal=false\n"));
        assert!(text.contains("StartupWMClass=crossweave\n"));
        assert!(text.contains(&format!("Icon={}\n", icon.display())));
        assert!(fs::read_to_string(&icon).unwrap().contains("<svg"));
        assert!(gui_env_file(&home).is_file());

        let removed = uninstall_desktop(&home);
        assert_eq!(removed, vec![desktop.clone(), icon.clone()]);
        assert!(!desktop.exists() && !icon.exists());
        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(not(all(unix, not(target_os = "macos"))))]
    #[test]
    fn install_desktop_is_linux_only() {
        let home = env::temp_dir().join(format!("cw_web_desktop_{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        assert!(install_desktop(&home, None).is_err());
        assert!(!desktop::desktop_file(&home).exists());
        assert!(uninstall_desktop(&home).is_empty());
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn workspace_serves_assets_enforces_host_and_csrf() {
        let tmp = env::temp_dir().join(format!("cw_web_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let paths = StorePaths::for_home(&tmp);

        let mut handle = start_web_server(paths, 0, "/mnt/win".to_string()).unwrap();
        let port = handle.port;

        let (st, head, body) = http_raw(port, "GET", "/", &[], None);
        assert_eq!(st, 200);
        assert!(body.contains(&handle.state.token));
        assert!(!body.contains("__CW_TOKEN__"));
        assert!(body.contains("/mnt/win"));
        assert!(head.contains("frame-ancestors 'none'"));

        assert_eq!(http_raw(port, "GET", "/app.js", &[], None).0, 200);
        assert_eq!(http_raw(port, "GET", "/style.css", &[], None).0, 200);
        assert_eq!(http_raw(port, "GET", "/favicon.svg", &[], None).0, 200);
        assert_eq!(http_raw(port, "GET", "/../../install.sh", &[], None).0, 404);

        // Host rebinding blocked
        assert_eq!(
            http_raw(port, "GET", "/api/sessions", &[("Host", "evil.example")], None).0,
            403
        );

        // POST without CSRF token/origin blocked
        assert_eq!(
            http_raw(
                port,
                "POST",
                "/api/delete",
                &[("Content-Type", "application/json")],
                Some(r#"{"tool":"claude","id":"s1"}"#),
            )
            .0,
            403
        );

        // POST with valid CSRF token reaches handler (returns 400 because session doesn't exist)
        let origin = format!("http://127.0.0.1:{port}");
        let tok = handle.state.token.clone();
        let (st_del, _, _) = http_raw(
            port,
            "POST",
            "/api/delete",
            &[
                ("Content-Type", "application/json"),
                ("Origin", &origin),
                ("X-CW-Token", &tok),
            ],
            Some(r#"{"tool":"claude","id":"missing"}"#),
        );
        assert_eq!(st_del, 400);

        handle.shutdown();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(feature = "vault")]
    #[test]
    fn memory_graph_serves_only_active_generated_evidence() {
        let home = env::temp_dir().join(format!("cw_graph_web_{}", std::process::id()));
        let mut paths = StorePaths::for_home(&home);
        let vault = home.join("vault");
        paths.vault_dir = Some(vault.clone());
        let mut server = start_web_server(paths, 0, String::new()).unwrap();
        let read_graph = || {
            let (status, _, body) = http_raw(server.port, "GET", "/api/memory/graph", &[], None);
            assert_eq!(status, 200);
            serde_json::from_str::<Value>(&body).unwrap()
        };
        assert_eq!(read_graph(), json!({"nodes": [], "facts": []}));
        for (dir, kind, title, active) in [
            ("entities", "entity", "PN7220", true),
            ("concepts", "concept", "NFC", true),
            ("concepts", "concept", "retired", false),
        ] {
            let folder = vault.join("_memory").join(dir);
            fs::create_dir_all(&folder).unwrap();
            let page = format!(
                "---\nkind: cw-{kind}\nactive: {active}\ntitle: {title}\n---\n# {title}\n\n- **现状** · 读卡正常 [[board/test|test]]\n{}\n- **私有** · manual [[board/private|private]]",
                cw_vault::wiki::OWN_MARKER
            );
            fs::write(folder.join(format!("{title}.md")), page).unwrap();
        }
        let data = read_graph();
        assert_eq!(data["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(data["nodes"][0]["facts"], json!([0]));
        assert_eq!(data["nodes"][1]["facts"], json!([0]));
        assert_eq!(data["facts"], json!([{"section":"现状","text":"读卡正常","sources":["board/test"]}]));
        assert!(!data.to_string().contains("retired"));
        server.shutdown();
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn desktop_quote_escapes_special_chars() {
        assert_eq!(desktop_quote("/home/hunt/.local/bin/cw"), "/home/hunt/.local/bin/cw");
        assert_eq!(desktop_quote("/mnt/my win"), "\"/mnt/my win\"");
    }
}
