use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::common::parse_iso_ts;
use crate::model::LightRecord;

const HEAD_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub struct TopicNoteEntry {
    pub noted: f64,
    pub sessions: HashSet<String>,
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

fn parse_noted_ts(raw: &str, path: &Path) -> f64 {
    let trimmed = raw.trim();
    // "YYYY-MM-DDTHH:MM"
    if trimmed.len() >= 16 {
        let normalized = if trimmed.len() == 16 {
            format!("{trimmed}:00Z")
        } else {
            trimmed.to_string()
        };
        if let Some(ts) = parse_iso_ts(&normalized) {
            // Note: Python note.py uses naive datetime.strptime(...).timestamp(), which
            // interprets local time. Using local offset when naive matches closer, or UTC;
            // we allow 60s grace anyway. For local offset on unix we can adjust if desired,
            // but note timestamps are just used for staleness (`ts > noted + 60`).
            return ts;
        }
    }
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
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
                    noted_str = Some(raw.trim().to_string());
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
                .unwrap_or_else(|| {
                    fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0)
                });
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
