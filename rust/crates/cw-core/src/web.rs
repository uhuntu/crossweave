//! `cw web` / `cw gui` — loopback-only local browser workspace over the native
//! Rust session readers.
//!
//! Served with `tiny_http`; the page, script and styles in `cw-core/web_assets/` are
//! embedded in the binary.

use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use regex::Regex;
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::chat;
use crate::common::{StorePaths, INJECTED_PREFIXES, TOOLS};
use crate::delete;
use crate::exporter::{self, ExportError, WikiClient};
use crate::llmwiki;
use crate::mcp_auth::{constant_time_eq, html_escape, token_urlsafe};
use crate::model::LightRecord;
use crate::rename;
use crate::search::DEFAULT_JUDGE;
use crate::stores;
use crate::ui;
use crate::zcode::{which_on_path, zcode_cli_on_path};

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

fn gui_env_file(home: &Path) -> PathBuf {
    home.join(".config").join("crossweave").join("gui-env.json")
}

fn desktop_file(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join("applications")
        .join("crossweave.desktop")
}

fn icon_file(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join("icons")
        .join("hicolor")
        .join("scalable")
        .join("apps")
        .join("crossweave.svg")
}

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

fn wiki_client() -> Result<WikiClient, ExportError> {
    let api_url = env::var(llmwiki::API_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| exporter::API_URL.to_string());
    let token = env::var(exporter::TOKEN_ENV).unwrap_or_default();
    WikiClient::new(&api_url, &token)
}

fn collect_md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_md_files(&p, out);
        } else if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(p);
        }
    }
}

