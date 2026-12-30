use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rusqlite::{params, types::ValueRef, Connection, OpenFlags};
use serde_json::Value;

use crate::common::{
    as_title_str, flatten_whitespace, is_image_only, is_injected_or_pasted, is_trivial_title,
    join_with_fair_budget, list_field, parse_iso_ts, read_json, read_jsonl, sample_stride,
    title_or_placeholder, truncate_chars, StorePaths, AGY_APPROVAL_SESSION_TITLE,
    JUDGE_SESSION_TITLE,
};
use crate::model::LightRecord;

fn all_bases(paths: &StorePaths) -> Vec<(PathBuf, Option<String>)> {
    let mut bases = vec![
        (paths.agy_dir.clone(), None),
        (paths.agy_cli_dir.clone(), None),
        (paths.agy_acp_dir.clone(), None),
    ];
    for home in &paths.extra_homes {
        let extra = Some(home.to_string_lossy().into_owned());
        for subdir in ["antigravity", "antigravity-cli", "antigravity-acp"] {
            bases.push((home.join(".gemini").join(subdir), extra.clone()));
        }
    }
    bases
}

fn acp_bases(paths: &StorePaths) -> Vec<(PathBuf, Option<String>)> {
    let mut bases = vec![(paths.agy_acp_dir.clone(), None)];
    for home in &paths.extra_homes {
        bases.push((
            home.join(".gemini").join("antigravity-acp"),
            Some(home.to_string_lossy().into_owned()),
        ));
    }
    bases
}

fn all_dbs(paths: &StorePaths) -> Vec<(PathBuf, Option<String>)> {
    all_bases(paths)
        .into_iter()
        .map(|(base, extra)| (base.join("conversation_summaries.db"), extra))
        .collect()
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

/// Go writes its zero time (year 1) for summaries the runtime never filled in.
/// That parses to a large negative epoch; every unset or pre-epoch stamp reads
/// as 0.0 ("?"), not a huge month count.
fn positive_ts(ts: f64) -> f64 {
    if ts > 0.0 {
        ts.trunc()
    } else {
        0.0
    }
}

fn epoch_secs(value: f64) -> f64 {
    positive_ts(if value > 1e12 { value / 1000.0 } else { value })
}

fn parse_ts_str(raw: &str) -> f64 {
    let text = raw.trim();
    if text.is_empty() {
        return 0.0;
    }
    if let Some(ts) = parse_iso_ts(text) {
        return positive_ts(ts);
    }
    if let Ok(num) = text.parse::<f64>() {
        return epoch_secs(num);
    }
    0.0
}

fn ts_from_ref(val: ValueRef<'_>) -> f64 {
    match val {
        ValueRef::Null => 0.0,
        ValueRef::Integer(i) => epoch_secs(i as f64),
        ValueRef::Real(f) => epoch_secs(f),
        ValueRef::Text(bytes) => {
            let s = String::from_utf8_lossy(bytes);
            parse_ts_str(&s)
        }
        _ => 0.0,
    }
}

/// An agy summary row the runtime created but never filled in: zero time, no
/// title or preview, and no transcript on disk. Default listings skip it.
fn is_placeholder_row(
    paths: &StorePaths,
    sid: &str,
    ts: f64,
    stored_title: Option<&str>,
    preview: Option<&str>,
) -> bool {
    ts == 0.0
        && stored_title.is_none_or(|s| s.trim().is_empty())
        && preview.is_none_or(|s| s.trim().is_empty())
        && transcript_path(paths, sid).is_none()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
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

/// Turns a `file://` URI or a plain path into an OS path, like Python's `_decode_uri`: drive
/// paths (`c:/x`) always get Windows separators and `ntpath.normpath`, other paths are
/// normalised the same way only on Windows.
fn decode_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = if let Some(rest) = trimmed.strip_prefix("file://") {
        // urlparse drops the query and the fragment.
        let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
        let raw_path = if rest.starts_with('/') {
            rest
        } else {
            match rest.find('/') {
                Some(idx) => &rest[idx..],
                None => "",
            }
        };
        let mut decoded = percent_decode(raw_path);
        let b = decoded.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            decoded = decoded[1..].to_string();
        }
        decoded
    } else {
        trimmed.to_string()
    };

    if path.is_empty() {
        return None;
    }
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Some(nt_normpath(&path));
    }
    if cfg!(windows) {
        Some(nt_normpath(&path))
    } else {
        Some(path)
    }
}

