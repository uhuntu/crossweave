use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::common::{
    all_text_blocks, as_title, as_title_str, decode_project_dir_name, dict_field,
    extract_text_from_content, flatten_whitespace, for_each_line_lossy, is_image_only,
    is_injected_or_pasted, is_seed_restatement, is_trivial_title, join_with_fair_budget,
    parse_iso_ts, read_jsonl, sample_stride, title_or_placeholder, title_says_nothing,
    truncate_chars, unwrap_openclaw_ctx, StorePaths, TITLE_SCAN_LINES,
};
use crate::model::LightRecord;

pub const CLAUDE_NON_MESSAGE_PREFIXES: &[&str] = &[
    "<command-name>",
    "<command-message>",
    "<local-command-",
    "<system-reminder>",
];

pub const CLAUDE_CONTINUES_LINES: usize = 12;
pub const CLAUDE_CLEAR_PREFIX: &str = "<command-name>/clear</command-name>";
const CLAUDE_CONTINUES_NEEDLE: &str = "instead of resuming an earlier, inactive one (session ";

fn file_mtime_secs(path: &Path) -> Option<f64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(dur.as_secs_f64())
}

fn scan_claude_projects(
    projects_dir: &Path,
    by_id: &mut HashMap<String, LightRecord>,
    extra_home: Option<&Path>,
) {
    if !projects_dir.is_dir() {
        return;
    }
    let Ok(proj_dirs) = fs::read_dir(projects_dir) else {
        return;
    };
    for proj_entry in proj_dirs.flatten() {
        let full_dir = proj_entry.path();
        if !full_dir.is_dir() {
            continue;
        }
        let Some(proj_dir) = proj_entry.file_name().into_string().ok() else {
            continue;
        };
        let Ok(files) = fs::read_dir(&full_dir) else {
            continue;
        };
        for file_entry in files.flatten() {
            let path = file_entry.path();
            let Some(fname) = file_entry.file_name().into_string().ok() else {
                continue;
            };
            if fname.starts_with('.') || !fname.ends_with(".jsonl") {
                continue;
            }
            let sid = fname.trim_end_matches(".jsonl").to_string();
            let Some(mtime) = file_mtime_secs(&path) else {
                continue;
            };
            if let Some(prev) = by_id.get(&sid) {
                if extra_home.is_some() && prev.extra_home.is_none() {
                    continue;
                }
                if prev.ts >= mtime {
                    continue;
                }
            }
            let mut rec = LightRecord::new("claude", sid.clone(), mtime);
            rec.path = Some(path);
            rec.cwd = Some(decode_project_dir_name(&proj_dir));
            rec.extra_home = extra_home.map(|p| p.to_string_lossy().into_owned());
            by_id.insert(sid, rec);
        }
    }
}

pub fn light_records(paths: &StorePaths) -> Vec<LightRecord> {
    let mut by_id = HashMap::new();
    scan_claude_projects(&paths.claude_projects, &mut by_id, None);
    for home in &paths.extra_homes {
        scan_claude_projects(
            &home.join(".claude").join("projects"),
            &mut by_id,
            Some(home),
        );
    }
    by_id.into_values().collect()
}

pub fn snippet(path: &Path, max_messages: usize, max_chars: usize) -> String {
    let mut texts = Vec::new();
    for_each_line_lossy(path, |i, line| {
        if i > 20000 {
            return false;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if !matches!(
            d.get("type").and_then(|v| v.as_str()),
            Some("user" | "assistant")
        ) {
            return true;
        }
        let content = dict_field(&d, "message").and_then(|m| m.get("content"));
        let raw = extract_text_from_content(content, &["text"]).unwrap_or_default();
        let text = unwrap_openclaw_ctx(&raw);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            texts.push(trimmed.replace('\n', " "));
        }
        true
    });
    let sampled = sample_stride(&texts, max_messages);
    join_with_fair_budget(&sampled, max_chars)
}

pub fn resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let mut matches: Vec<String> = light_records(paths)
        .into_iter()
        .filter(|r| r.id.starts_with(prefix))
        .map(|r| r.id)
        .collect();
    matches.sort();
    matches.dedup();
    matches
}