fn rel_posix(path: &Path, root: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

fn read_prefix_utf8(path: &Path, max_bytes: usize) -> io::Result<String> {
    let mut fh = fs::File::open(path)?;
    let mut buf = vec![0u8; max_bytes];
    let n = fh.read(&mut buf)?;
    buf.truncate(n);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn wiki_status(paths: &StorePaths) -> Value {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return json!({
            "configured": false,
            "path": "",
            "name": "",
            "online": false,
            "pages": 0,
        });
    };
    let wiki_root = project.join("wiki");
    let mut md_files = Vec::new();
    collect_md_files(&wiki_root, &mut md_files);
    let mut pages = 0usize;
    for p in md_files {
        if let Some(rel) = rel_posix(&p, &wiki_root) {
            if !rel.split('/').any(|part| llmwiki::SKIP_DIRS.contains(&part)) {
                pages += 1;
            }
        }
    }
    let online = wiki_client()
        .ok()
        .and_then(|c| c.request("GET", "/health", None, 2).ok())
        .is_some();
    let name = project
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    json!({
        "configured": true,
        "path": project.to_string_lossy(),
        "name": name,
        "online": online,
        "pages": pages,
    })
}

pub fn list_wiki_pages(paths: &StorePaths) -> Vec<Value> {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return Vec::new();
    };
    let wiki_root = project.join("wiki");
    let mut md_files = Vec::new();
    collect_md_files(&wiki_root, &mut md_files);
    md_files.sort();

    let mut rows: Vec<(String, String, String, String, i64)> = Vec::new();
    for p in md_files {
        let Some(rel) = rel_posix(&p, &wiki_root) else {
            continue;
        };
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.iter().any(|part| llmwiki::SKIP_DIRS.contains(part)) {
            continue;
        }
        let Ok(meta) = fs::metadata(&p) else {
            continue;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let Ok(head) = read_prefix_utf8(&p, 4096) else {
            continue;
        };
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = llmwiki::page_title(&head, &stem);
        let category = if parts.len() > 1 {
            parts[0].to_string()
        } else {
            String::new()
        };
        rows.push((rel, stem, title, category, mtime));
    }

    rows.sort_by(|a, b| {
        let a_pin = usize::from(!(a.0 == "index.md" || a.0 == "overview.md"));
        let b_pin = usize::from(!(b.0 == "index.md" || b.0 == "overview.md"));
        a_pin
            .cmp(&b_pin)
            .then_with(|| b.4.cmp(&a.4))
            .then_with(|| a.0.cmp(&b.0))
    });

    rows.into_iter()
        .map(|(rel, stem, title, category, mtime)| {
            json!({
                "rel": rel,
                "stem": stem,
                "title": title,
                "category": category,
                "mtime": mtime,
            })
        })
        .collect()
}

pub fn read_wiki_page(paths: &StorePaths, rel: &str) -> Result<Value, String> {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return Err("未配置 CW_LLM_WIKI".to_string());
    };
    if rel.trim().is_empty() {
        return Err("页面路径为空".to_string());
    }
    let wiki_root = fs::canonicalize(project.join("wiki")).map_err(|_| "页面不存在".to_string())?;
    let target = fs::canonicalize(wiki_root.join(rel)).map_err(|_| "页面不存在".to_string())?;
    let rel_clean = rel_posix(&target, &wiki_root).ok_or_else(|| "非法页面路径".to_string())?;
    if !target.is_file() {
        return Err("页面不存在".to_string());
    }
    let raw = read_prefix_utf8(&target, llmwiki::READ_BYTES)
        .map_err(|_| "无法读取页面".to_string())?;
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (fm_title, body) = llmwiki::split_frontmatter(&raw);
    let title = fm_title.unwrap_or_else(|| llmwiki::page_title(&raw, &stem));

    let re = Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").expect("valid wikilink regex");
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for cap in re.captures_iter(&body) {
        let t = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        if !t.is_empty() && seen.insert(t.to_string()) {
            let label = cap
                .get(2)
                .map(|m| m.as_str().trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(t);
            links.push(json!({ "target": t, "label": label }));
        }
    }

    Ok(json!({
        "rel": rel_clean,
        "stem": stem,
        "title": title,
        "body": body,
        "markdown": raw,
        "path": target.to_string_lossy(),
        "links": links,
    }))
}

pub fn export_to_wiki(paths: &StorePaths, tool: &str, sid: &str) -> Result<Value, String> {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return Err("未配置 CW_LLM_WIKI 环境变量".to_string());
    };
    if !TOOLS.contains(&tool) {
        return Err("不支持的工具".to_string());
    }
    let Some(record) = stores::find_record(paths, tool, sid) else {
        return Err("会话不存在".to_string());
    };
    let (target, written) = exporter::snapshot(paths, &project, tool, sid, Some(&record))
        .map_err(|e| e.0)?;
    let mut rescanned = false;
    let mut note = String::new();
    match wiki_client().and_then(|c| c.rescan(&project, None)) {
        Ok(_) => rescanned = true,
        Err(e) => note = e.0,
    }
    Ok(json!({
        "ok": true,
        "path": target.to_string_lossy(),
        "written": written,
        "rescanned": rescanned,
        "note": note,
    }))
}

pub fn rescan_wiki(paths: &StorePaths) -> Result<Value, String> {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return Err("未配置 CW_LLM_WIKI 环境变量".to_string());
    };
    let client = wiki_client().map_err(|e| e.0)?;
    client.rescan(&project, None).map_err(|e| e.0)?;
    Ok(json!({ "ok": true }))
}