/// Python's `ntpath.normpath`: `/` becomes `\`, repeated separators and `.` go, `..` removes
/// the component before it (and is dropped at the root).
fn nt_normpath(path: &str) -> String {
    let path = path.replace('/', "\\");
    let (drive, rest) = if path.len() >= 2 && path.as_bytes()[1] == b':' {
        path.split_at(2)
    } else if let Some(unc) = path.strip_prefix("\\\\").filter(|p| !p.starts_with('\\')) {
        // \\server\share is the drive of a UNC path.
        let end = match unc.find('\\') {
            Some(i) => unc[i + 1..].find('\\').map_or(path.len(), |j| 2 + i + 1 + j),
            None => path.len(),
        };
        path.split_at(end)
    } else {
        ("", path.as_str())
    };
    let root = if rest.starts_with('\\') { "\\" } else { "" };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('\\') {
        match part {
            "" | "." => {}
            ".." => match parts.last() {
                Some(&last) if last != ".." => {
                    parts.pop();
                }
                _ if !root.is_empty() => {}
                _ => parts.push(".."),
            },
            _ => parts.push(part),
        }
    }
    let out = format!("{drive}{root}{}", parts.join("\\"));
    if out.is_empty() {
        ".".to_string()
    } else {
        out
    }
}

fn workspace_cwd(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with('[') {
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text) {
            for item in items {
                if let Some(s) = item.as_str() {
                    if let Some(decoded) = decode_uri(s) {
                        return Some(decoded);
                    }
                }
            }
        }
        return None;
    }
    for part in text.lines() {
        if let Some(decoded) = decode_uri(part) {
            return Some(decoded);
        }
    }
    None
}

