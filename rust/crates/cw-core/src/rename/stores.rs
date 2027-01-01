use std::collections::HashSet;
use std::fs::{self, FileTimes, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, types::ValueRef, Connection};
use serde_json::{json, Value};

use crate::common::{now_epoch_secs, read_json, read_jsonl, StorePaths};
use crate::model::LightRecord;
use crate::stores::{agy, mcode};

use super::is_ascii_digits;

static STEP_ID_SEQ: AtomicU64 = AtomicU64::new(0);

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

fn utc_iso_micros_now() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = d.as_secs() as i64;
    let micros = d.subsec_micros();
    let days = total_secs.div_euclid(86400);
    let secs_of_day = total_secs.rem_euclid(86400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{micros:06}Z")
}

fn utc_iso_millis_now() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = d.as_secs() as i64;
    let millis = d.subsec_millis();
    let days = total_secs.div_euclid(86400);
    let secs_of_day = total_secs.rem_euclid(86400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

pub fn rename_zcode(paths: &StorePaths, sid: &str, title: &str) -> bool {
    if !paths.zcode_db.is_file() {
        return false;
    }
    let Ok(mut con) = Connection::open(&paths.zcode_db) else {
        return false;
    };
    let _ = con.busy_timeout(Duration::from_secs(10));
    let Ok(tx) = con.transaction() else {
        return false;
    };
    let now_ms = (now_epoch_secs() * 1000.0) as i64;
    let changed = tx
        .execute(
            "UPDATE session SET title=?, title_source='custom', time_title_updated=? WHERE id=?",
            params![title, now_ms, sid],
        )
        .unwrap_or(0);
    if tx.commit().is_err() {
        return false;
    }
    changed > 0
}

fn encode_varint(mut n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            return out;
        }
    }
}

fn decode_varint(buf: &[u8], mut pos: usize) -> Option<(usize, usize)> {
    let mut val = 0usize;
    let mut shift = 0u32;
    while pos < buf.len() {
        let b = buf[pos];
        pos += 1;
        let part = ((b & 0x7f) as usize).checked_shl(shift)?;
        val |= part;
        if (b & 0x80) == 0 {
            return Some((val, pos));
        }
        shift += 7;
        if shift >= usize::BITS {
            return None;
        }
    }
    None
}

pub fn rewrite_agy_raw_summary(raw: &[u8], title: &str) -> Option<Vec<u8>> {
    if raw.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let mut out = Vec::with_capacity(raw.len() + title.len());
    let mut replaced = false;
    while pos < raw.len() {
        let tag_start = pos;
        let (tag, next_pos) = decode_varint(raw, pos)?;
        pos = next_pos;
        let field_num = tag >> 3;
        let wire_type = tag & 0x07;
        match wire_type {
            0 => {
                let (_, end) = decode_varint(raw, pos)?;
                pos = end;
                out.extend_from_slice(&raw[tag_start..pos]);
            }
            1 => {
                let end = pos.checked_add(8)?;
                if end > raw.len() {
                    return None;
                }
                pos = end;
                out.extend_from_slice(&raw[tag_start..pos]);
            }
            2 => {
                let (length, val_start) = decode_varint(raw, pos)?;
                let val_end = val_start.checked_add(length)?;
                if val_end > raw.len() {
                    return None;
                }
                if field_num == 1 && !replaced {
                    let encoded = title.as_bytes();
                    out.extend_from_slice(&raw[tag_start..pos]);
                    out.extend_from_slice(&encode_varint(encoded.len()));
                    out.extend_from_slice(encoded);
                    replaced = true;
                } else {
                    out.extend_from_slice(&raw[tag_start..val_end]);
                }
                pos = val_end;
            }
            5 => {
                let end = pos.checked_add(4)?;
                if end > raw.len() {
                    return None;
                }
                pos = end;
                out.extend_from_slice(&raw[tag_start..pos]);
            }
            _ => return None,
        }
    }
    replaced.then_some(out)
}

