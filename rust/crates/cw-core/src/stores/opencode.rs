use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{params, types::ValueRef, Connection, OpenFlags};
use serde_json::Value;

use crate::common::{
    as_title_str, block_text, dict_field, flatten_whitespace, is_image_only, is_injected_or_pasted,
    is_trivial_title, join_with_fair_budget, list_field, sample_stride, title_or_placeholder,
    truncate_chars, unwrap_openclaw_ctx, StorePaths,
};
use crate::model::LightRecord;

pub const TITLE_SCAN_MESSAGES: usize = 50;

fn all_dbs(paths: &StorePaths) -> Vec<(PathBuf, Option<String>)> {
    let mut dbs = vec![(paths.opencode_db.clone(), None)];
    for home in &paths.extra_homes {
        dbs.push((
            home.join(".local")
                .join("share")
                .join("opencode")
                .join("opencode.db"),
            Some(home.to_string_lossy().into_owned()),
        ));
    }
    dbs
}

fn open_ro(db: &Path) -> Option<Connection> {
    if !db.is_file() {
        return None;
    }
    Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}

fn parse_json(raw: Option<&str>) -> Value {
    let Some(s) = raw else {
        return Value::Null;
    };
    serde_json::from_str::<Value>(s)
        .ok()
        .filter(|v| v.is_object())
        .unwrap_or(Value::Null)
}

fn epoch_from_ref(val: ValueRef<'_>) -> f64 {
    let ms = match val {
        ValueRef::Integer(i) => i as f64,
        ValueRef::Real(f) => f,
        _ => return 0.0,
    };
    ((ms / 1000.0) as i64) as f64
}

fn directory(val: Option<&str>) -> Option<String> {
    let s = val?;
    if s.is_empty() {
        return None;
    }
    #[cfg(windows)]
    {
        Some(s.replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        Some(s.to_string())
    }
}

/// Match `^(new|child) session - \d{4}-\d{2}-\d{2}T` case-insensitively.
fn is_placeholder_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("new session - ") {
        r
    } else if let Some(r) = lower.strip_prefix("child session - ") {
        r
    } else {
        return false;
    };
    let b = rest.as_bytes();
    b.len() >= 11
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b't'
}

fn user_text(data: &Value) -> &str {
    data.get("text").and_then(|v| v.as_str()).unwrap_or("")
}

fn assistant_text(data: &Value) -> String {
    let mut parts = Vec::new();
    for b in list_field(data, "content") {
        if b.get("type").and_then(|v| v.as_str()) == Some("text") {
            let t = block_text(b);
            if !t.trim().is_empty() {
                parts.push(t);
            }
        }
    }
    parts.join("\n\n")
}

fn is_empty_arg(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Object(m)) => m.is_empty(),
        _ => false,
    }
}

fn is_python_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x == 0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
    }
}