pub fn transcript_path(paths: &StorePaths, sid: &str) -> Option<PathBuf> {
    if sid.is_empty() {
        return None;
    }
    for (base, _) in all_bases(paths) {
        let p = base
            .join("brain")
            .join(sid)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn clean_user_text(raw: &str) -> String {
    if let Some(start) = raw.find("<USER_REQUEST>") {
        let after = &raw[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim().to_string();
        }
    }
    let mut cleaned = raw.to_string();
    for tag in ["ADDITIONAL_METADATA", "USER_SETTINGS_CHANGE"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        while let Some(start) = cleaned.find(&open) {
            let Some(rel_end) = cleaned[start + open.len()..].find(&close) else {
                break;
            };
            let end = start + open.len() + rel_end + close.len();
            let before = cleaned[..start].trim_end();
            let after = cleaned[end..].trim_start();
            cleaned = if before.is_empty() {
                after.to_string()
            } else if after.is_empty() {
                before.to_string()
            } else {
                format!("{before} {after}")
            };
        }
    }
    cleaned.trim().to_string()
}

fn iter_transcript_steps(paths: &StorePaths, sid: &str) -> Vec<(String, String, Value)> {
    let Some(path) = transcript_path(paths, sid) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in read_jsonl(&path) {
        match d.get("type").and_then(|v| v.as_str()) {
            Some("USER_INPUT") => {
                let raw = d.get("content").and_then(|v| v.as_str()).unwrap_or("");
                out.push(("user".to_string(), clean_user_text(raw), d));
            }
            Some("PLANNER_RESPONSE") => {
                let text = d.get("content").and_then(|v| v.as_str()).unwrap_or("");
                out.push(("assistant".to_string(), text.to_string(), d));
            }
            _ => {}
        }
    }
    out
}

fn iter_transcript(paths: &StorePaths, sid: &str) -> Vec<(String, String)> {
    iter_transcript_steps(paths, sid)
        .into_iter()
        .map(|(role, text, _)| (role, text))
        .collect()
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

fn tool_call_text(call: &Value) -> String {
    if !call.is_object() {
        return String::new();
    }
    let name = call.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let args = call
        .get("arguments")
        .filter(|v| !is_python_falsy(v))
        .or_else(|| call.get("args"));
    if let Some(map) = args.and_then(|v| v.as_object()) {
        let cmd_val = map
            .get("CommandLine")
            .filter(|v| !is_python_falsy(v))
            .or_else(|| map.get("command").filter(|v| !is_python_falsy(v)))
            .or_else(|| map.get("cmd"));
        if let Some(cmd) = cmd_val.and_then(|v| v.as_str()) {
            if !cmd.trim().is_empty() {
                return cmd.trim().to_string();
            }
        }
    }
    if args.is_none_or(is_python_falsy) {
        return name.to_string();
    }
    let body = match args {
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

fn is_approval_prompt(text: &str) -> bool {
    let trimmed = text.trim_start();
    if !trimmed.starts_with("Operation: ") {
        return false;
    }
    let needle = "<untrusted_data_";
    let mut rest = trimmed;
    while let Some(idx) = rest.find(needle) {
        let after = &rest[idx + needle.len()..];
        let hex_len = after
            .bytes()
            .take_while(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            .count();
        if hex_len > 0 {
            let next = after.as_bytes().get(hex_len).copied();
            if next.is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_')) {
                return true;
            }
        }
        rest = after;
    }
    false
}

fn first_prompt(
    paths: &StorePaths,
    sid: &str,
    preview: Option<&str>,
) -> (Option<String>, Option<String>) {
    let mut fallback: Option<String> = None;
    for (role, text) in iter_transcript(paths, sid) {
        if role != "user" {
            continue;
        }
        if text.trim().is_empty() {
            continue;
        }
        if fallback.is_none() && is_approval_prompt(&text) {
            let label = AGY_APPROVAL_SESSION_TITLE.to_string();
            return (Some(label.clone()), Some(label));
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
    if fallback.is_none() {
        if let Some(prev) = preview {
            if !prev.trim().is_empty() {
                let cleaned = clean_user_text(prev);
                if is_approval_prompt(&cleaned) {
                    let label = AGY_APPROVAL_SESSION_TITLE.to_string();
                    return (Some(label.clone()), Some(label));
                }
                let stripped = flatten_whitespace(&cleaned);
                if !stripped.is_empty() {
                    let fb = truncate_chars(&stripped, 70);
                    if !is_trivial_title(&stripped) {
                        return (Some(fb.clone()), Some(fb));
                    }
                    return (None, Some(fb));
                }
            }
        }
    }
    (None, fallback)
}

fn read_custom_titles(paths: &StorePaths) -> HashMap<String, String> {
    let Some(Value::Object(map)) = read_json(&paths.agy_titles_file) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            if !s.trim().is_empty() {
                out.insert(k, s.to_string());
            }
        }
    }
    out
}

pub fn has_custom_title(paths: &StorePaths, sid: &str) -> bool {
    !sid.is_empty() && read_custom_titles(paths).contains_key(sid)
}

fn is_judge_cwd(cwd: Option<&str>) -> bool {
    let Some(cwd) = cwd.filter(|s| !s.is_empty()) else {
        return false;
    };
    let trimmed = cwd.trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    base.starts_with("cw-judge-")
}

fn row_title(
    paths: &StorePaths,
    sid: &str,
    stored: Option<&str>,
    preview: Option<&str>,
    custom_titles: &HashMap<String, String>,
    cwd: Option<&str>,
) -> String {
    if let Some(custom) = custom_titles.get(sid) {
        return custom.clone();
    }
    if is_judge_cwd(cwd) {
        return JUDGE_SESSION_TITLE.to_string();
    }
    if let Some(t) = as_title_str(stored) {
        if !t.is_empty() {
            return t;
        }
    }
    let (genuine, fallback) = first_prompt(paths, sid, preview);
    title_or_placeholder(genuine, fallback)
}

fn deleted_agy_ids(paths: &StorePaths) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(entries) = fs::read_dir(&paths.deleted_dir) else {
        return ids;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with("agy-") {
            continue;
        }
        if let Some(manifest) = read_json(&entry.path().join("manifest.json")) {
            if manifest.get("tool").and_then(|v| v.as_str()) == Some("agy") {
                if let Some(sid) = manifest.get("id").and_then(|v| v.as_str()) {
                    if !sid.is_empty() {
                        ids.insert(sid.to_string());
                    }
                }
            }
        }
    }
    ids
}

pub fn has_local_files(paths: &StorePaths, sid: &str, extra_home: Option<&str>) -> bool {
    let bases: Vec<PathBuf> = if let Some(eh) = extra_home {
        ["antigravity", "antigravity-cli", "antigravity-acp"]
            .into_iter()
            .map(|sub| Path::new(eh).join(".gemini").join(sub))
            .collect()
    } else {
        vec![
            paths.agy_dir.clone(),
            paths.agy_cli_dir.clone(),
            paths.agy_acp_dir.clone(),
        ]
    };
    bases.into_iter().any(|base| {
        base.join("brain").join(sid).exists()
            || base
                .join("conversations")
                .join(format!("{sid}.db"))
                .exists()
            || base
                .join("conversations")
                .join(format!("{sid}.meta"))
                .exists()
            || base
                .join("annotations")
                .join(format!("{sid}.pbtxt"))
                .exists()
    })
}

fn acp_session_ids(acp_dir: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    let brain_dir = acp_dir.join("brain");
    if let Ok(entries) = fs::read_dir(&brain_dir) {
        for entry in entries.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                if !name.is_empty() && !name.starts_with('.') && entry.path().is_dir() {
                    ids.insert(name);
                }
            }
        }
    }
    let conv_dir = acp_dir.join("conversations");
    if let Ok(entries) = fs::read_dir(&conv_dir) {
        for entry in entries.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                for ext in [".meta", ".db"] {
                    if let Some(sid) = name.strip_suffix(ext) {
                        if !sid.is_empty() {
                            ids.insert(sid.to_string());
                        }
                    }
                }
            }
        }
    }
    ids
}