/// Locate the first `title\s*:\s*"(?:[^"\\]|\\.)*"` byte span inside `text`.
fn find_pbtxt_title_span(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"title") {
            let mut j = i + 5;
            while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b':' {
                j += 1;
                while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'"' {
                    j += 1;
                    while j < bytes.len() {
                        if bytes[j] == b'\\' {
                            j += 2;
                            continue;
                        }
                        if bytes[j] == b'"' {
                            return Some((i, j + 1));
                        }
                        j += 1;
                    }
                }
            }
        }
        let ch = text[i..].chars().next()?;
        i += ch.len_utf8();
    }
    None
}

fn rewrite_agy_pbtxt(path: &Path, title: &str) {
    let Ok(escaped) = serde_json::to_string(title) else {
        return;
    };
    let text = if path.is_file() {
        match fs::read_to_string(path) {
            Ok(s) => s,
            Err(_) => return,
        }
    } else {
        String::new()
    };

    let new_text = if let Some((start, end)) = find_pbtxt_title_span(&text) {
        format!("{}title:{escaped}{}", &text[..start], &text[end..])
    } else if !text.trim().is_empty() {
        format!("title:{escaped} {}", text.trim_start())
    } else {
        format!("title:{escaped}\n")
    };

    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let _ = fs::write(path, new_text);
}

fn rename_agy_db(agy_dir: &Path, db_path: &Path, sid: &str, title: &str) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let Ok(mut con) = Connection::open(db_path) else {
        return false;
    };
    let _ = con.busy_timeout(Duration::from_secs(10));
    let Ok(tx) = con.transaction() else {
        return false;
    };

    let mut cols = HashSet::new();
    if let Ok(mut stmt) = tx.prepare("PRAGMA table_info(conversation_summaries)") {
        if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
            for col in rows.flatten() {
                cols.insert(col);
            }
        }
    }
    let has_raw = cols.contains("raw_summary");

    let existing_raw: Option<Option<Vec<u8>>> = if has_raw {
        tx.query_row(
            "SELECT raw_summary FROM conversation_summaries WHERE conversation_id=?",
            params![sid],
            |row| match row.get_ref(0)? {
                ValueRef::Blob(b) => Ok(Some(b.to_vec())),
                ValueRef::Text(t) => Ok(Some(t.to_vec())),
                _ => Ok(None),
            },
        )
        .ok()
    } else {
        tx.query_row(
            "SELECT 1 FROM conversation_summaries WHERE conversation_id=?",
            params![sid],
            |_row| Ok(None),
        )
        .ok()
    };

    let Some(maybe_raw) = existing_raw else {
        return false;
    };

    let new_raw = maybe_raw.and_then(|b| rewrite_agy_raw_summary(&b, title));
    let changed = if let Some(raw_bytes) = new_raw {
        tx.execute(
            "UPDATE conversation_summaries SET title=?, raw_summary=? WHERE conversation_id=?",
            params![title, raw_bytes, sid],
        )
        .unwrap_or(0)
    } else {
        tx.execute(
            "UPDATE conversation_summaries SET title=? WHERE conversation_id=?",
            params![title, sid],
        )
        .unwrap_or(0)
    };

    if tx.commit().is_err() {
        return false;
    }
    if changed > 0 {
        let pbtxt = agy_dir.join("annotations").join(format!("{sid}.pbtxt"));
        rewrite_agy_pbtxt(&pbtxt, title);
        return true;
    }
    false
}

pub fn rename_agy(paths: &StorePaths, sid: &str, title: &str) -> bool {
    let targets = [
        (
            &paths.agy_dir,
            paths.agy_dir.join("conversation_summaries.db"),
        ),
        (
            &paths.agy_cli_dir,
            paths.agy_cli_dir.join("conversation_summaries.db"),
        ),
        (
            &paths.agy_acp_dir,
            paths.agy_acp_dir.join("conversation_summaries.db"),
        ),
    ];
    let mut updated = false;
    for (dir, db) in targets {
        if rename_agy_db(dir, &db, sid, title) {
            updated = true;
        }
    }
    if !updated && agy::has_local_files(paths, sid, None) {
        updated = true;
    }
    if updated {
        agy::set_custom_title(paths, sid, title);
    }
    updated
}

