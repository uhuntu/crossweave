use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::common::{
    all_text_blocks, block_text, dict_field, flatten_whitespace, for_each_line_lossy,
    is_image_only, is_injected_or_pasted, is_trivial_title, join_with_fair_budget, list_field,
    parse_iso_ts, read_json, read_jsonl, sample_stride, title_or_placeholder, truncate_chars,
    unwrap_openclaw_ctx, StorePaths, TITLE_SCAN_LINES,
};
use crate::model::LightRecord;

pub const KIMI_PLACEHOLDER_TITLES: &[&str] = &["new session", "[image]"];

pub fn kimi_index(kimi_home: &Path) -> Vec<Value> {
    read_jsonl(&kimi_home.join("session_index.jsonl"))
}

pub fn translate_kimi_dir(sdir: &str, kimi_home: &Path) -> PathBuf {
    if !sdir.is_empty() && Path::new(sdir).is_dir() {
        return PathBuf::from(sdir);
    }
    let norm = sdir.replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    let marker = "/.kimi-code/";
    if let Some(idx) = lower.find(marker) {
        let rel = norm[idx + marker.len()..].trim_start_matches('/');
        if !rel.is_empty() {
            let mut cand = kimi_home.to_path_buf();
            for part in rel.split('/') {
                if !part.is_empty() {
                    cand.push(part);
                }
            }
            if cand.is_dir() {
                return cand;
            }
        }
    }
    PathBuf::from(sdir)
}

pub fn parse_kimi_timestamp(value: Option<&Value>) -> f64 {
    let Some(val) = value else {
        return 0.0;
    };
    if val.is_null() || val.is_boolean() {
        return 0.0;
    }
    let mut number: Option<f64> = if let Some(n) = val.as_f64() {
        Some(n)
    } else if let Some(s) = val.as_str() {
        s.trim().parse::<f64>().ok()
    } else {
        None
    };

    if let Some(ref mut num) = number {
        if !num.is_finite() || *num == 0.0 {
            return 0.0;
        }
        if num.abs() < 1e11 {
            *num *= 1000.0;
        }
        return *num / 1000.0;
    }

    if let Some(s) = val.as_str() {
        if let Some(ts) = parse_iso_ts(s) {
            return ts;
        }
        if s.len() >= 19 {
            let prefix = format!("{}Z", &s[..19]);
            if let Some(ts) = parse_iso_ts(&prefix) {
                return ts;
            }
        }
    }
    0.0
}

fn kimi_records_from(
    kimi_home: &Path,
    show_all: bool,
    extra_home: Option<&Path>,
) -> Vec<LightRecord> {
    let mut records = Vec::new();
    for entry in kimi_index(kimi_home) {
        let Some(sid) = entry.get("sessionId").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(sdir_raw) = entry.get("sessionDir").and_then(|v| v.as_str()) else {
            continue;
        };
        if sid.is_empty() || sdir_raw.is_empty() {
            continue;
        }
        let sdir = if extra_home.is_some() {
            translate_kimi_dir(sdir_raw, kimi_home)
        } else {
            PathBuf::from(sdir_raw)
        };
        let state = read_json(&sdir.join("state.json")).unwrap_or(Value::Null);
        if state
            .get("archived")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            && !show_all
        {
            continue;
        }
        let ts = parse_kimi_timestamp(state.get("updatedAt").or_else(|| state.get("createdAt")));
        let started = parse_kimi_timestamp(state.get("createdAt"));
        let cwd = state
            .get("cwd")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                state
                    .get("workDir")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                entry
                    .get("workDir")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string);

        let mut rec = LightRecord::new("kimi", sid.to_string(), ts);
        rec.started = (started > 0.0).then_some(started);
        rec.cwd = cwd;
        rec.dir = Some(sdir);
        rec.extra_home = extra_home.map(|p| p.to_string_lossy().into_owned());
        records.push(rec);
    }
    records
}

pub fn light_records(paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
    let mut records = kimi_records_from(&paths.kimi_home, show_all, None);
    let mut seen: HashSet<String> = records.iter().map(|r| r.id.clone()).collect();
    for home in &paths.extra_homes {
        let kh = home.join(".kimi-code");
        if !kh.is_dir() {
            continue;
        }
        for rec in kimi_records_from(&kh, show_all, Some(home)) {
            if seen.insert(rec.id.clone()) {
                records.push(rec);
            }
        }
    }
    records
}

fn value_is_truthy(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        _ => false,
    }
}

pub fn stored_title(sdir: &Path) -> Option<String> {
    let state = read_json(&sdir.join("state.json"))?;
    let title = state.get("title").and_then(|v| v.as_str())?;
    let trimmed = title.trim();
    if trimmed.is_empty()
        || KIMI_PLACEHOLDER_TITLES.contains(&trimmed.to_ascii_lowercase().as_str())
    {
        return None;
    }
    let title_kind = state.get("titleKind").and_then(|v| v.as_str());
    let is_custom = value_is_truthy(state.get("isCustomTitle"));
    if title_kind != Some("generated") && !is_custom {
        return None;
    }
    Some(truncate_chars(&flatten_whitespace(title), 70))
}

pub fn has_custom_title(sdir: &Path) -> bool {
    let Some(state) = read_json(&sdir.join("state.json")) else {
        return false;
    };
    let Some(title) = state.get("title").and_then(|v| v.as_str()) else {
        return false;
    };
    if title.trim().is_empty() {
        return false;
    }
    state.get("titleKind").and_then(|v| v.as_str()) == Some("custom")
        || value_is_truthy(state.get("isCustomTitle"))
}

pub fn wire_path(sdir: &Path) -> PathBuf {
    sdir.join("agents").join("main").join("wire.jsonl")
}

