use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::common::{now_epoch_secs, read_json, relative_time};
use crate::model::{ListCacheEntry, TopicMember};

pub const STALE_LISTING_SECONDS: f64 = 3600.0;

pub fn write_list_cache(path: &Path, entries: &[ListCacheEntry]) {
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let Ok(json_bytes) = serde_json::to_vec(entries) else {
        return;
    };
    if let Ok(mut fh) = File::create(&tmp) {
        if fh.write_all(&json_bytes).is_ok() && fh.flush().is_ok() {
            let _ = fs::rename(&tmp, path);
            return;
        }
    }
    let _ = fs::remove_file(&tmp);
}

pub fn read_list_cache(path: &Path) -> Vec<ListCacheEntry> {
    let Some(Value::Array(items)) = read_json(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let (Some(tool), Some(id)) = (
            obj.get("tool").and_then(|v| v.as_str()),
            obj.get("id").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let topic_members = obj
            .get("topic_members")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| {
                        let mo = m.as_object()?;
                        Some(TopicMember {
                            tool: mo.get("tool")?.as_str()?.to_string(),
                            id: mo.get("id")?.as_str()?.to_string(),
                        })
                    })
                    .collect()
            });
        out.push(ListCacheEntry {
            tool: tool.to_string(),
            id: id.to_string(),
            cwd: obj
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            title: obj
                .get("title")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            when: obj
                .get("when")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            extra_home: obj
                .get("extra_home")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            topic_members,
            machine: obj
                .get("machine")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            ssh: obj
                .get("ssh")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
        });
    }
    out
}

pub fn listing_age_warning(path: &Path) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    let Ok(modified) = meta.modified() else {
        return;
    };
    let Ok(dur) = modified.duration_since(UNIX_EPOCH) else {
        return;
    };
    let written = dur.as_secs_f64();
    let now = now_epoch_secs();
    if now - written > STALE_LISTING_SECONDS {
        eprintln!(
            "cw resume: note -- this listing is {}; if sessions have changed since, re-run `cw` first",
            relative_time(written, now)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_tolerant_read() {
        let dir = std::env::temp_dir().join(format!("cw_cache_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let cache_file = dir.join("last_list.json");

        let entries = vec![ListCacheEntry {
            tool: "claude".into(),
            id: "abc-123".into(),
            cwd: Some("/work".into()),
            title: Some("Fix bug".into()),
            when: Some("just now".into()),
            extra_home: None,
            topic_members: Some(vec![
                TopicMember {
                    tool: "claude".into(),
                    id: "abc-123".into(),
                },
                TopicMember {
                    tool: "codex".into(),
                    id: "def-456".into(),
                },
            ]),
            machine: None,
            ssh: None,
        }];
        write_list_cache(&cache_file, &entries);
        let read_back = read_list_cache(&cache_file);
        assert_eq!(read_back, entries);

        // Partial/invalid entry should be skipped cleanly without failing whole cache.
        fs::write(
            &cache_file,
            r#"[{"tool":"claude"},{"tool":"codex","id":"ok"}]"#,
        )
        .unwrap();
        let filtered = read_list_cache(&cache_file);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "ok");

        let _ = fs::remove_dir_all(&dir);
    }
}