pub fn title_and_cwd(path: &Path, cwd_fallback: Option<&str>) -> (String, Option<String>) {
    let mut fallback: Option<String> = None;
    let mut title: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut custom_title: Option<String> = None;
    let mut ai_title: Option<String> = None;

    for_each_line_lossy(path, |i, line| {
        if line.contains("\"custom-title\"") {
            if let Ok(d) = serde_json::from_str::<Value>(line) {
                if let Some(t) = as_title(d.get("customTitle")) {
                    custom_title = Some(t);
                }
            }
            return true;
        }
        if line.contains("\"ai-title\"") {
            if let Ok(d) = serde_json::from_str::<Value>(line) {
                if let Some(t) = as_title(d.get("aiTitle")) {
                    ai_title = Some(t);
                }
            }
            return true;
        }
        if i > TITLE_SCAN_LINES || (title.is_some() && cwd.is_some()) {
            return true;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if cwd.is_none() {
            if let Some(c) = d.get("cwd").and_then(|v| v.as_str()) {
                cwd = Some(c.to_string());
            }
        }
        if d.get("type").and_then(|v| v.as_str()) != Some("user") {
            return true;
        }
        let content = dict_field(&d, "message").and_then(|m| m.get("content"));
        let Some(text) = extract_text_from_content(content, &["text"]) else {
            return true;
        };
        let unwrapped = unwrap_openclaw_ctx(&text);
        if unwrapped.trim().is_empty() {
            return true;
        }
        let stripped = flatten_whitespace(&unwrapped);
        if fallback.is_none() && !is_image_only(&stripped) {
            fallback = Some(truncate_chars(&stripped, 70));
        }
        if title.is_none() && !is_injected_or_pasted(&unwrapped) && !is_trivial_title(&stripped) {
            title = Some(truncate_chars(&stripped, 70));
        }
        true
    });

    let custom_title = as_title_str(custom_title.as_deref());
    let ai_title = as_title_str(ai_title.as_deref());
    let resolved = if let Some(ct) =
        custom_title.filter(|s| !s.is_empty() && s != "New session" && !is_seed_restatement(s))
    {
        ct
    } else if let Some(at) = ai_title.filter(|s| !s.is_empty() && !is_seed_restatement(s)) {
        at
    } else {
        title_or_placeholder(title, fallback)
    };
    let final_cwd = cwd
        .filter(|s| !s.is_empty())
        .or_else(|| cwd_fallback.map(ToString::to_string));
    (resolved, final_cwd)
}

pub fn custom_title(path: &Path) -> Option<String> {
    let needle = b"\"custom-title\"";
    let chunk_size: usize = 131072;
    let mut fh = File::open(path).ok()?;
    let mut pos = fh.seek(SeekFrom::End(0)).ok()? as usize;
    let mut carry: Vec<u8> = Vec::new();
    let mut found: Option<String> = None;

    while pos > 0 {
        let step = chunk_size.min(pos);
        pos -= step;
        fh.seek(SeekFrom::Start(pos as u64)).ok()?;
        let mut buf = vec![0u8; step];
        fh.read_exact(&mut buf).ok()?;
        buf.extend_from_slice(&carry);

        let mut search_end = buf.len();
        while let Some(idx) = rfind_bytes(&buf[..search_end], needle) {
            let ls = buf[..idx].iter().rposition(|&b| b == b'\n');
            if ls.is_none() && pos > 0 {
                break;
            }
            let start = ls.map(|p| p + 1).unwrap_or(0);
            let le = buf[idx..].iter().position(|&b| b == b'\n').map(|p| idx + p);
            let end = le.unwrap_or(buf.len());
            let raw = &buf[start..end];
            let mut text = String::from_utf8_lossy(raw).into_owned();
            if pos == 0 && ls.is_none() {
                text = text.trim_start_matches('\u{feff}').to_string();
            }
            if let Ok(d) = serde_json::from_str::<Value>(&text) {
                if d.get("type").and_then(|v| v.as_str()) == Some("custom-title") {
                    if let Some(val) = as_title(d.get("customTitle")).filter(|s| !s.is_empty()) {
                        found = Some(val);
                        break;
                    }
                }
            }
            search_end = idx;
        }

        if found.is_some() {
            break;
        }
        carry = match buf.iter().position(|&b| b == b'\n') {
            Some(nl) => buf[..=nl].to_vec(),
            None => buf,
        };
    }

    found.filter(|c| !c.is_empty() && c != "New session" && !is_seed_restatement(c))
}

fn rfind_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

pub fn is_empty(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    let mut empty = true;
    for_each_line_lossy(path, |_idx, line| {
        if !line.contains("\"assistant\"") && !line.contains("\"user\"") {
            return true;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        let kind = d.get("type").and_then(|v| v.as_str());
        if kind == Some("assistant") {
            empty = false;
            return false;
        }
        if kind != Some("user") || d.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false) {
            return true;
        }
        let content = dict_field(&d, "message").and_then(|m| m.get("content"));
        let text = extract_text_from_content(content, &["text"]).unwrap_or_default();
        let trimmed = text.trim();
        if !trimmed.is_empty()
            && !CLAUDE_NON_MESSAGE_PREFIXES
                .iter()
                .any(|p| trimmed.starts_with(p))
        {
            empty = false;
            return false;
        }
        true
    });
    empty
}

pub fn session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    let rec = light_records(paths).into_iter().find(|r| r.id == sid)?;
    let path = rec.path?;
    let (_title, cwd) = title_and_cwd(&path, rec.cwd.as_deref());
    cwd
}