pub fn literal_scan_files(sdir: &Path) -> Vec<PathBuf> {
    let mut files = vec![wire_path(sdir)];
    let tasks_dir = sdir.join("agents").join("main").join("tasks");
    if let Ok(entries) = fs::read_dir(&tasks_dir) {
        let mut logs = Vec::new();
        for entry in entries.flatten() {
            let log = entry.path().join("output.log");
            if log.is_file() {
                logs.push(log);
            }
        }
        logs.sort();
        files.extend(logs);
    }
    files
}

pub fn snippet(sdir: &Path, max_messages: usize, max_chars: usize) -> String {
    let wire = wire_path(sdir);
    let mut texts = Vec::new();
    for_each_line_lossy(&wire, |i, line| {
        if i > 20000 {
            return false;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        let kind = d.get("type").and_then(|v| v.as_str());
        if kind == Some("turn.prompt") {
            for block in list_field(&d, "input") {
                if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                    let t = unwrap_openclaw_ctx(block_text(block))
                        .trim()
                        .replace('\n', " ");
                    if !t.is_empty() {
                        texts.push(t);
                    }
                    break;
                }
            }
        } else if kind == Some("context.append_loop_event") {
            let Some(event) = dict_field(&d, "event") else {
                return true;
            };
            match event.get("type").and_then(|v| v.as_str()) {
                Some("content.part") => {
                    if let Some(part) = dict_field_val(event, "part") {
                        let ptype = part.get("type").and_then(|v| v.as_str());
                        if matches!(ptype, Some("text" | "think")) {
                            let val = part
                                .get("text")
                                .and_then(|v| v.as_str())
                                .or_else(|| part.get("think").and_then(|v| v.as_str()))
                                .unwrap_or("");
                            let trimmed = val.trim();
                            if !trimmed.is_empty() {
                                texts.push(trimmed.replace('\n', " "));
                            }
                        }
                    }
                }
                Some("tool.result") => {
                    if let Some(result) = dict_field_val(event, "result") {
                        if let Some(output) = result.get("output").and_then(|v| v.as_str()) {
                            let trimmed = output.trim();
                            if !trimmed.is_empty() {
                                texts.push(truncate_chars(&trimmed.replace('\n', " "), 400));
                            }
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

fn dict_field_val<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Option<&'a serde_json::Map<String, Value>> {
    obj.get(key).and_then(|v| v.as_object())
}

pub fn title(sdir: &Path) -> String {
    if let Some(stored) = stored_title(sdir) {
        return stored;
    }
    let wire = wire_path(sdir);
    let mut fallback: Option<String> = None;
    let mut found_title: Option<String> = None;
    for_each_line_lossy(&wire, |i, line| {
        if i > TITLE_SCAN_LINES || found_title.is_some() {
            return false;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if d.get("type").and_then(|v| v.as_str()) != Some("turn.prompt") {
            return true;
        }
        for block in list_field(&d, "input") {
            if block.get("type").and_then(|v| v.as_str()) != Some("text") {
                continue;
            }
            let raw = unwrap_openclaw_ctx(block_text(block));
            let stripped = flatten_whitespace(&raw);
            if stripped.is_empty() {
                continue;
            }
            if fallback.is_none() && !is_image_only(&stripped) {
                fallback = Some(truncate_chars(&stripped, 70));
            }
            if found_title.is_none() && !is_injected_or_pasted(&raw) && !is_trivial_title(&stripped)
            {
                found_title = Some(truncate_chars(&stripped, 70));
            }
            break;
        }
        true
    });
    title_or_placeholder(found_title, fallback)
}

fn all_kimi_index(paths: &StorePaths) -> Vec<Value> {
    let mut entries = kimi_index(&paths.kimi_home);
    for home in &paths.extra_homes {
        let kh = home.join(".kimi-code");
        if kh.is_dir() {
            entries.extend(kimi_index(&kh));
        }
    }
    entries
}

pub fn session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    for entry in all_kimi_index(paths) {
        if entry.get("sessionId").and_then(|v| v.as_str()) == Some(sid) {
            return entry
                .get("workDir")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
        }
    }
    None
}

pub fn resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let ids: Vec<String> = all_kimi_index(paths)
        .into_iter()
        .filter_map(|e| {
            e.get("sessionId")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        })
        .collect();
    let mut matches: Vec<String> = ids
        .iter()
        .filter(|id| id.starts_with(prefix))
        .cloned()
        .collect();
    if matches.is_empty() && !prefix.starts_with("session_") {
        let alt = format!("session_{prefix}");
        matches = ids.into_iter().filter(|id| id.starts_with(&alt)).collect();
    }
    matches.sort();
    matches.dedup();
    matches
}

pub fn handoff_messages(sdir: &Path) -> Vec<(String, String)> {
    let mut messages = Vec::new();
    for d in read_jsonl(&wire_path(sdir)) {
        let kind = d.get("type").and_then(|v| v.as_str());
        let (role, texts) = if kind == Some("turn.prompt") {
            ("user", all_text_blocks(d.get("input"), &["text"]))
        } else if kind == Some("context.append_loop_event") {
            let Some(event) = dict_field(&d, "event") else {
                continue;
            };
            if event.get("type").and_then(|v| v.as_str()) != Some("content.part") {
                continue;
            }
            let part = event.get("part").cloned().unwrap_or(Value::Null);
            let arr = Value::Array(vec![part]);
            ("assistant", all_text_blocks(Some(&arr), &["text"]))
        } else {
            continue;
        };
        if !texts.is_empty() {
            messages.push((role.to_string(), texts.join("\n\n")));
        }
    }
    messages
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