pub fn wiki_graph(paths: &StorePaths) -> Value {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return json!({ "nodes": [], "edges": [] });
    };
    let wiki_root = project.join("wiki");
    let mut md_files = Vec::new();
    collect_md_files(&wiki_root, &mut md_files);
    md_files.sort();

    let mut pages: Vec<(String, String, String, String, String)> = Vec::new();
    let mut by_key: HashMap<String, String> = HashMap::new();

    for p in md_files {
        let Some(rel) = rel_posix(&p, &wiki_root) else {
            continue;
        };
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.iter().any(|part| llmwiki::SKIP_DIRS.contains(part)) {
            continue;
        }
        let Ok(raw) = read_prefix_utf8(&p, llmwiki::READ_BYTES) else {
            continue;
        };
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (fm_title, body) = llmwiki::split_frontmatter(&raw);
        let title = fm_title.unwrap_or_else(|| llmwiki::page_title(&raw, &stem));
        let category = if parts.len() > 1 {
            parts[0].to_string()
        } else {
            String::new()
        };
        let rel_lower = rel.to_lowercase();
        let rel_no_md = rel_lower
            .strip_suffix(".md")
            .unwrap_or(&rel_lower)
            .to_string();
        for k in [rel_lower, rel_no_md, stem.to_lowercase(), title.to_lowercase()] {
            by_key.entry(k).or_insert_with(|| rel.clone());
        }
        pages.push((rel, stem, title, category, body));
    }

    let re = Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").expect("valid wikilink regex");
    let mut edge_set: HashSet<(String, String)> = HashSet::new();
    let mut degree: HashMap<String, usize> = pages.iter().map(|p| (p.0.clone(), 0)).collect();

    for (rel, _, _, _, body) in &pages {
        for cap in re.captures_iter(body) {
            let mut raw_t = cap
                .get(1)
                .map(|m| m.as_str().trim().to_lowercase())
                .unwrap_or_default();
            if let Some(stripped) = raw_t.strip_suffix(".md") {
                raw_t = stripped.to_string();
            }
            let Some(dst) = by_key.get(&raw_t) else {
                continue;
            };
            if dst == rel {
                continue;
            }
            let pair = if rel < dst {
                (rel.clone(), dst.clone())
            } else {
                (dst.clone(), rel.clone())
            };
            if edge_set.insert(pair) {
                *degree.entry(rel.clone()).or_insert(0) += 1;
                *degree.entry(dst.clone()).or_insert(0) += 1;
            }
        }
    }

    let nodes: Vec<Value> = pages
        .into_iter()
        .map(|(rel, stem, title, cat, _)| {
            let deg = degree.get(&rel).copied().unwrap_or(0);
            json!({
                "id": rel,
                "stem": stem,
                "title": title,
                "category": cat,
                "degree": deg,
            })
        })
        .collect();
    let mut sorted_edges: Vec<(String, String)> = edge_set.into_iter().collect();
    sorted_edges.sort();
    let edges: Vec<Value> = sorted_edges
        .into_iter()
        .map(|(a, b)| json!({ "source": a, "target": b }))
        .collect();

    json!({ "nodes": nodes, "edges": edges })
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

