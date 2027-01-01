use std::fs::{self, File};
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde_json::Value;

use cw_core::common::StorePaths;
use cw_core::vault_index::{file_mtime_secs, read_note};

use super::{
    safe_name, sorted_md_files, sorted_subdirs, EXPORT_MAX_BYTES, INDEX_NAME, MACHINES_FOLDER,
};

pub fn export_notes(vault: &Path) -> Vec<Value> {
    if !vault.is_dir() {
        return Vec::new();
    }
    let mut found: Vec<(f64, String, String)> = Vec::new();
    for dir in sorted_subdirs(vault) {
        if dir.file_name().and_then(|n| n.to_str()) == Some(MACHINES_FOLDER) {
            continue;
        }
        for path in sorted_md_files(&dir) {
            if path.file_name().and_then(|n| n.to_str()) == Some(INDEX_NAME) {
                continue;
            }
            if read_note(&path, "session").is_none() && read_note(&path, "topic_key").is_none() {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let mtime = file_mtime_secs(&path);
            let rel = path
                .strip_prefix(vault)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            found.push((mtime, rel, text));
        }
    }
    found.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out = Vec::new();
    let mut size = 0usize;
    for (mtime, path, text) in found {
        size += text.len();
        if size > EXPORT_MAX_BYTES {
            break;
        }
        out.push(serde_json::json!({
            "path": path,
            "text": text,
            "mtime": mtime,
        }));
    }
    out
}

fn safe_rel(rel: &str) -> Option<(&str, &str)> {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() != 2
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return None;
    }
    if !parts[1].ends_with(".md") || parts[0] == MACHINES_FOLDER {
        return None;
    }
    let unsafe_char = |c: char| {
        matches!(
            c,
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '^' | '[' | ']'
        ) || (c as u32) <= 0x1f
    };
    if parts[0].chars().any(unsafe_char) || parts[1].chars().any(unsafe_char) {
        return None;
    }
    Some((parts[0], parts[1]))
}

pub fn mirror_remote_notes(paths: &StorePaths, machine: &str, notes: &[Value]) -> Option<usize> {
    let vault = match &paths.vault_dir {
        Some(v) => v.clone(),
        None => paths.resolve_vault_dir(None, "cw machines").ok()?,
    };
    let folder = vault.join(MACHINES_FOLDER);
    let mut name = safe_name(machine);
    if name.is_empty() {
        name = "machine".to_string();
    }
    let target = folder.join(&name);
    let tmp = folder.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).ok()?;
    let mut kept = 0usize;
    for n in notes {
        let Some(obj) = n.as_object() else {
            continue;
        };
        let Some(text) = obj.get("text").and_then(|v| v.as_str()) else {
            continue;
        };
        let raw_path = obj.get("path").and_then(|v| v.as_str()).unwrap_or("");
        let Some((p0, p1)) = safe_rel(raw_path) else {
            continue;
        };
        let sub = tmp.join(p0);
        if fs::create_dir_all(&sub).is_err() {
            continue;
        }
        let dest = sub.join(p1);
        if fs::write(&dest, text).is_err() {
            continue;
        }
        if let Some(mtime) = obj.get("mtime").and_then(|v| v.as_f64()) {
            if mtime > 0.0 {
                let st = UNIX_EPOCH + std::time::Duration::from_secs_f64(mtime);
                let _ = File::options()
                    .write(true)
                    .open(&dest)
                    .and_then(|f| f.set_modified(st));
            }
        }
        kept += 1;
    }
    let old = folder.join(format!("{name}.{}.old", std::process::id()));
    if target.is_dir() {
        let _ = fs::rename(&target, &old);
    }
    let _ = fs::rename(&tmp, &target);
    let _ = fs::remove_dir_all(&old);
    Some(kept)
}

#[allow(dead_code)]
fn _epoch_now_i64() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
