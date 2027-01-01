use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::common::parse_iso_ts;
use crate::model::LightRecord;

const HEAD_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub struct TopicNoteEntry {
    pub noted: f64,
    pub sessions: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct SessionNote {
    pub noted: f64,
    pub body: String,
    pub path: PathBuf,
}

#[derive(Debug, Default)]
pub struct VaultIndexes {
    pub noted: HashMap<String, f64>,
    pub topic_noted: Vec<TopicNoteEntry>,
    pub wiki: HashMap<String, Vec<String>>,
}

fn read_head(path: &Path) -> Option<String> {
    let mut fh = File::open(path).ok()?;
    let mut buf = vec![0u8; HEAD_BYTES];
    let n = fh.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

pub fn parse_local_hm(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    let b = trimmed.as_bytes();
    if b.len() != 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    #[cfg_attr(not(unix), allow(unused_variables))]
    let year: i32 = trimmed[0..4].parse().ok()?;
    let month: i32 = trimmed[5..7].parse().ok()?;
    let day: i32 = trimmed[8..10].parse().ok()?;
    let hour: i32 = trimmed[11..13].parse().ok()?;
    let min: i32 = trimmed[14..16].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
    {
        return None;
    }
    #[cfg(unix)]
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = year - 1900;
        tm.tm_mon = month - 1;
        tm.tm_mday = day;
        tm.tm_hour = hour;
        tm.tm_min = min;
        tm.tm_sec = 0;
        tm.tm_isdst = -1;
        let t = libc::mktime(&mut tm);
        if t != -1 {
            return Some(t as f64);
        }
    }
    parse_iso_ts(&format!("{trimmed}:00Z"))
}

pub fn file_mtime_secs(path: &Path) -> f64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn parse_noted_ts(raw: &str, path: &Path) -> f64 {
    let trimmed = raw.trim();
    if let Some(ts) = parse_local_hm(trimmed) {
        return ts;
    }
    if trimmed.len() >= 19 {
        if let Some(ts) = parse_iso_ts(trimmed) {
            return ts;
        }
    }
    file_mtime_secs(path)
}

pub fn load_vault_indexes(vault: Option<&Path>, include_topics: bool) -> VaultIndexes {
    let Some(vault) = vault else {
        return VaultIndexes::default();
    };
    if !vault.is_dir() {
        return VaultIndexes::default();
    }

    let mut out = VaultIndexes::default();
    let Ok(projects) = fs::read_dir(vault) else {
        return out;
    };

    for proj in projects.flatten() {
        let proj_path = proj.path();
        if !proj_path.is_dir() {
            continue;
        }
        let Some(proj_name) = proj.file_name().into_string().ok() else {
            continue;
        };
        if proj_name.starts_with('.') {
            continue;
        }
        let Ok(files) = fs::read_dir(&proj_path) else {
            continue;
        };
        if proj_name == "_wiki" {
            for f in files.flatten() {
                let p = f.path();
                let Some(fname) = f.file_name().into_string().ok() else {
                    continue;
                };
                if fname.starts_with('.') || !fname.ends_with(".md") || fname == "_index.md" {
                    continue;
                }
                let Some(head) = read_head(&p) else {
                    continue;
                };
                if !head.contains("kind: cw-wiki") {
                    continue;
                }
                let stem = fname.trim_end_matches(".md").to_string();
                let front = head.split("\n---\n").next().unwrap_or("");
                for line in front.lines() {
                    if let Some(raw) = line.strip_prefix("sources: ") {
                        if let Ok(items) = serde_json::from_str::<Vec<String>>(raw) {
                            for s in items {
                                if let Some((_tool, sid)) = s.split_once(' ') {
                                    if !sid.is_empty() {
                                        let entry = out.wiki.entry(sid.to_string()).or_default();
                                        if !entry.contains(&stem) {
                                            entry.push(stem.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            continue;
        }

        for f in files.flatten() {
            let p = f.path();
            let Some(fname) = f.file_name().into_string().ok() else {
                continue;
            };
            if fname.starts_with('.') || !fname.ends_with(".md") || fname == "_index.md" {
                continue;
            }
            let Some(head) = read_head(&p) else {
                continue;
            };
            if !head.starts_with("---\n") {
                continue;
            }
            let Some(end_idx) = head[4..].find("\n---\n") else {
                continue;
            };
            let front = &head[4..4 + end_idx];
            let mut sid: Option<String> = None;
            let mut noted_str: Option<String> = None;
            let mut has_topic_key = false;
            let mut topic_sessions: Vec<String> = Vec::new();
            for line in front.lines() {
                if let Some(raw) = line.strip_prefix("session: ") {
                    sid = serde_json::from_str::<String>(raw).ok();
                } else if let Some(raw) = line.strip_prefix("noted: ") {
                    noted_str = serde_json::from_str::<String>(raw.trim())
                        .ok()
                        .or_else(|| Some(raw.trim().to_string()));
                } else if line.starts_with("topic_key: ") {
                    has_topic_key = true;
                } else if let Some(raw) = line.strip_prefix("sessions: ") {
                    if let Ok(v) = serde_json::from_str::<Vec<String>>(raw) {
                        topic_sessions = v;
                    }
                }
            }
            let when = noted_str
                .as_deref()
                .map(|s| parse_noted_ts(s, &p))
                .unwrap_or_else(|| file_mtime_secs(&p));
            if let Some(id) = sid {
                let prev = out.noted.get(&id).copied().unwrap_or(0.0);
                if when > prev {
                    out.noted.insert(id, when);
                }
            }
            if include_topics && has_topic_key {
                out.topic_noted.push(TopicNoteEntry {
                    noted: when,
                    sessions: topic_sessions.into_iter().collect(),
                });
            }
        }
    }

    out
}

pub fn read_note(path: &Path, kind: &str) -> Option<(HashMap<String, Value>, String)> {
    let text = fs::read_to_string(path).ok()?;
    if !text.starts_with("---\n") {
        return None;
    }
    let end = text[4..].find("\n---\n").map(|idx| idx + 4)?;
    let mut meta: HashMap<String, Value> = HashMap::new();
    for line in text[4..end].lines() {
        let Some((key, value)) = line.split_once(": ") else {
            continue;
        };
        let parsed = serde_json::from_str::<Value>(value)
            .unwrap_or_else(|_| Value::String(value.to_string()));
        meta.insert(key.to_string(), parsed);
    }
    if !meta.contains_key(kind) {
        return None;
    }
    let mut body = text[end + 5..].trim();
    if body.starts_with("# ") {
        body = body
            .split_once('\n')
            .map(|(_, rest)| rest.trim())
            .unwrap_or("");
    }
    Some((meta, body.to_string()))
}

pub fn session_notes(vault: Option<&Path>) -> HashMap<String, SessionNote> {
    let Some(vault) = vault else {
        return HashMap::new();
    };
    if !vault.is_dir() {
        return HashMap::new();
    }
    let mut notes: HashMap<String, SessionNote> = HashMap::new();
    let Ok(projects) = fs::read_dir(vault) else {
        return notes;
    };
    for proj in projects.flatten() {
        let proj_path = proj.path();
        if !proj_path.is_dir() {
            continue;
        }
        let Some(proj_name) = proj.file_name().into_string().ok() else {
            continue;
        };
        if proj_name.starts_with('.') {
            continue;
        }
        let Ok(files) = fs::read_dir(&proj_path) else {
            continue;
        };
        for f in files.flatten() {
            let p = f.path();
            let Some(fname) = f.file_name().into_string().ok() else {
                continue;
            };
            if fname.starts_with('.') || !fname.ends_with(".md") || fname == "_index.md" {
                continue;
            }
            let Some((meta, body)) = read_note(&p, "session") else {
                continue;
            };
            let Some(sid) = meta
                .get("session")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
            else {
                continue;
            };
            let noted = meta
                .get("noted")
                .and_then(|v| match v {
                    Value::String(s) => parse_local_hm(s.trim()),
                    _ => None,
                })
                .unwrap_or_else(|| file_mtime_secs(&p));
            let replace = match notes.get(&sid) {
                None => true,
                Some(prev) => noted > prev.noted,
            };
            if replace {
                notes.insert(
                    sid,
                    SessionNote {
                        noted,
                        body,
                        path: p,
                    },
                );
            }
        }
    }
    notes
}

pub fn search_digest(body: &str, limit: usize) -> String {
    let mut parts = Vec::new();
    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(after_h2) = line.strip_prefix("## ") {
            parts.push(format!("[{}]", after_h2.trim()));
        } else if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            parts.push(rest.trim().to_string());
        } else {
            parts.push(line.to_string());
        }
    }
    let text = parts.join(" ");
    let char_len = text.chars().count();
    if char_len <= limit {
        return text;
    }
    if limit == 0 {
        return String::new();
    }
    let prefix: String = text.chars().take(limit - 1).collect();
    format!("{}…", prefix.trim_end())
}

pub fn is_stale(record: Option<&LightRecord>, noted_at: f64) -> bool {
    let mut ts = record.map(|r| r.ts).unwrap_or(0.0);
    if ts > 1e12 {
        ts /= 1000.0;
    }
    ts > noted_at + 60.0
}

pub fn topic_note_for<'a>(index: &'a [TopicNoteEntry], ids: &[&str]) -> Option<&'a TopicNoteEntry> {
    let id_set: HashSet<&str> = ids.iter().copied().collect();
    index
        .iter()
        .filter_map(|entry| {
            let shared = id_set
                .iter()
                .filter(|id| entry.sessions.contains(**id))
                .count();
            if shared > 0 {
                Some((shared, entry))
            } else {
                None
            }
        })
        .max_by_key(|(shared, _)| *shared)
        .map(|(_, entry)| entry)
}

pub fn topic_note_is_stale(members: &[&LightRecord], got: &TopicNoteEntry) -> bool {
    members
        .iter()
        .any(|r| !got.sessions.contains(&r.id) || is_stale(Some(r), got.noted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_formats_headings_and_bullets() {
        let body = "## Done\n- Added parser\n* Fixed cache\n\n## Open\nPending docs";
        assert_eq!(
            search_digest(body, 600),
            "[Done] Added parser Fixed cache [Open] Pending docs"
        );
        assert_eq!(search_digest("abcdef", 4), "abc…");
        assert_eq!(search_digest("你好世界测试", 4), "你好世…");
    }

    #[test]
    fn parse_local_hm_matches_minutes() {
        let a = parse_local_hm("2026-02-01T10:00").unwrap();
        let b = parse_local_hm("2026-02-01T10:02").unwrap();
        assert!((b - a - 120.0).abs() < 1e-6);
    }
}