fn open_browser(url: &str) {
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

fn desktop_quote(arg: &str) -> String {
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

struct ChildSlot {
    id: u64,
    child: Arc<Mutex<Option<Child>>>,
}

pub struct WebState {
    pub paths: StorePaths,
    pub token: String,
    pub initial_home: String,
    pub port: u16,
    lock: Mutex<WebRuntime>,
}

struct WebRuntime {
    active: HashSet<(String, String)>,
    processes: Vec<ChildSlot>,
    next_proc_id: u64,
    closing: bool,
}

impl WebState {
    pub fn new(paths: StorePaths, initial_home: String, port: u16) -> Self {
        Self {
            paths,
            token: token_urlsafe(32),
            initial_home,
            port,
            lock: Mutex::new(WebRuntime {
                active: HashSet::new(),
                processes: Vec::new(),
                next_proc_id: 1,
                closing: false,
            }),
        }
    }

    pub fn close_all_children(&self) {
        let slots: Vec<Arc<Mutex<Option<Child>>>> = {
            let mut rt = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            rt.closing = true;
            rt.processes.drain(..).map(|s| s.child).collect()
        };
        for slot in slots {
            if let Ok(mut guard) = slot.lock() {
                if let Some(ref mut child) = *guard {
                    stop_child(child);
                }
            }
        }
    }
}

pub struct WebServerHandle {
    pub port: u16,
    pub state: Arc<WebState>,
    stop: Arc<AtomicBool>,
    server: Arc<Server>,
    join: Option<JoinHandle<()>>,
}

impl WebServerHandle {
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.state.close_all_children();
        self.server.unblock();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for WebServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn start_web_server(
    paths: StorePaths,
    port: u16,
    initial_home: String,
) -> Result<WebServerHandle, String> {
    let addr = format!("127.0.0.1:{port}");
    let server = Server::http(&addr).map_err(|e| format!("{e}"))?;
    let actual_port = server
        .server_addr()
        .to_ip()
        .map(|sa| sa.port())
        .unwrap_or(port);
    let server = Arc::new(server);
    let state = Arc::new(WebState::new(paths, initial_home, actual_port));
    let stop = Arc::new(AtomicBool::new(false));

    let srv_clone = Arc::clone(&server);
    let st_clone = Arc::clone(&state);
    let stop_clone = Arc::clone(&stop);

    let join = thread::spawn(move || {
        while !stop_clone.load(Ordering::SeqCst) {
            match srv_clone.recv() {
                Ok(req) => {
                    let st = Arc::clone(&st_clone);
                    thread::spawn(move || handle_request(req, &st));
                }
                Err(_) => break,
            }
        }
    });

    Ok(WebServerHandle {
        port: actual_port,
        state,
        stop,
        server,
        join: Some(join),
    })
}

fn header_value(req: &Request, name: &str) -> Option<String> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

fn base_headers(content_type: &str) -> Vec<Header> {
    vec![
        Header::from_bytes("Content-Type", content_type).unwrap(),
        Header::from_bytes("Cache-Control", "no-store").unwrap(),
        Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap(),
        Header::from_bytes("Content-Security-Policy", CSP_HEADER).unwrap(),
    ]
}

fn send_bytes(req: Request, status: u16, content_type: &str, body: Vec<u8>) {
    let mut resp = Response::from_data(body).with_status_code(StatusCode(status));
    for h in base_headers(content_type) {
        resp.add_header(h);
    }
    let _ = req.respond(resp);
}

fn send_json(req: Request, status: u16, value: &Value) {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    send_bytes(req, status, "application/json; charset=utf-8", body);
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn valid_host(req: &Request, port: u16) -> bool {
    let Some(host) = header_value(req, "Host") else {
        return false;
    };
    host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

fn read_json_body(req: &mut Request, max_size: usize) -> Result<Value, String> {
    let len = req.body_length().unwrap_or(0);
    if len == 0 || len > max_size {
        return Err("请求体长度不合法".to_string());
    }
    let mut buf = Vec::with_capacity(len.min(max_size));
    let mut limited = req.as_reader().take((max_size + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|_| "读取请求体失败".to_string())?;
    if buf.is_empty() || buf.len() > max_size {
        return Err("请求体长度不合法".to_string());
    }
    let val: Value = serde_json::from_slice(&buf).map_err(|_| "请求格式不合法".to_string())?;
    if !val.is_object() {
        return Err("请求格式不合法".to_string());
    }
    Ok(val)
}

fn handle_request(req: Request, state: &Arc<WebState>) {
    if !valid_host(&req, state.port) {
        send_json(req, 403, &json!({ "error": "Invalid host" }));
        return;
    }

    let url = req.url().to_string();
    let (path, query_str) = url.split_once('?').unwrap_or((&url, ""));

    match req.method() {
        Method::Get => handle_get(req, state, path, query_str),
        Method::Post => {
            let origin = header_value(&req, "Origin").unwrap_or_default();
            let allowed_a = format!("http://127.0.0.1:{}", state.port);
            let allowed_b = format!("http://localhost:{}", state.port);
            let tok = header_value(&req, "X-CW-Token").unwrap_or_default();
            if (origin != allowed_a && origin != allowed_b)
                || !constant_time_eq(tok.as_bytes(), state.token.as_bytes())
            {
                send_json(
                    req,
                    403,
                    &json!({ "error": "Invalid request origin or token" }),
                );
                return;
            }
            dispatch_post(req, state, path);
        }
        _ => send_json(req, 405, &json!({ "error": "Method not allowed" })),
    }
}

fn handle_get(req: Request, state: &Arc<WebState>, path: &str, query_str: &str) {
    match path {
        "/favicon.svg" => send_bytes(
            req,
            200,
            "image/svg+xml; charset=utf-8",
            ICON_SVG.as_bytes().to_vec(),
        ),
        "/" => {
            let body = INDEX_HTML
                .replace("__CW_TOKEN__", &state.token)
                .replace("__CW_HOME__", &html_escape(&state.initial_home));
            send_bytes(req, 200, "text/html; charset=utf-8", body.into_bytes());
        }
        "/app.js" => send_bytes(
            req,
            200,
            "text/javascript; charset=utf-8",
            APP_JS.as_bytes().to_vec(),
        ),
        "/style.css" => send_bytes(
            req,
            200,
            "text/css; charset=utf-8",
            STYLE_CSS.as_bytes().to_vec(),
        ),
        "/api/sessions" => {
            let data = Value::Array(list_sessions(&state.paths));
            send_json(req, 200, &data);
        }
        "/api/conversation" => {
            let q = parse_query(query_str);
            let tool = q.get("tool").map(String::as_str).unwrap_or("");
            let sid = q.get("id").map(String::as_str).unwrap_or("");
            match conversation(&state.paths, tool, sid) {
                Ok(data) => send_json(req, 200, &data),
                Err(msg) => send_json(req, 404, &json!({ "error": msg })),
            }
        }
        "/api/wiki/status" => {
            let data = wiki_status(&state.paths);
            send_json(req, 200, &data);
        }
        "/api/wiki/pages" => {
            let data = Value::Array(list_wiki_pages(&state.paths));
            send_json(req, 200, &data);
        }
        "/api/wiki/page" => {
            let q = parse_query(query_str);
            let rel = q.get("rel").map(String::as_str).unwrap_or("");
            match read_wiki_page(&state.paths, rel) {
                Ok(data) => send_json(req, 200, &data),
                Err(msg) => send_json(req, 404, &json!({ "error": msg })),
            }
        }
        "/api/memory/graph" => {
            let vault = state.paths.vault_dir.clone().unwrap_or_else(|| {
                match env::var("CW_VAULT") {
                    Ok(dir) if !dir.trim().is_empty() =>
                        crate::common::expand_user_path(dir.trim(), &state.paths.home),
                    _ => state.paths.default_vault_path(),
                }
            });
            match crate::wiki::graph::web_snapshot(&vault) {
                Ok(data) => send_json(req, 200, &data),
                Err(_) => send_json(req, 500, &json!({"error":"无法读取记忆图谱，请检查知识库后刷新。"})),
            }
        }
        "/api/wiki/graph" => {
            let data = wiki_graph(&state.paths);
            send_json(req, 200, &data);
        }
        "/api/launch-options" => {
            let data = json!({
                "tools": available_tools(),
                "dirs": recent_directories(&state.paths, 8),
            });
            send_json(req, 200, &data);
        }
        _ => send_json(req, 404, &json!({ "error": "Not found" })),
    }
}

fn dispatch_post(mut req: Request, state: &Arc<WebState>, path: &str) {
    match path {
        "/api/rename" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let (Some(tool), Some(sid), Some(title)) = (
                data.get("tool").and_then(Value::as_str),
                data.get("id").and_then(Value::as_str),
                data.get("title").and_then(Value::as_str),
            ) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            {
                let rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
                if rt.active.contains(&(tool.to_string(), sid.to_string())) {
                    return send_json(
                        req,
                        409,
                        &json!({ "error": "该会话正在运行，请等待完成后再重命名" }),
                    );
                }
            }
            match rename_session(&state.paths, tool, sid, title) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/rename/propose" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let (Some(tool), Some(sid)) = (
                data.get("tool").and_then(Value::as_str),
                data.get("id").and_then(Value::as_str),
            ) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            match propose_session_title(&state.paths, tool, sid) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/delete" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let (Some(tool), Some(sid)) = (
                data.get("tool").and_then(Value::as_str),
                data.get("id").and_then(Value::as_str),
            ) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            {
                let rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
                if rt.active.contains(&(tool.to_string(), sid.to_string())) {
                    return send_json(
                        req,
                        409,
                        &json!({ "error": "该会话正在运行，请等待完成后再删除" }),
                    );
                }
            }
            match delete_session(&state.paths, tool, sid) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/export-wiki" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let (Some(tool), Some(sid)) = (
                data.get("tool").and_then(Value::as_str),
                data.get("id").and_then(Value::as_str),
            ) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            match export_to_wiki(&state.paths, tool, sid) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/wiki/rescan" => match rescan_wiki(&state.paths) {
            Ok(v) => send_json(req, 200, &v),
            Err(msg) => send_json(req, 400, &json!({ "error": msg })),
        },
        "/api/launch" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let Some(tool) = data.get("tool").and_then(Value::as_str) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            let cwd = data.get("cwd").and_then(Value::as_str).unwrap_or("");
            let yolo = data.get("yolo").and_then(Value::as_bool).unwrap_or(false);
            match launch_agent_terminal(&state.paths, tool, Some(cwd), yolo) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/chat" => handle_chat(req, state),
        _ => send_json(req, 404, &json!({ "error": "Not found" })),
    }
}

fn handle_chat(mut req: Request, state: &Arc<WebState>) {
    let data = match read_json_body(&mut req, 128_000) {
        Ok(v) => v,
        Err(_) => return send_json(req, 400, &json!({ "error": "消息长度不合法" })),
    };
    let tool = data
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("zcode")
        .to_string();
    let (Some(sid), Some(text)) = (
        data.get("id").and_then(Value::as_str),
        data.get("text").and_then(Value::as_str),
    ) else {
        return send_json(req, 400, &json!({ "error": "请输入消息" }));
    };
    if !chat::CHAT_TOOLS.contains(&tool.as_str()) || text.trim().is_empty() {
        return send_json(req, 400, &json!({ "error": "请输入消息" }));
    }
    let info = match conversation(&state.paths, &tool, sid) {
        Ok(v) => v,
        Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
    };
    if !info.get("can_chat").and_then(Value::as_bool).unwrap_or(false) {
        return send_json(req, 400, &json!({ "error": format!("本机未安装 {tool} CLI") }));
    }
    let cwd = info
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if cwd.is_empty() || !Path::new(&cwd).is_dir() {
        return send_json(req, 400, &json!({ "error": "会话目录不可用" }));
    }

    let key = (tool.clone(), sid.to_string());
    {
        let mut rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
        if rt.closing || rt.active.contains(&key) {
            return send_json(req, 409, &json!({ "error": "该会话正在运行，请等待完成" }));
        }
        rt.active.insert(key.clone());
    }

    let argv = match chat::turn_command(&tool, sid, text) {
        Ok(a) => a,
        Err(e) => {
            let mut rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
            rt.active.remove(&key);
            return send_json(req, 400, &json!({ "error": e }));
        }
    };

    // On Windows an npm-installed CLI is a .cmd shim that Command cannot start by name.
    let argv = crate::common::spawnable(&argv);
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let mut rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
            rt.active.remove(&key);
            return send_json(req, 500, &json!({ "error": format!("无法启动 {tool}: {err}") }));
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let child_arc = Arc::new(Mutex::new(Some(child)));
    let proc_id = {
        let mut rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
        if rt.closing {
            rt.active.remove(&key);
            drop(rt);
            if let Ok(mut g) = child_arc.lock() {
                if let Some(ref mut c) = *g {
                    stop_child(c);
                }
            }
            return send_json(req, 503, &json!({ "error": "服务正在关闭" }));
        }
        let id = rt.next_proc_id;
        rt.next_proc_id += 1;
        rt.processes.push(ChildSlot {
            id,
            child: Arc::clone(&child_arc),
        });
        id
    };

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    if let Some(mut out) = stdout {
        let tx1 = tx.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = out.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if tx1.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(mut err_pipe) = stderr {
        let tx2 = tx;
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err_pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if tx2.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    } else {
        drop(tx);
    }

    let reader = ChatStreamReader {
        rx,
        pending_utf8: Vec::new(),
        out_buf: VecDeque::new(),
        done_sent: false,
        child: child_arc,
        proc_id,
        key,
        state: Arc::clone(state),
    };

    let resp = Response::new(
        StatusCode(200),
        base_headers("application/x-ndjson; charset=utf-8"),
        reader,
        None,
        None,
    );
    let _ = req.respond(resp);
}

struct ChatStreamReader {
    rx: mpsc::Receiver<Vec<u8>>,
    pending_utf8: Vec<u8>,
    out_buf: VecDeque<u8>,
    done_sent: bool,
    child: Arc<Mutex<Option<Child>>>,
    proc_id: u64,
    key: (String, String),
    state: Arc<WebState>,
}

impl ChatStreamReader {
    fn push_event(&mut self, val: &Value) {
        if let Ok(mut s) = serde_json::to_string(val) {
            s.push('\n');
            self.out_buf.extend(s.into_bytes());
        }
    }

    fn decode_incremental(&mut self, chunk: &[u8], final_flush: bool) -> String {
        self.pending_utf8.extend_from_slice(chunk);
        if final_flush {
            let raw = std::mem::take(&mut self.pending_utf8);
            return String::from_utf8_lossy(&raw).into_owned();
        }
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending_utf8) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending_utf8.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        out.push_str(
                            std::str::from_utf8(&self.pending_utf8[..valid_up_to]).unwrap_or(""),
                        );
                    }
                    if let Some(error_len) = err.error_len() {
                        out.push('\u{FFFD}');
                        self.pending_utf8.drain(..valid_up_to + error_len);
                    } else {
                        self.pending_utf8.drain(..valid_up_to);
                        break;
                    }
                }
            }
        }
        out
    }
}