fn acp_meta_cwd(acp_dir: &Path, sid: &str) -> Option<String> {
    let meta = read_json(&acp_dir.join("conversations").join(format!("{sid}.meta")))?;
    for key in ["cwd", "allowed_tools_workspace"] {
        if let Some(val) = meta.get(key).and_then(|v| v.as_str()) {
            if let Some(decoded) = decode_uri(val) {
                return Some(decoded);
            }
        }
    }
    None
}

fn acp_transcript_ts(path: &Path) -> f64 {
    let mut last_ts = 0.0f64;
    for d in read_jsonl(path) {
        let ts = match d.get("created_at") {
            Some(Value::String(s)) => parse_ts_str(s),
            Some(Value::Number(n)) => {
                let f = n.as_f64().unwrap_or(0.0);
                if f > 1e12 {
                    (f / 1000.0).trunc()
                } else {
                    f.trunc()
                }
            }
            _ => 0.0,
        };
        if ts > last_ts {
            last_ts = ts;
        }
    }
    if last_ts > 0.0 {
        return last_ts;
    }
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as f64)
        .unwrap_or(0.0)
}

fn merge_acp_records(
    paths: &StorePaths,
    by_id: &mut HashMap<String, LightRecord>,
    deleted_ids: &HashSet<String>,
    custom_titles: &HashMap<String, String>,
) {
    for (acp_dir, extra_home) in acp_bases(paths) {
        for sid in acp_session_ids(&acp_dir) {
            if deleted_ids.contains(&sid) && !has_local_files(paths, &sid, extra_home.as_deref()) {
                continue;
            }
            let tpath = acp_dir
                .join("brain")
                .join(&sid)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if !tpath.is_file() {
                continue;
            }
            let ts = acp_transcript_ts(&tpath);
            if let Some(prev) = by_id.get(&sid) {
                if extra_home.is_some() && prev.extra_home.is_none() {
                    continue;
                }
                if prev.ts >= ts {
                    continue;
                }
            }
            let cwd = acp_meta_cwd(&acp_dir, &sid);
            let title = row_title(paths, &sid, None, None, custom_titles, cwd.as_deref());
            let mut rec = LightRecord::new("agy", sid.clone(), ts);
            rec.path = Some(tpath);
            rec.cwd = cwd;
            rec.title = Some(title);
            rec.extra_home = extra_home.clone();
            by_id.insert(sid, rec);
        }
    }
}

