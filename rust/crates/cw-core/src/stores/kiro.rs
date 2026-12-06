use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::common::{
    dict_field, flatten_whitespace, join_with_fair_budget, parse_iso_ts, read_json, read_jsonl,
    sample_stride, truncate_chars, StorePaths,
};
use crate::model::LightRecord;

const KIRO_PLACEHOLDER_TITLES: &[&str] = &["new session", "new kiro session"];
const KIRO_TITLE_CHARS: usize = 70;

fn session_dirs(paths: &StorePaths) -> Vec<PathBuf> {
    let sessions_dir = paths.kiro_home.join("sessions");
    if !sessions_dir.is_dir() {
        return Vec::new();
    }
    let Ok(ws_entries) = fs::read_dir(&sessions_dir) else {
        return Vec::new();
    };
    let mut ws_dirs: Vec<PathBuf> = ws_entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    ws_dirs.sort();

    let mut dirs = Vec::new();
    for wsdir in ws_dirs {
        let Ok(sess_entries) = fs::read_dir(&wsdir) else {
            continue;
        };
        let mut sdirs: Vec<PathBuf> = sess_entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let p = e.path();
                (name.starts_with("sess_") && p.is_dir()).then_some(p)
            })
            .collect();
        sdirs.sort();
        dirs.extend(sdirs);
    }
    dirs
}

fn meta_of(sdir: &Path) -> Option<Value> {
    let val = read_json(&sdir.join("session.json"))?;
    val.is_object().then_some(val)
}

fn turns(sdir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for d in read_jsonl(&sdir.join("messages.jsonl")) {
        let Some(payload) = dict_field(&d, "payload") else {
            continue;
        };
        let Some(role) = payload.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        if role != "user" && role != "assistant" {
            continue;
        }
        let Some(text) = payload.get("content").and_then(|v| v.as_str()) else {
            continue;
        };
        if !text.trim().is_empty() {
            out.push((role.to_string(), text.to_string()));
        }
    }
    out
}

fn first_user_text(sdir: &Path) -> Option<String> {
    turns(sdir)
        .into_iter()
        .find(|(role, _)| role == "user")
        .map(|(_, text)| text)
}

fn cwd_of(meta: &Value) -> Option<String> {
    meta.get("workspacePaths")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

pub fn stored_title(sdir: &Path) -> Option<String> {
    let meta = meta_of(sdir)?;
    let title = meta.get("title").and_then(|v| v.as_str())?;
    let trimmed = title.trim();
    if trimmed.is_empty()
        || KIRO_PLACEHOLDER_TITLES.contains(&trimmed.to_ascii_lowercase().as_str())
    {
        return None;
    }
    Some(trimmed.to_string())
}

pub fn title(sdir: &Path) -> Option<String> {
    if let Some(s) = stored_title(sdir) {
        return Some(s);
    }
    let first = first_user_text(sdir)?;
    Some(truncate_chars(
        &flatten_whitespace(&first),
        KIRO_TITLE_CHARS,
    ))
}

pub fn light_records(paths: &StorePaths) -> Vec<LightRecord> {
    let mut records = Vec::new();
    for sdir in session_dirs(paths) {
        let Some(meta) = meta_of(&sdir) else {
            continue;
        };
        if first_user_text(&sdir).is_none() {
            continue;
        }
        let sid = meta
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                sdir.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string()
            });
        let ts = meta
            .get("lastModifiedAt")
            .or_else(|| meta.get("createdAt"))
            .and_then(|v| v.as_str())
            .and_then(parse_iso_ts)
            .unwrap_or(0.0);
        let started = meta
            .get("createdAt")
            .and_then(|v| v.as_str())
            .and_then(parse_iso_ts);

        let mut rec = LightRecord::new("kiro", sid, ts);
        rec.started = started;
        rec.cwd = cwd_of(&meta);
        rec.path = Some(sdir);
        records.push(rec);
    }
    records
}

pub fn session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    for sdir in session_dirs(paths) {
        let Some(meta) = meta_of(&sdir) else {
            continue;
        };
        let id = meta
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| sdir.file_name().and_then(|n| n.to_str()).unwrap_or(""));
        if id == sid {
            return cwd_of(&meta);
        }
    }
    None
}

pub fn resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for sdir in session_dirs(paths) {
        if let Some(meta) = meta_of(&sdir) {
            if let Some(id) = meta.get("id").and_then(|v| v.as_str()) {
                if !id.is_empty() {
                    ids.push(id.to_string());
                }
            }
        }
    }
    let mut matches: Vec<String> = ids
        .iter()
        .filter(|id| id.starts_with(prefix))
        .cloned()
        .collect();
    if matches.is_empty() && !prefix.starts_with("sess_") {
        let alt = format!("sess_{prefix}");
        matches = ids.into_iter().filter(|id| id.starts_with(&alt)).collect();
    }
    matches.sort();
    matches.dedup();
    matches
}

pub fn turn_count(sdir: &Path) -> Option<usize> {
    let count = turns(sdir)
        .into_iter()
        .filter(|(role, _)| role == "user")
        .count();
    (count > 0).then_some(count)
}

pub fn last_message(sdir: &Path) -> Option<String> {
    turns(sdir).into_iter().last().map(|(_, text)| text)
}

pub fn handoff_messages(sdir: &Path) -> Vec<(String, String)> {
    turns(sdir)
}

pub fn snippet(sdir: &Path, max_messages: usize, max_chars: usize) -> String {
    let texts: Vec<String> = turns(sdir).into_iter().map(|(_, text)| text).collect();
    let sampled = sample_stride(&texts, max_messages);
    join_with_fair_budget(&sampled, max_chars)
}