pub fn handoff_messages(path: &Path) -> Vec<(String, String)> {
    let mut messages = Vec::new();
    for d in read_jsonl(path) {
        let Some(role) = d.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        if role != "user" && role != "assistant" {
            continue;
        }
        let content = dict_field(&d, "message").and_then(|m| m.get("content"));
        let texts = all_text_blocks(content, &["text"]);
        if !texts.is_empty() {
            messages.push((role.to_string(), texts.join("\n\n")));
        }
    }
    messages
}

fn first_timestamp(path: &Path) -> Option<f64> {
    let mut seen = 0usize;
    let mut found = None;
    for_each_line_lossy(path, |i, line| {
        if i >= 2000 || seen >= TITLE_SCAN_LINES {
            return false;
        }
        if line.contains("\"file-history-snapshot\"") {
            return true;
        }
        seen += 1;
        if !line.contains("\"timestamp\"") {
            return true;
        }
        if let Ok(d) = serde_json::from_str::<Value>(line) {
            if let Some(ts_str) = d.get("timestamp").and_then(|v| v.as_str()) {
                if let Some(ts) = parse_iso_ts(ts_str) {
                    found = Some(ts);
                    return false;
                }
            }
        }
        true
    });
    found
}

fn find_continues_uuid(line: &str) -> Option<String> {
    let idx = line.find(CLAUDE_CONTINUES_NEEDLE)?;
    let rest = &line[idx + CLAUDE_CONTINUES_NEEDLE.len()..];
    if rest.len() < 37 || rest.as_bytes()[36] != b')' {
        return None;
    }
    let cand = &rest[..36];
    let b = cand.as_bytes();
    let valid = b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b[0..8]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && b[9..13]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && b[14..18]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && b[19..23]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        && b[24..36]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    valid.then(|| cand.to_string())
}