pub fn light_records(paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
    let custom_titles = read_custom_titles(paths);
    let deleted_ids = deleted_agy_ids(paths);
    let mut by_id: HashMap<String, LightRecord> = HashMap::new();
    let sql = "SELECT conversation_id, title, preview, last_modified_time, workspace_uris, parent_conversation_id, nesting_depth FROM conversation_summaries";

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
            let parent_id: Option<String> = row.get(5).ok().flatten();
            let depth: i64 = row.get::<_, Option<i64>>(6).ok().flatten().unwrap_or(0);
            if !show_all && (parent_id.as_deref().is_some_and(|s| !s.is_empty()) || depth > 0) {
                continue;
            }
            if deleted_ids.contains(&sid) && !has_local_files(paths, &sid, extra_home.as_deref()) {
                continue;
            }
            let ts = row.get_ref(3).map(ts_from_ref).unwrap_or(0.0);
            let stored_title: Option<String> = row.get(1).ok().flatten();
            let preview: Option<String> = row.get(2).ok().flatten();
            if !show_all
                && is_placeholder_row(
                    paths,
                    &sid,
                    ts,
                    stored_title.as_deref(),
                    preview.as_deref(),
                )
            {
                continue;
            }
            if let Some(prev) = by_id.get(&sid) {
                if extra_home.is_some() && prev.extra_home.is_none() {
                    continue;
                }
                if prev.ts >= ts {
                    continue;
                }
            }
            let ws_uris: Option<String> = row.get(4).ok().flatten();
            let cwd = workspace_cwd(ws_uris.as_deref());
            let title = row_title(
                paths,
                &sid,
                stored_title.as_deref(),
                preview.as_deref(),
                &custom_titles,
                cwd.as_deref(),
            );
            let mut rec = LightRecord::new("agy", sid.clone(), ts);
            rec.path = transcript_path(paths, &sid);
            rec.cwd = cwd;
            rec.title = Some(title);
            rec.extra_home = extra_home.clone();
            by_id.insert(sid, rec);
        }
    }

    merge_acp_records(paths, &mut by_id, &deleted_ids, &custom_titles);
    by_id.into_values().collect()
}

pub fn resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let deleted_ids = deleted_agy_ids(paths);
    let mut ids = Vec::new();
    for (db, extra_home) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        let Ok(mut stmt) = con.prepare("SELECT conversation_id FROM conversation_summaries") else {
            continue;
        };
        let Ok(rows) = stmt.query_map([], |row| row.get::<_, Option<String>>(0)) else {
            continue;
        };
        for sid in rows.flatten().flatten() {
            if !sid.starts_with(prefix) {
                continue;
            }
            if deleted_ids.contains(&sid) && !has_local_files(paths, &sid, extra_home.as_deref()) {
                continue;
            }
            ids.push(sid);
        }
    }
    for (acp_dir, extra_home) in acp_bases(paths) {
        for sid in acp_session_ids(&acp_dir) {
            if !sid.starts_with(prefix) {
                continue;
            }
            if deleted_ids.contains(&sid) && !has_local_files(paths, &sid, extra_home.as_deref()) {
                continue;
            }
            let tpath = acp_dir
                .join("brain")
                .join(&sid)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if tpath.is_file() {
                ids.push(sid);
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

pub fn session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        if let Ok(raw) = con.query_row(
            "SELECT workspace_uris FROM conversation_summaries WHERE conversation_id = ?",
            params![sid],
            |row| row.get::<_, Option<String>>(0),
        ) {
            return workspace_cwd(raw.as_deref());
        }
    }
    for (acp_dir, _) in acp_bases(paths) {
        if let Some(cwd) = acp_meta_cwd(&acp_dir, sid) {
            return Some(cwd);
        }
    }
    None
}

pub fn is_cli_session(paths: &StorePaths, sid: &str) -> bool {
    if sid.is_empty() {
        return false;
    }
    let conv_dir = paths.agy_cli_dir.join("conversations");
    conv_dir.join(format!("{sid}.db")).is_file() || conv_dir.join(format!("{sid}.pb")).is_file()
}

pub fn session_turns(paths: &StorePaths, sid: &str) -> Option<usize> {
    if transcript_path(paths, sid).is_some() {
        let turns = iter_transcript(paths, sid)
            .into_iter()
            .filter(|(role, text)| role == "user" && !text.trim().is_empty())
            .count();
        return (turns > 0).then_some(turns);
    }
    for (db, _) in all_dbs(paths) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        if let Ok(Some(count)) = con.query_row(
            "SELECT step_count FROM conversation_summaries WHERE conversation_id = ?",
            params![sid],
            |row| row.get::<_, Option<i64>>(0),
        ) {
            if count > 0 {
                return Some(count as usize);
            }
        }
    }
    None
}

pub fn handoff_messages(paths: &StorePaths, sid: &str) -> Vec<(String, String)> {
    iter_transcript(paths, sid)
        .into_iter()
        .filter(|(_, text)| !text.trim().is_empty())
        .collect()
}