pub fn codex_state_db(paths: &StorePaths) -> Option<PathBuf> {
    let entries = fs::read_dir(&paths.codex_home).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(mid) = name
            .strip_prefix("state_")
            .and_then(|s| s.strip_suffix(".sqlite"))
        else {
            continue;
        };
        if mid.is_empty() || !is_ascii_digits(mid) {
            continue;
        }
        let Ok(n) = mid.parse::<u64>() else {
            continue;
        };
        if best.as_ref().is_none_or(|(bn, _)| n > *bn) {
            best = Some((n, path));
        }
    }
    best.map(|(_, p)| p)
}

fn rename_codex_state(paths: &StorePaths, sid: &str, title: &str) -> bool {
    let Some(db) = codex_state_db(paths) else {
        return false;
    };
    let res: Result<bool, rusqlite::Error> = (|| {
        let mut con = Connection::open(&db)?;
        con.busy_timeout(Duration::from_secs(10))?;
        let tx = con.transaction()?;
        let changed = tx.execute(
            "UPDATE threads SET name = ? WHERE id = ?",
            params![title, sid],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    })();
    match res {
        Ok(ok) => ok,
        Err(err) => {
            eprintln!(
                "cw rename: codex state database not updated ({err}); codex itself may still show the old name"
            );
            false
        }
    }
}

pub fn rename_codex(paths: &StorePaths, sid: &str, title: &str) -> bool {
    let path = paths.codex_home.join("session_index.jsonl");
    let stamp = utc_iso_micros_now();
    let payload = json!({
        "id": sid,
        "thread_name": title,
        "updated_at": stamp,
    });
    let Ok(line) = serde_json::to_string(&payload) else {
        return false;
    };
    let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&path) else {
        return false;
    };
    if writeln!(fh, "{line}").is_err() {
        return false;
    }
    rename_codex_state(paths, sid, title);
    true
}

fn append_keep_mtime(path: &Path, line: &str) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let accessed = meta.accessed().ok();
    let Ok(mut fh) = OpenOptions::new().append(true).open(path) else {
        return false;
    };
    if writeln!(fh, "{line}").is_err() || fh.flush().is_err() {
        return false;
    }
    let mut times = FileTimes::new().set_modified(modified);
    if let Some(acc) = accessed {
        times = times.set_accessed(acc);
    }
    let _ = fh.set_times(times);
    true
}

pub fn rename_claude(sid: &str, title: &str, path: Option<&Path>) -> bool {
    let Some(p) = path.filter(|p| p.is_file()) else {
        return false;
    };
    let record = json!({
        "type": "custom-title",
        "customTitle": title,
        "sessionId": sid,
    });
    let Ok(line) = serde_json::to_string(&record) else {
        return false;
    };
    append_keep_mtime(p, &line)
}