impl Read for ChatStreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.out_buf.is_empty() {
            if self.done_sent {
                return Ok(0);
            }
            match self.rx.recv() {
                Ok(chunk) => {
                    let decoded = self.decode_incremental(&chunk, false);
                    let cleaned = strip_cli_diagnostics(&decoded);
                    if !cleaned.is_empty() {
                        self.push_event(&json!({ "output": cleaned }));
                    }
                }
                Err(_) => {
                    let tail = self.decode_incremental(&[], true);
                    let cleaned = strip_cli_diagnostics(&tail);
                    if !cleaned.is_empty() {
                        self.push_event(&json!({ "output": cleaned }));
                    }
                    let code = self
                        .child
                        .lock()
                        .ok()
                        .and_then(|mut g| g.as_mut().and_then(|c| c.wait().ok()))
                        .and_then(|st| st.code())
                        .unwrap_or(1);
                    self.push_event(&json!({ "done": true, "code": code }));
                    self.done_sent = true;
                }
            }
        }
        let n = buf.len().min(self.out_buf.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.out_buf.pop_front().unwrap();
        }
        Ok(n)
    }
}

impl Drop for ChatStreamReader {
    fn drop(&mut self) {
        if let Ok(mut g) = self.child.lock() {
            if let Some(ref mut c) = *g {
                stop_child(c);
            }
        }
        let mut rt = self.state.lock.lock().unwrap_or_else(|e| e.into_inner());
        rt.active.remove(&self.key);
        rt.processes.retain(|s| s.id != self.proc_id);
    }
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
        assert!(!desktop_file(&home).exists());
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
                crate::wiki::OWN_MARKER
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