fn tool_call_text(block: &Value) -> String {
    let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let state = dict_field(block, "state");
    let arguments = state.and_then(|s| s.get("input"));
    if let Some(map) = arguments.and_then(|v| v.as_object()) {
        let cmd_val = map
            .get("command")
            .filter(|v| !is_python_falsy(v))
            .or_else(|| map.get("cmd"));
        if let Some(cmd) = cmd_val {
            if let Some(s) = cmd.as_str() {
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            } else if let Some(arr) = cmd.as_array() {
                let joined = arr
                    .iter()
                    .map(|p| match p {
                        Value::String(s) => s.clone(),
                        other => serde_json::to_string(other).unwrap_or_default(),
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                if !joined.trim().is_empty() {
                    return joined.trim().to_string();
                }
            }
        }
    }
    if is_empty_arg(arguments) {
        return name.to_string();
    }
    let body = match arguments {
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
        None => String::new(),
    };
    let joined = [name, body.as_str()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&joined, 400)
}

fn tool_output(block: &Value) -> String {
    let Some(state) = dict_field(block, "state") else {
        return String::new();
    };
    let mut texts = Vec::new();
    if let Some(arr) = state.get("content").and_then(|v| v.as_array()) {
        for b in arr {
            if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                let t = block_text(b);
                if !t.trim().is_empty() {
                    texts.push(t.to_string());
                }
            }
        }
    }
    if let Some(out) = state.get("output").and_then(|v| v.as_str()) {
        if !out.trim().is_empty() {
            texts.push(out.to_string());
        }
    }
    texts.join("\n")
}

fn iter_messages_in_con(con: &Connection, sid: &str) -> Vec<(String, Value)> {
    let Ok(mut stmt) =
        con.prepare("SELECT type, data FROM session_message WHERE session_id = ? ORDER BY seq")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![sid], |row| {
        let kind: Option<String> = row.get(0)?;
        let data: Option<String> = row.get(1)?;
        Ok((kind.unwrap_or_default(), parse_json(data.as_deref())))
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn iter_messages(paths: &StorePaths, sid: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (db, _) in all_dbs(paths) {
        if let Some(con) = open_ro(&db) {
            out.extend(iter_messages_in_con(&con, sid));
        }
    }
    out
}

fn first_prompt_in_con(con: &Connection, sid: &str) -> (Option<String>, Option<String>) {
    let mut fallback: Option<String> = None;
    for (i, (kind, data)) in iter_messages_in_con(con, sid).into_iter().enumerate() {
        if i >= TITLE_SCAN_MESSAGES {
            break;
        }
        if kind != "user" {
            continue;
        }
        let text = unwrap_openclaw_ctx(user_text(&data));
        if text.trim().is_empty() {
            continue;
        }
        let stripped = flatten_whitespace(&text);
        if is_image_only(&stripped) {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(truncate_chars(&stripped, 70));
        }
        if !is_injected_or_pasted(&text) && !is_trivial_title(&stripped) {
            return (Some(truncate_chars(&stripped, 70)), fallback);
        }
    }
    (None, fallback)
}

fn row_title(con: &Connection, sid: &str, stored: Option<&str>) -> String {
    if let Some(title) = as_title_str(stored) {
        if !title.is_empty() && !is_placeholder_title(&title) {
            return title;
        }
    }
    let (genuine, fallback) = first_prompt_in_con(con, sid);
    title_or_placeholder(genuine, fallback)
}

pub fn light_records(paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
    let mut by_id: HashMap<String, LightRecord> = HashMap::new();
    let sql = "SELECT id, directory, title, time_created, time_updated, parent_id, time_archived FROM session_v2";
    for (db, extra_home) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        let Ok(mut stmt) = con.prepare(sql) else {
            continue;
        };
        let Ok(mut rows) = stmt.query([]) else {
            continue;
        };
        while let Ok(Some(row)) = rows.next() {
            let sid: Option<String> = row.get(0).ok();
            let Some(sid) = sid.filter(|s| !s.is_empty()) else {
                continue;
            };
            let parent: Option<String> = row.get(5).ok().flatten();
            let archived: Option<rusqlite::types::Value> = row.get(6).ok();
            let is_archived = match archived {
                Some(rusqlite::types::Value::Integer(i)) => i != 0,
                Some(rusqlite::types::Value::Real(f)) => f != 0.0,
                Some(rusqlite::types::Value::Text(s)) => !s.is_empty(),
                _ => false,
            };
            let has_parent = parent.as_deref().is_some_and(|s| !s.is_empty());
            if !show_all && (has_parent || is_archived) {
                continue;
            }
            let created = row.get_ref(3).map(epoch_from_ref).unwrap_or(0.0);
            let updated_ref = row.get_ref(4).ok();
            let ts = match updated_ref {
                Some(ValueRef::Null) | None => created,
                Some(v) => epoch_from_ref(v),
            };
            if let Some(prev) = by_id.get(&sid) {
                if extra_home.is_some() && prev.extra_home.is_none() {
                    continue;
                }
                if prev.ts >= ts {
                    continue;
                }
            }
            let dir_raw: Option<String> = row.get(1).ok().flatten();
            let title_raw: Option<String> = row.get(2).ok().flatten();
            let mut rec = LightRecord::new("opencode", sid.clone(), ts);
            rec.cwd = directory(dir_raw.as_deref());
            rec.title = Some(row_title(&con, &sid, title_raw.as_deref()));
            rec.started = Some(created);
            rec.extra_home = extra_home.clone();
            by_id.insert(sid, rec);
        }
    }
    by_id.into_values().collect()
}

pub fn resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        let Ok(mut stmt) = con.prepare("SELECT id FROM session_v2") else {
            continue;
        };
        let Ok(rows) = stmt.query_map([], |row| row.get::<_, Option<String>>(0)) else {
            continue;
        };
        for sid in rows.flatten().flatten() {
            if !sid.is_empty() {
                ids.push(sid);
            }
        }
    }
    let mut matches: Vec<String> = ids
        .iter()
        .filter(|i| i.starts_with(prefix))
        .cloned()
        .collect();
    if matches.is_empty() && !prefix.starts_with("ses_") {
        let alt = format!("ses_{prefix}");
        matches = ids.into_iter().filter(|i| i.starts_with(&alt)).collect();
    }
    matches.sort();
    matches.dedup();
    matches
}

pub fn session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        if let Ok(raw) = con.query_row(
            "SELECT directory FROM session_v2 WHERE id = ?",
            params![sid],
            |row| row.get::<_, Option<String>>(0),
        ) {
            return directory(raw.as_deref());
        }
    }
    None
}