pub fn all_texts(paths: &StorePaths, sid: &str, with_tool_output: bool) -> Vec<String> {
    let mut texts = Vec::new();
    for (role, text, d) in iter_transcript_steps(paths, sid) {
        if role == "user" {
            if !text.trim().is_empty() {
                texts.push(text);
            }
            continue;
        }
        if !text.trim().is_empty() {
            texts.push(text);
        }
        if let Some(thinking) = d.get("thinking").and_then(|v| v.as_str()) {
            if !thinking.trim().is_empty() {
                texts.push(truncate_chars(thinking, 400));
            }
        }
        for call in list_field(&d, "tool_calls") {
            let call_text = tool_call_text(call);
            if !call_text.is_empty() {
                texts.push(call_text);
            }
        }
    }
    if texts.is_empty() && with_tool_output {
        for (db, _) in all_dbs(paths) {
            let Some(con) = open_ro(&db) else {
                continue;
            };
            let Ok(mut stmt) = con.prepare(
                "SELECT title, preview FROM conversation_summaries WHERE conversation_id = ?",
            ) else {
                continue;
            };
            let Ok(rows) = stmt.query_map(params![sid], |row| {
                let title: Option<String> = row.get(0).ok().flatten();
                let preview: Option<String> = row.get(1).ok().flatten();
                Ok((title, preview))
            }) else {
                continue;
            };
            for (title, preview) in rows.flatten() {
                for val in [title, preview].into_iter().flatten() {
                    if !val.trim().is_empty() {
                        texts.push(val);
                    }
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
    let mut last = None;
    for (_, text) in iter_transcript(paths, sid) {
        if text.trim().is_empty() {
            continue;
        }
        if is_image_only(&text) || is_injected_or_pasted(&text) {
            continue;
        }
        last = Some(text);
    }
    last
}

pub fn first_user_text(paths: &StorePaths, sid: &str) -> String {
    for (role, text) in iter_transcript(paths, sid) {
        if role == "user" && !text.trim().is_empty() {
            return text;
        }
    }
    String::new()
}

pub fn record_by_id(paths: &StorePaths, sid: &str) -> Option<LightRecord> {
    light_records(paths, true).into_iter().find(|r| r.id == sid)
}

fn write_custom_titles(paths: &StorePaths, mapping: &HashMap<String, String>) {
    let Some(parent) = paths.agy_titles_file.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp = paths
        .agy_titles_file
        .with_file_name(format!("titles.{}.tmp", std::process::id()));
    let Ok(bytes) = serde_json::to_vec_pretty(mapping) else {
        return;
    };
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(&tmp, &paths.agy_titles_file);
    } else {
        let _ = fs::remove_file(&tmp);
    }
}

pub fn set_custom_title(paths: &StorePaths, sid: &str, title: &str) {
    let mut mapping = read_custom_titles(paths);
    mapping.insert(sid.to_string(), title.to_string());
    write_custom_titles(paths, &mapping);
}

pub fn clear_custom_title(paths: &StorePaths, sid: &str) {
    let mut mapping = read_custom_titles(paths);
    if mapping.remove(sid).is_some() {
        write_custom_titles(paths, &mapping);
    }
}

pub fn agy_schema(paths: &StorePaths) -> Option<&'static str> {
    let db = paths.agy_dir.join("conversation_summaries.db");
    let con = open_ro(&db)?;
    let mut stmt = con
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .ok()?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .ok()?;
    for name in rows.flatten() {
        if name == "conversation_summaries" {
            return Some("v1");
        }
    }
    Some("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_uri_gives_normalised_os_paths() {
        // Expected values are what Python's `agy._decode_uri` returned.
        let cases = [
            ("file:///c%3A/Users/huntl/work/crossweave", r"c:\Users\huntl\work\crossweave"),
            ("D:/proj//x/../y", r"D:\proj\y"),
            (r"d:\a\\b\..\c", r"d:\a\c"),
            ("c:/", r"c:\"),
            ("D:", "D:"),
            ("file:///D:/a/b/?q=1#frag", r"D:\a\b"),
            ("D:/../x", r"D:\x"),
            ("C:/a/./b/", r"C:\a\b"),
        ];
        for (uri, want) in cases {
            assert_eq!(decode_uri(uri).as_deref(), Some(want), "{uri}");
        }
        assert_eq!(decode_uri("  "), None);
        assert_eq!(decode_uri("file://"), None);
    }

    #[test]
    fn decode_uri_keeps_posix_paths_off_windows() {
        let plain = decode_uri("file:///tmp/my%20dir/");
        let unc = decode_uri("file://server/share/dir");
        let home = decode_uri("/home/hunt/work/crossweave");
        if cfg!(windows) {
            assert_eq!(plain.as_deref(), Some(r"\tmp\my dir"));
            assert_eq!(unc.as_deref(), Some(r"\share\dir"));
            assert_eq!(home.as_deref(), Some(r"\home\hunt\work\crossweave"));
        } else {
            assert_eq!(plain.as_deref(), Some("/tmp/my dir/"));
            assert_eq!(unc.as_deref(), Some("/share/dir"));
            assert_eq!(home.as_deref(), Some("/home/hunt/work/crossweave"));
        }
    }

    #[test]
    fn nt_normpath_matches_ntpath() {
        let cases = [
            (r"\\srv\share\a\..\b", r"\\srv\share\b"),
            ("a/../../b", r"..\b"),
            ("/a/../..", r"\"),
            (r"\\srv", r"\\srv"),
            (".", "."),
            ("", "."),
        ];
        for (path, want) in cases {
            assert_eq!(nt_normpath(path), want, "{path}");
        }
    }

    #[test]
    fn workspace_cwd_reads_json_and_newline_lists() {
        let json = r#"["", "file:///c%3A/Users/huntl/work/crossweave"]"#;
        assert_eq!(
            workspace_cwd(Some(json)).as_deref(),
            Some(r"c:\Users\huntl\work\crossweave")
        );
        assert_eq!(workspace_cwd(Some("[not json")), None);
        assert_eq!(workspace_cwd(Some("   ")), None);
        assert_eq!(workspace_cwd(None), None);
    }

    #[test]
    fn detects_agy_acp_approval_prompts() {
        assert!(is_approval_prompt(
            "Operation: Execute shell command\nCommand:\n<untrusted_data_20b72cab89c8e446 type=\"command\">\nls\n</untrusted_data_20b72cab89c8e446>"
        ));
        assert!(is_approval_prompt(
            "Operation: write file\nPath: /home/hunt/work/FactoryTestTool/app/build.gradle\nType: executable files\nDiff:\n<untrusted_data_cb50ec694f1a2d6b type=\"diff\">\n+mavenCentral()\n</untrusted_data_cb50ec694f1a2d6b>"
        ));
        assert!(!is_approval_prompt("Operation: explain this error"));
        assert!(!is_approval_prompt(
            "Please inspect <untrusted_data_20b72cab89c8e446>"
        ));
    }

    #[test]
    fn go_zero_time_and_negative_stamps_read_as_unknown() {
        assert_eq!(parse_ts_str("0001-01-01 00:00:00+00:00"), 0.0);
        assert_eq!(parse_ts_str("-1"), 0.0);
        assert!(parse_ts_str("2026-12-30 06:38:17.216397595+00:00") > 0.0);
        assert_eq!(crate::common::relative_time(0.0, 1_800_000_000.0), "?");
    }

    #[test]
    fn hides_empty_placeholder_summaries_from_default_listing() {
        let root = std::env::temp_dir().join(format!("cw_agy_placeholder_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let paths = StorePaths::for_home(&root);
        let agy_dir = root.join(".gemini").join("antigravity");
        fs::create_dir_all(&agy_dir).unwrap();
        let con = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
        con.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, \
             title TEXT, preview TEXT, last_modified_time TEXT, workspace_uris TEXT, \
             parent_conversation_id TEXT, nesting_depth INTEGER);",
        )
        .unwrap();
        let ws = format!(r#"["file://{}"]"#, root.display());
        con.execute(
            "INSERT INTO conversation_summaries VALUES \
             ('empty-placeholder', '', '', '0001-01-01 00:00:00+00:00', ?1, NULL, 0)",
            params![ws],
        )
        .unwrap();
        con.execute(
            "INSERT INTO conversation_summaries VALUES \
             ('real-session', 'Real work', '', '2026-12-30T00:00:00Z', ?1, NULL, 0)",
            params![ws],
        )
        .unwrap();
        drop(con);

        let visible = light_records(&paths, false);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "real-session");

        let all = light_records(&paths, true);
        assert_eq!(all.len(), 2);
        let placeholder = all.iter().find(|r| r.id == "empty-placeholder").unwrap();
        assert_eq!(placeholder.ts, 0.0);

        let _ = fs::remove_dir_all(&root);
    }
}
