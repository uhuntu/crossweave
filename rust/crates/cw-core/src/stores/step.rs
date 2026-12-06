use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::common::{
    all_text_blocks, block_text, decode_project_dir_name, dict_field, flatten_whitespace,
    for_each_line_lossy, is_injected_or_pasted, is_trivial_title, join_with_fair_budget,
    parse_iso_ts, read_jsonl, sample_stride, title_or_placeholder, truncate_chars,
    unwrap_openclaw_ctx, StorePaths, TITLE_SCAN_LINES,
};
use crate::model::LightRecord;

pub const STEP_IMAGE_PREFIX: &str = "[Image #";

fn file_mtime_secs(path: &Path) -> Option<f64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(dur.as_secs_f64())
}

pub fn tree_store_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return files;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if let Ok(sub_entries) = fs::read_dir(&path) {
                for sub in sub_entries.flatten() {
                    let Some(sname) = sub.file_name().into_string().ok() else {
                        continue;
                    };
                    if sname.starts_with('.') || !sname.ends_with(".jsonl") {
                        continue;
                    }
                    let sp = sub.path();
                    if sp.is_file() {
                        files.push(sp);
                    }
                }
            }
        } else if name.ends_with(".jsonl") && path.is_file() {
            files.push(path);
        }
    }
    files
}

pub fn step_session_header(
    path: &Path,
) -> (Option<String>, Option<String>, Option<f64>, Option<String>) {
    let mut result = (None, None, None, None);
    for_each_line_lossy(path, |i, line| {
        if i > 20 {
            return false;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if d.get("type").and_then(|v| v.as_str()) == Some("session") {
            let sid = d
                .get("id")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let cwd = d
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let started = d
                .get("timestamp")
                .and_then(|v| v.as_str())
                .and_then(parse_iso_ts);
            let name = d
                .get("name")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            result = (sid, cwd, started, name);
            return false;
        }
        true
    });
    result
}

/// Match `^\d{4}-\d{2}-\d{2}T[^_]*_(.+)$` on the stem of `path`.
pub fn step_session_id_from_filename(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let b = stem.as_bytes();
    if b.len() >= 12
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'T'
    {
        if let Some(underscore_pos) = stem[11..].find('_') {
            let id_part = &stem[11 + underscore_pos + 1..];
            if !id_part.is_empty() {
                return id_part.to_string();
            }
        }
    }
    stem.to_string()
}

pub fn tree_store_records(root: &Path, tool: &str, show_all: bool) -> Vec<LightRecord> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut by_id: HashMap<String, LightRecord> = HashMap::new();
    for path in tree_store_files(root) {
        let Some(mtime) = file_mtime_secs(&path) else {
            continue;
        };
        let (hdr_sid, hdr_cwd, started, name) = step_session_header(&path);
        let sid = hdr_sid.unwrap_or_else(|| step_session_id_from_filename(&path));
        if !show_all && sid.starts_with("subagent-") {
            continue;
        }
        if let Some(prev) = by_id.get(&sid) {
            if prev.ts >= mtime {
                continue;
            }
        }
        let cwd = hdr_cwd.or_else(|| {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(decode_project_dir_name)
        });
        let mut rec = LightRecord::new(tool, sid.clone(), mtime);
        rec.path = Some(path);
        rec.cwd = cwd;
        rec.started = started;
        rec.name = name;
        by_id.insert(sid, rec);
    }
    by_id.into_values().collect()
}

pub fn merge_tree_store_records(
    primary_root: &Path,
    rel_parts: &[&str],
    tool: &str,
    extra_homes: &[PathBuf],
    show_all: bool,
) -> Vec<LightRecord> {
    let mut by_id: HashMap<String, LightRecord> = tree_store_records(primary_root, tool, show_all)
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    for home in extra_homes {
        let mut root = home.clone();
        for part in rel_parts {
            root.push(part);
        }
        let home_str = home.to_string_lossy().into_owned();
        for mut rec in tree_store_records(&root, tool, show_all) {
            if let Some(prev) = by_id.get(&rec.id) {
                if prev.extra_home.is_none() || prev.ts >= rec.ts {
                    continue;
                }
            }
            rec.extra_home = Some(home_str.clone());
            by_id.insert(rec.id.clone(), rec);
        }
    }
    by_id.into_values().collect()
}

pub fn step_light_records(paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
    merge_tree_store_records(
        &paths.step_sessions,
        &[".stepcode", "agent", "sessions"],
        "step",
        &paths.extra_homes,
        show_all,
    )
}

pub fn pi_light_records(paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
    merge_tree_store_records(
        &paths.pi_sessions,
        &[".pi", "agent", "sessions"],
        "pi",
        &paths.extra_homes,
        show_all,
    )
}

pub fn step_resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let mut matches: Vec<String> = step_light_records(paths, true)
        .into_iter()
        .filter(|r| r.id.starts_with(prefix))
        .map(|r| r.id)
        .collect();
    matches.sort();
    matches.dedup();
    matches
}

pub fn pi_resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let mut matches: Vec<String> = pi_light_records(paths, true)
        .into_iter()
        .filter(|r| r.id.starts_with(prefix))
        .map(|r| r.id)
        .collect();
    matches.sort();
    matches.dedup();
    matches
}

pub fn step_session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    step_light_records(paths, true)
        .into_iter()
        .find(|r| r.id == sid)
        .and_then(|r| r.cwd)
}

pub fn pi_session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    pi_light_records(paths, true)
        .into_iter()
        .find(|r| r.id == sid)
        .and_then(|r| r.cwd)
}