pub fn session_turns(paths: &StorePaths, sid: &str) -> Option<usize> {
    let mut total = 0usize;
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        if let Ok(count) = con.query_row(
            "SELECT COUNT(*) FROM session_message WHERE session_id = ? AND type = 'user'",
            params![sid],
            |row| row.get::<_, i64>(0),
        ) {
            if count > 0 {
                total += count as usize;
            }
        }
    }
    (total > 0).then_some(total)
}

pub fn handoff_messages(paths: &StorePaths, sid: &str) -> Vec<(String, String)> {
    let mut messages = Vec::new();
    for (kind, data) in iter_messages(paths, sid) {
        let text = if kind == "user" {
            user_text(&data).to_string()
        } else if kind == "assistant" {
            assistant_text(&data)
        } else {
            continue;
        };
        if !text.trim().is_empty() {
            messages.push((kind, text));
        }
    }
    messages
}

pub fn all_texts(paths: &StorePaths, sid: &str, with_tool_output: bool) -> Vec<String> {
    let mut texts = Vec::new();
    for (kind, data) in iter_messages(paths, sid) {
        if kind == "user" {
            let text = user_text(&data);
            if !text.trim().is_empty() {
                texts.push(text.to_string());
            }
            continue;
        }
        if kind != "assistant" {
            continue;
        }
        for block in list_field(&data, "content") {
            if !block.is_object() {
                continue;
            }
            let btype = block.get("type").and_then(|v| v.as_str());
            match btype {
                Some("text") => {
                    let t = block_text(block);
                    if !t.trim().is_empty() {
                        texts.push(t.to_string());
                    }
                }
                Some("reasoning") => {
                    let t = block_text(block);
                    if !t.trim().is_empty() {
                        texts.push(truncate_chars(t, 400));
                    }
                }
                Some("tool") => {
                    let call = tool_call_text(block);
                    if !call.is_empty() {
                        texts.push(call);
                    }
                    if with_tool_output {
                        let output = tool_output(block);
                        if !output.is_empty() {
                            texts.push(output);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    texts
}

pub fn snippet(paths: &StorePaths, sid: &str, max_messages: usize, max_chars: usize) -> String {
    let texts: Vec<String> = all_texts(paths, sid, false)
        .into_iter()
        .map(|t| flatten_whitespace(&t))
        .filter(|t| !t.is_empty())
        .collect();
    let sampled = sample_stride(&texts, max_messages);
    join_with_fair_budget(&sampled, max_chars)
}

pub fn last_message(paths: &StorePaths, sid: &str) -> Option<String> {
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        let Ok(mut stmt) = con.prepare(
            "SELECT type, data FROM session_message WHERE session_id = ? AND type IN ('user', 'assistant') ORDER BY seq DESC LIMIT 60",
        ) else {
            continue;
        };
        let Ok(mut rows) = stmt.query(params![sid]) else {
            continue;
        };
        while let Ok(Some(row)) = rows.next() {
            let kind: String = row.get(0).unwrap_or_default();
            let raw: Option<String> = row.get(1).ok().flatten();
            let data = parse_json(raw.as_deref());
            let text = if kind == "user" {
                user_text(&data).to_string()
            } else {
                assistant_text(&data)
            };
            if text.trim().is_empty() {
                continue;
            }
            if is_image_only(&text) || is_injected_or_pasted(&text) {
                continue;
            }
            return Some(text);
        }
    }
    None
}

pub fn first_user_text(paths: &StorePaths, sid: &str) -> String {
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        if let Ok(raw) = con.query_row(
            "SELECT data FROM session_message WHERE session_id = ? AND type = 'user' ORDER BY seq LIMIT 1",
            params![sid],
            |row| row.get::<_, Option<String>>(0),
        ) {
            return user_text(&parse_json(raw.as_deref())).to_string();
        }
    }
    String::new()
}

pub fn record_by_id(paths: &StorePaths, sid: &str) -> Option<LightRecord> {
    light_records(paths, true).into_iter().find(|r| r.id == sid)
}

pub fn opencode_schema(paths: &StorePaths) -> Option<&'static str> {
    let con = open_ro(&paths.opencode_db)?;
    let mut stmt = con
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .ok()?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .ok()?;
    let mut names = std::collections::HashSet::new();
    for name in rows.flatten() {
        names.insert(name);
    }
    if names.contains("session_v2") && names.contains("session_message") {
        Some("v2")
    } else if names.contains("session") && names.contains("message") && names.contains("part") {
        Some("legacy")
    } else {
        Some("")
    }
}