pub fn head_continuation(path: &Path) -> (Option<String>, Option<String>, Option<f64>) {
    let mut explicit: Option<String> = None;
    let mut head_custom_title: Option<String> = None;
    let mut clear_title: Option<String> = None;
    let mut clear_ts: Option<f64> = None;
    let mut saw_real_turn = false;

    for_each_line_lossy(path, |i, line| {
        if i >= CLAUDE_CONTINUES_LINES {
            return false;
        }
        if clear_title.is_none() && line.contains("\"custom-title\"") {
            if let Ok(d) = serde_json::from_str::<Value>(line) {
                if d.get("type").and_then(|v| v.as_str()) == Some("custom-title") {
                    if let Some(t) = as_title(d.get("customTitle")).filter(|s| !s.is_empty()) {
                        head_custom_title = Some(t);
                    }
                    return true;
                }
            }
        }
        if clear_title.is_none()
            && !saw_real_turn
            && (line.contains("\"type\":\"assistant\"") || line.contains("\"type\": \"assistant\""))
        {
            if let Ok(d) = serde_json::from_str::<Value>(line) {
                if d.get("type").and_then(|v| v.as_str()) == Some("assistant") {
                    saw_real_turn = true;
                    return true;
                }
            }
        }
        if !line.contains("\"type\":\"user\"") && !line.contains("\"type\": \"user\"") {
            return true;
        }
        if let Some(uuid) = find_continues_uuid(line) {
            explicit = Some(uuid);
            return false;
        }
        if clear_title.is_none() && !saw_real_turn {
            let Ok(d) = serde_json::from_str::<Value>(line) else {
                return true;
            };
            if d.get("type").and_then(|v| v.as_str()) != Some("user")
                || d.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false)
            {
                return true;
            }
            let content = dict_field(&d, "message").and_then(|m| m.get("content"));
            if let Some(s) = content.and_then(|v| v.as_str()) {
                let stripped = s.trim_start();
                if stripped.starts_with(CLAUDE_CLEAR_PREFIX) {
                    if let Some(ref hct) = head_custom_title {
                        clear_title = Some(hct.clone());
                        clear_ts = d
                            .get("timestamp")
                            .and_then(|v| v.as_str())
                            .and_then(parse_iso_ts);
                    }
                    return true;
                }
                if !stripped.is_empty()
                    && !CLAUDE_NON_MESSAGE_PREFIXES
                        .iter()
                        .any(|p| stripped.starts_with(p))
                {
                    saw_real_turn = true;
                }
            } else {
                let text = extract_text_from_content(content, &["text"]).unwrap_or_default();
                let trimmed = text.trim();
                if !trimmed.is_empty()
                    && !CLAUDE_NON_MESSAGE_PREFIXES
                        .iter()
                        .any(|p| trimmed.starts_with(p))
                {
                    saw_real_turn = true;
                }
            }
        }
        true
    });

    if explicit.is_some() {
        return (explicit, None, None);
    }
    (None, clear_title, clear_ts)
}

pub fn clear_inherited_parent(
    path: &Path,
    clear_title: &str,
    clear_ts: Option<f64>,
) -> Option<String> {
    let title = as_title_str(Some(clear_title))?;
    if title.is_empty()
        || title == "New session"
        || is_seed_restatement(&title)
        || title_says_nothing(&title)
    {
        return None;
    }
    if custom_title(path).as_deref() != Some(title.as_str()) {
        return None;
    }
    let proj_dir = path.parent()?;
    let my_name = path.file_name()?.to_string_lossy().into_owned();
    let my_sid = my_name.trim_end_matches(".jsonl").to_string();
    let my_mtime = file_mtime_secs(path)?;
    let entries = fs::read_dir(proj_dir).ok()?;

    #[derive(PartialEq, PartialOrd)]
    struct Key(f64, i32, f64, String);

    let mut best_key: Option<Key> = None;
    let mut best_sid: Option<String> = None;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".jsonl") || name == my_name {
            continue;
        }
        let cand_path: PathBuf = entry.path();
        let Some(cand_mtime) = file_mtime_secs(&cand_path) else {
            continue;
        };
        if custom_title(&cand_path).as_deref() != Some(title.as_str()) {
            continue;
        }
        if is_empty(&cand_path) {
            continue;
        }
        let (cand_explicit, cand_clear_title, _) = head_continuation(&cand_path);
        let cand_is_clear = cand_explicit.is_some() || cand_clear_title.is_some();
        let cand_start = first_timestamp(&cand_path);
        let cand_sid = name.trim_end_matches(".jsonl").to_string();

        if let (Some(cts), Some(cs)) = (clear_ts, cand_start) {
            if cs > cts {
                continue;
            }
            if (cs - cts).abs() < f64::EPSILON && cand_is_clear && cand_sid >= my_sid {
                continue;
            }
        } else if cand_is_clear && (cand_mtime, &cand_sid) >= (my_mtime, &my_sid) {
            continue;
        }

        let key = Key(
            cand_start.unwrap_or(-1.0),
            if cand_is_clear { 0 } else { 1 },
            cand_mtime,
            cand_sid.clone(),
        );
        if best_key.as_ref().is_none_or(|b| key > *b) {
            best_key = Some(key);
            best_sid = Some(cand_sid);
        }
    }

    best_sid
}
