use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{params, types::ValueRef, Connection, OpenFlags};
use serde_json::Value;

use crate::common::{
    as_title_str, dict_field, flatten_whitespace, is_image_only, is_injected_or_pasted,
    is_trivial_title, join_with_fair_budget, sample_stride, title_or_placeholder, truncate_chars,
    StorePaths,
};
use crate::model::LightRecord;

pub const TITLE_SCAN_MESSAGES: usize = 50;

fn all_dbs(paths: &StorePaths) -> Vec<(PathBuf, Option<String>)> {
    let mut dbs = vec![(paths.zcode_db.clone(), None)];
    for home in &paths.extra_homes {
        dbs.push((
            home.join(".zcode").join("cli").join("db").join("db.sqlite"),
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

fn part_text(part: &Value) -> &str {
    if part.get("type").and_then(|v| v.as_str()) != Some("text") {
        return "";
    }
    part.get("text").and_then(|v| v.as_str()).unwrap_or("")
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

fn tool_part_text(part: &Value) -> String {
    let state = dict_field(part, "state");
    let name = part.get("tool").and_then(|v| v.as_str()).unwrap_or("");
    let arguments = state
        .and_then(|s| s.get("input"))
        .and_then(|v| v.as_object());
    if let Some(map) = arguments {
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
    let body = match arguments {
        Some(map) if !map.is_empty() => serde_json::to_string(map).unwrap_or_default(),
        _ => String::new(),
    };
    let joined = [name, body.as_str()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&joined, 400)
}

fn message_parts_in_con(con: &Connection, mid: &str) -> Vec<Value> {
    let Ok(mut stmt) = con.prepare("SELECT data FROM part WHERE message_id = ? ORDER BY sequence")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![mid], |row| {
        let raw: Option<String> = row.get(0)?;
        Ok(parse_json(raw.as_deref()))
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn iter_messages_in_con(con: &Connection, sid: &str) -> Vec<(Option<String>, String)> {
    let Ok(mut stmt) =
        con.prepare("SELECT id, data FROM message WHERE session_id = ? ORDER BY sequence")
    else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params![sid], |row| {
        let mid: String = row.get(0)?;
        let raw: Option<String> = row.get(1)?;
        let role = parse_json(raw.as_deref())
            .get("role")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        Ok((role, mid))
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn first_prompt_in_con(con: &Connection, sid: &str) -> (Option<String>, Option<String>) {
    let mut fallback: Option<String> = None;
    let mut title: Option<String> = None;
    for (i, (role, mid)) in iter_messages_in_con(con, sid).into_iter().enumerate() {
        if i >= TITLE_SCAN_MESSAGES || (title.is_some() && fallback.is_some()) {
            break;
        }
        if role.as_deref() != Some("user") {
            continue;
        }
        for part in message_parts_in_con(con, &mid) {
            let text = part_text(&part);
            if text.trim().is_empty() {
                continue;
            }
            let stripped = flatten_whitespace(text);
            if is_image_only(&stripped) || is_injected_or_pasted(text) {
                continue;
            }
            if fallback.is_none() {
                fallback = Some(truncate_chars(&stripped, 70));
            }
            if title.is_none() && !is_trivial_title(&stripped) {
                title = Some(truncate_chars(&stripped, 70));
                break;
            }
        }
    }
    (title, fallback)
}

fn row_title(con: &Connection, sid: &str, stored: Option<&str>) -> String {
    if let Some(title) = as_title_str(stored) {
        if !title.is_empty() {
            return title;
        }
    }
    let (genuine, fallback) = first_prompt_in_con(con, sid);
    title_or_placeholder(genuine, fallback)
}

pub fn light_records(paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
    let mut by_id: HashMap<String, LightRecord> = HashMap::new();
    let sql = "SELECT id, directory, title, time_created, time_updated, parent_id FROM session";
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
            if parent.as_deref().is_some_and(|s| !s.is_empty()) && !show_all {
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
            let mut rec = LightRecord::new("zcode", sid.clone(), ts);
            rec.cwd = dir_raw.filter(|s| !s.is_empty());
            rec.title = Some(row_title(&con, &sid, title_raw.as_deref()));
            rec.started = Some(created);
            rec.extra_home = extra_home.clone();
            by_id.insert(sid, rec);
        }
    }
    by_id.into_values().collect()
}

pub fn resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let mut matches: Vec<String> = light_records(paths, true)
        .into_iter()
        .filter(|r| r.id.starts_with(prefix))
        .map(|r| r.id)
        .collect();
    matches.sort();
    matches.dedup();
    matches
}

pub fn session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        if let Ok(dir) = con.query_row(
            "SELECT directory FROM session WHERE id = ?",
            params![sid],
            |row| row.get::<_, Option<String>>(0),
        ) {
            return dir.filter(|s| !s.is_empty());
        }
    }
    None
}

pub fn has_custom_title(paths: &StorePaths, sid: &str) -> bool {
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        let Ok(mut stmt) = con.prepare("SELECT title_source FROM session WHERE id = ?") else {
            continue;
        };
        let Ok(rows) = stmt.query_map(params![sid], |row| row.get::<_, Option<String>>(0)) else {
            continue;
        };
        for src in rows.flatten().flatten() {
            if src == "custom" {
                return true;
            }
        }
    }
    false
}

pub fn session_turns(paths: &StorePaths, sid: &str) -> Option<usize> {
    let mut turns = 0usize;
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        if let Ok(mut stmt) =
            con.prepare("SELECT json_extract(data, '$.role') FROM message WHERE session_id = ?")
        {
            if let Ok(rows) = stmt.query_map(params![sid], |row| row.get::<_, Option<String>>(0)) {
                for role in rows.flatten().flatten() {
                    if role == "user" {
                        turns += 1;
                    }
                }
                continue;
            }
        }
        for (role, _) in iter_messages_in_con(&con, sid) {
            if role.as_deref() == Some("user") {
                turns += 1;
            }
        }
    }
    (turns > 0).then_some(turns)
}

pub fn handoff_messages(paths: &StorePaths, sid: &str) -> Vec<(String, String)> {
    let mut messages = Vec::new();
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        for (role, mid) in iter_messages_in_con(&con, sid) {
            let Some(role) = role.filter(|r| r == "user" || r == "assistant") else {
                continue;
            };
            let mut texts = Vec::new();
            for part in message_parts_in_con(&con, &mid) {
                let text = part_text(&part);
                if !text.trim().is_empty() {
                    texts.push(text.to_string());
                }
            }
            if !texts.is_empty() {
                messages.push((role, texts.join("\n\n")));
            }
        }
    }
    messages
}

pub fn all_texts(paths: &StorePaths, sid: &str, with_tool_output: bool) -> Vec<String> {
    let mut texts = Vec::new();
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        for (_role, mid) in iter_messages_in_con(&con, sid) {
            for part in message_parts_in_con(&con, &mid) {
                match part.get("type").and_then(|v| v.as_str()) {
                    Some("text") => {
                        let t = part_text(&part);
                        if !t.trim().is_empty() {
                            texts.push(t.to_string());
                        }
                    }
                    Some("tool") => {
                        let t = tool_part_text(&part);
                        if !t.is_empty() {
                            texts.push(t);
                        }
                        if with_tool_output {
                            if let Some(out) = dict_field(&part, "state")
                                .and_then(|s| s.get("output"))
                                .and_then(|v| v.as_str())
                            {
                                if !out.trim().is_empty() {
                                    texts.push(out.to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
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
            "SELECT m.data, p.data FROM part p JOIN message m ON p.message_id = m.id WHERE p.session_id = ? ORDER BY m.sequence DESC, p.sequence DESC LIMIT 40",
        ) else {
            continue;
        };
        let Ok(mut rows) = stmt.query(params![sid]) else {
            continue;
        };
        while let Ok(Some(row)) = rows.next() {
            let mraw: Option<String> = row.get(0).ok().flatten();
            let praw: Option<String> = row.get(1).ok().flatten();
            let role = parse_json(mraw.as_deref())
                .get("role")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            if !matches!(role.as_deref(), Some("user" | "assistant")) {
                continue;
            }
            let pjson = parse_json(praw.as_deref());
            let text = part_text(&pjson);
            if text.trim().is_empty() {
                continue;
            }
            if is_image_only(text) || is_injected_or_pasted(text) {
                continue;
            }
            return Some(text.to_string());
        }
    }
    None
}

pub fn first_user_text(paths: &StorePaths, sid: &str) -> String {
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        for (role, mid) in iter_messages_in_con(&con, sid) {
            if role.as_deref() != Some("user") {
                continue;
            }
            for part in message_parts_in_con(&con, &mid) {
                let text = part_text(&part);
                if !text.trim().is_empty() {
                    return text.to_string();
                }
            }
        }
    }
    String::new()
}

pub fn record_by_id(paths: &StorePaths, sid: &str) -> Option<LightRecord> {
    light_records(paths, true).into_iter().find(|r| r.id == sid)
}

pub fn newest_session_since(paths: &StorePaths, started: f64, cwd: &Path) -> Option<String> {
    let mut by_best: Option<(f64, String)> = None;
    let cwd_real = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    for rec in light_records(paths, true) {
        let Some(ref rcwd) = rec.cwd else {
            continue;
        };
        let r_real = std::fs::canonicalize(rcwd).unwrap_or_else(|_| PathBuf::from(rcwd));
        if r_real != cwd_real {
            continue;
        }
        let ts = rec.started.unwrap_or(0.0);
        if ts < started - 2.0 {
            continue;
        }
        if by_best.as_ref().is_none_or(|(best_ts, _)| ts >= *best_ts) {
            by_best = Some((ts, rec.id));
        }
    }
    by_best.map(|(_, id)| id)
}