pub fn rename_kimi(sdir: Option<&Path>, title: &str) -> bool {
    let Some(dir) = sdir.filter(|d| d.is_dir()) else {
        return false;
    };
    let path = dir.join("state.json");
    let Some(mut state) = read_json(&path) else {
        return false;
    };
    let Some(obj) = state.as_object_mut() else {
        return false;
    };
    obj.insert("title".to_string(), Value::String(title.to_string()));
    obj.insert("titleKind".to_string(), Value::String("custom".to_string()));
    obj.insert("isCustomTitle".to_string(), Value::Bool(true));

    let tmp = dir.join(format!("state.json.{}.tmp", std::process::id()));
    let Ok(body) = serde_json::to_vec(&state) else {
        return false;
    };
    if fs::write(&tmp, body).is_err() || fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

pub fn rename_kiro(sdir: Option<&Path>, title: &str) -> bool {
    let Some(dir) = sdir.filter(|d| d.is_dir()) else {
        return false;
    };
    let path = dir.join("session.json");
    let Some(mut meta) = read_json(&path) else {
        return false;
    };
    let Some(obj) = meta.as_object_mut() else {
        return false;
    };
    obj.insert("title".to_string(), Value::String(title.to_string()));

    let tmp = dir.join(format!("session.json.{}.tmp", std::process::id()));
    let Ok(body) = serde_json::to_vec(&meta) else {
        return false;
    };
    if fs::write(&tmp, body).is_err() || fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

pub fn step_name(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut in_nl = false;
    for ch in title.chars() {
        if ch == '\r' || ch == '\n' {
            if !in_nl {
                out.push(' ');
                in_nl = true;
            }
        } else {
            in_nl = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

pub(super) fn next_random_u64() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = STEP_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut z =
        nanos ^ ((std::process::id() as u64) << 32) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn rename_step(title: &str, path: Option<&Path>) -> bool {
    let Some(p) = path.filter(|p| p.is_file()) else {
        return false;
    };
    let mut ids = HashSet::new();
    let mut last_id: Option<String> = None;
    for d in read_jsonl(p) {
        if let Some(eid) = d
            .as_object()
            .and_then(|m| m.get("id"))
            .and_then(|v| v.as_str())
        {
            ids.insert(eid.to_string());
            last_id = Some(eid.to_string());
        }
    }
    let mut new_id = String::new();
    let mut found_unique = false;
    for _ in 0..100 {
        let cand = format!("{:08x}", (next_random_u64() & 0xffff_ffff) as u32);
        if !ids.contains(&cand) {
            new_id = cand;
            found_unique = true;
            break;
        }
    }
    if !found_unique {
        let a = next_random_u64();
        let b = next_random_u64();
        new_id = format!("{a:016x}{b:016x}");
    }
    let stamp = utc_iso_millis_now();
    let record = json!({
        "type": "session_info",
        "id": new_id,
        "parentId": last_id,
        "timestamp": stamp,
        "name": step_name(title),
    });
    let Ok(line) = serde_json::to_string(&record) else {
        return false;
    };
    append_keep_mtime(p, &line)
}

fn rename_mcode_db(db_path: &Path, sid: &str, title: &str) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let Ok(con) = Connection::open(db_path) else {
        return false;
    };
    let _ = con.busy_timeout(Duration::from_secs(10));
    let mut cols: HashSet<String> = HashSet::new();
    if let Ok(mut stmt) = con.prepare("PRAGMA table_info(local_runtime_sessions)") {
        if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
            for col in rows.flatten() {
                cols.insert(col);
            }
        }
    }
    if !cols.contains("title") {
        return false;
    }
    if cols.contains("extra_data_json") {
        let existing: Option<Option<String>> = con
            .query_row(
                "SELECT extra_data_json FROM local_runtime_sessions WHERE session_id = ?1",
                params![sid],
                |row| row.get::<_, Option<String>>(0),
            )
            .ok();
        let Some(raw_opt) = existing else {
            return false;
        };
        let mut map = raw_opt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        map.insert("titleSource".to_string(), Value::String("manual".to_string()));
        if map.contains_key("titleReviewState") {
            map.insert(
                "titleReviewState".to_string(),
                Value::String("completed".to_string()),
            );
        }
        let Ok(extra_json) = serde_json::to_string(&Value::Object(map)) else {
            return false;
        };
        con.execute(
            "UPDATE local_runtime_sessions SET title = ?1, extra_data_json = ?2 WHERE session_id = ?3",
            params![title, extra_json, sid],
        )
        .is_ok_and(|n| n > 0)
    } else {
        con.execute(
            "UPDATE local_runtime_sessions SET title = ?1 WHERE session_id = ?2",
            params![title, sid],
        )
        .is_ok_and(|n| n > 0)
    }
}

fn rename_mcode(paths: &StorePaths, sid: &str, title: &str) -> bool {
    let mut updated = false;
    for db in mcode::writable_state_dbs(paths) {
        if rename_mcode_db(&db, sid, title) {
            updated = true;
        }
    }
    updated
}

pub fn apply_rename(paths: &StorePaths, r: &LightRecord, title: &str) -> bool {
    if r.extra_home.is_some() {
        return false;
    }
    match r.tool.as_str() {
        "zcode" => rename_zcode(paths, &r.id, title),
        "agy" => rename_agy(paths, &r.id, title),
        "codex" => rename_codex(paths, &r.id, title),
        "claude" => rename_claude(&r.id, title, r.path.as_deref()),
        "step" | "pi" => rename_step(title, r.path.as_deref()),
        "kimi" => rename_kimi(r.dir.as_deref(), title),
        "kiro" => rename_kiro(r.path.as_deref(), title),
        "mcode" => rename_mcode(paths, &r.id, title),
        _ => false,
    }
}