pub fn step_message_text(message: &Value) -> Option<String> {
    let content = message.get("content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = content.as_array() {
        for block in arr {
            if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                return Some(block_text(block).to_string());
            }
        }
    }
    None
}

pub fn step_title(path: &Path) -> String {
    let mut fallback: Option<String> = None;
    let mut title: Option<String> = None;
    for_each_line_lossy(path, |i, line| {
        if i > TITLE_SCAN_LINES {
            return false;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if d.get("type").and_then(|v| v.as_str()) != Some("message") {
            return true;
        }
        let Some(msg) = d.get("message").filter(|v| v.is_object()) else {
            return true;
        };
        if msg.get("role").and_then(|v| v.as_str()) != Some("user") {
            return true;
        }
        let text = unwrap_openclaw_ctx(step_message_text(msg).as_deref().unwrap_or(""));
        if text.trim().is_empty() {
            return true;
        }
        let stripped = flatten_whitespace(&text);
        if stripped.starts_with(STEP_IMAGE_PREFIX) {
            return true;
        }
        if fallback.is_none() {
            fallback = Some(truncate_chars(&stripped, 70));
        }
        if title.is_none() && !is_injected_or_pasted(&text) && !is_trivial_title(&stripped) {
            title = Some(truncate_chars(&stripped, 70));
        }
        true
    });
    title_or_placeholder(title, fallback)
}

pub fn step_display_name(path: &Path) -> Option<String> {
    let mut name: Option<String> = None;
    let mut found = false;
    for d in read_jsonl(path) {
        if d.get("type").and_then(|v| v.as_str()) != Some("session_info") {
            continue;
        }
        found = true;
        name = None;
        for key in ["name", "displayName", "title"] {
            if let Some(val) = d.get(key).and_then(|v| v.as_str()) {
                if !val.trim().is_empty() {
                    name = Some(truncate_chars(&flatten_whitespace(val), 70));
                    break;
                }
            }
        }
    }
    if !found {
        let (_, _, _, header_name) = step_session_header(path);
        if let Some(hn) = header_name {
            if !hn.trim().is_empty() {
                name = Some(truncate_chars(&flatten_whitespace(&hn), 70));
            }
        }
    }
    name
}

pub fn step_title_with_name(path: &Path) -> String {
    if let Some(name) = step_display_name(path) {
        return name;
    }
    step_title(path)
}

pub fn step_handoff_messages(path: &Path) -> Vec<(String, String)> {
    let mut messages = Vec::new();
    for d in read_jsonl(path) {
        if d.get("type").and_then(|v| v.as_str()) != Some("message") {
            continue;
        }
        let Some(message) = dict_field(&d, "message") else {
            continue;
        };
        let Some(role) = message.get("role").and_then(|v| v.as_str()) else {
            continue;
        };
        if role != "user" && role != "assistant" {
            continue;
        }
        let texts = all_text_blocks(message.get("content"), &["text"]);
        if !texts.is_empty() {
            messages.push((role.to_string(), texts.join("\n\n")));
        }
    }
    messages
}

fn value_as_command(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        let t = s.trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    if let Some(arr) = v.as_array() {
        let joined = arr.iter().map(json_str_part).collect::<Vec<_>>().join(" ");
        let t = joined.trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    None
}

fn json_str_part(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub fn step_tool_call_text(block: &Value) -> String {
    let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let mut arguments = block.get("arguments").cloned().unwrap_or(Value::Null);
    if let Value::String(ref s) = arguments {
        if let Ok(parsed) = serde_json::from_str::<Value>(s) {
            arguments = parsed;
        }
    }
    if let Some(map) = arguments.as_object() {
        let cmd_val = map
            .get("command")
            .filter(|v| match v {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
                Value::String(s) => !s.is_empty(),
                Value::Array(a) => !a.is_empty(),
                Value::Object(m) => !m.is_empty(),
            })
            .or_else(|| map.get("cmd"));
        if let Some(cmd) = cmd_val.and_then(value_as_command) {
            return cmd;
        }
    }
    let body = match &arguments {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    let joined = [name, body.as_str()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&joined, 400)
}

pub fn step_snippet(path: &Path, max_messages: usize, max_chars: usize) -> String {
    let mut texts = Vec::new();
    for_each_line_lossy(path, |i, line| {
        if i > 20000 {
            return false;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if d.get("type").and_then(|v| v.as_str()) != Some("message") {
            return true;
        }
        let Some(message) = dict_field(&d, "message") else {
            return true;
        };
        let Some(role) = message.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        if !matches!(role, "user" | "assistant" | "toolResult") {
            return true;
        }
        let Some(blocks) = message.get("content").and_then(|v| v.as_array()) else {
            return true;
        };
        for block in blocks {
            if !block.is_object() {
                continue;
            }
            match block.get("type").and_then(|v| v.as_str()) {
                Some("text") => {
                    let t = block_text(block).trim().replace('\n', " ");
                    if !t.is_empty() && !t.starts_with(STEP_IMAGE_PREFIX) {
                        texts.push(t);
                    }
                }
                Some("toolCall") => {
                    let t = step_tool_call_text(block).trim().replace('\n', " ");
                    if !t.is_empty() {
                        texts.push(t);
                    }
                }
                Some("thinking") => {
                    if let Some(t) = block.get("thinking").and_then(|v| v.as_str()) {
                        let trimmed = t.trim();
                        if !trimmed.is_empty() {
                            texts.push(truncate_chars(&trimmed.replace('\n', " "), 400));
                        }
                    }
                }
                _ => {}
            }
        }
        true
    });
    let sampled = sample_stride(&texts, max_messages);
    join_with_fair_budget(&sampled, max_chars)
}
