use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::common::{
    all_text_blocks, dict_field, extract_text_from_content, find_uuid, flatten_whitespace,
    for_each_line_lossy, is_injected_or_pasted, is_judge_prompt, is_trivial_title,
    join_with_fair_budget, parse_iso_ts, read_jsonl, sample_stride, title_or_placeholder,
    truncate_chars, unwrap_openclaw_ctx, StorePaths, CODEX_APPROVAL_PROMPT_PREFIX,
    CONTINUATION_PROMPT_PREFIX, HANDOFF_PROMPT_PREFIX, JUDGE_PROMPT_PREFIX, SEED_PREFIXES,
};
use crate::model::LightRecord;

const LITERAL_SCAN_LIMIT_CODEX: usize = 20000;
const CODEX_META_SCAN_LIMIT: usize = 50;
const MY_REQUEST_MARKER: &str = "## My request:\n";

pub const CODEX_BOILERPLATE_PREFIXES: &[&str] = &[
    "# AGENTS.md",
    "<permissions",
    "<INSTRUCTIONS>",
    "<user_instructions>",
    "<environment_context>",
    "<recommended_plugins>",
    "<external_",
    "# Files mentioned by the user:",
    "# Files pasted by the user:",
    "# Response annotations:",
    "Loading latest updates...",
    "# Context from my IDE setup:",
    "<turn_aborted>",
    "<command-name",
    "[external unsupported block:",
    "<image name=",
    "[Image #",
    CODEX_APPROVAL_PROMPT_PREFIX,
    JUDGE_PROMPT_PREFIX,
    HANDOFF_PROMPT_PREFIX,
    CONTINUATION_PROMPT_PREFIX,
];

fn codex_index(paths: &StorePaths) -> Vec<Value> {
    let mut entries = Vec::new();
    for home in &paths.extra_homes {
        entries.extend(read_jsonl(&home.join(".codex").join("session_index.jsonl")));
    }
    entries.extend(read_jsonl(&paths.codex_home.join("session_index.jsonl")));
    entries
}

pub fn thread_names(paths: &StorePaths) -> HashMap<String, Option<String>> {
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    let mut ts_seen: HashMap<String, i64> = HashMap::new();
    for entry in codex_index(paths) {
        let Some(sid) = entry.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        if sid.is_empty() {
            continue;
        }
        let ts = entry
            .get("updated_at")
            .and_then(|v| v.as_str())
            .and_then(parse_iso_ts)
            .map(|t| t as i64)
            .unwrap_or(0);
        if let Some(&prev) = ts_seen.get(sid) {
            if prev > ts {
                continue;
            }
        }
        ts_seen.insert(sid.to_string(), ts);
        let tname = entry
            .get("thread_name")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        names.insert(sid.to_string(), tname);
    }
    names
}

fn walk_rollout_dir(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_rollout_dir(&path, found);
        } else if meta.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".jsonl") || name.ends_with(".jsonl.zst") {
                found.push(path);
            }
        }
    }
}

pub fn rollout_files(codex_home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    walk_rollout_dir(&codex_home.join("sessions"), &mut found);
    found
}

fn file_mtime_secs(path: &Path) -> Option<f64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    Some(dur.as_secs_f64())
}

fn index_codex_paths(
    candidates: Vec<PathBuf>,
    index: &mut HashMap<String, PathBuf>,
    extra_homes_map: &mut HashMap<String, String>,
    extra_home: Option<&Path>,
) {
    for path in candidates {
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(sid) = find_uuid(fname).map(ToString::to_string) else {
            continue;
        };
        if let Some(prev) = index.get(&sid) {
            if extra_home.is_some() && !extra_homes_map.contains_key(&sid) {
                continue;
            }
            let (Some(m_new), Some(m_prev)) = (file_mtime_secs(&path), file_mtime_secs(prev))
            else {
                continue;
            };
            let prev_name = prev.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if (m_new, fname) <= (m_prev, prev_name) {
                continue;
            }
        }
        index.insert(sid.clone(), path);
        if let Some(eh) = extra_home {
            extra_homes_map.insert(sid, eh.to_string_lossy().into_owned());
        } else {
            extra_homes_map.remove(&sid);
        }
    }
}

pub fn build_path_index(paths: &StorePaths) -> (HashMap<String, PathBuf>, HashMap<String, String>) {
    let mut index = HashMap::new();
    let mut extra_homes_map = HashMap::new();
    index_codex_paths(
        rollout_files(&paths.codex_home),
        &mut index,
        &mut extra_homes_map,
        None,
    );
    for home in &paths.extra_homes {
        let codex_dir = home.join(".codex");
        if codex_dir.is_dir() {
            index_codex_paths(
                rollout_files(&codex_dir),
                &mut index,
                &mut extra_homes_map,
                Some(home),
            );
        }
    }
    (index, extra_homes_map)
}

pub fn rollout_path(paths: &StorePaths, sid: &str) -> Option<PathBuf> {
    build_path_index(paths).0.remove(sid)
}

pub fn session_meta(path: &Path) -> Option<Value> {
    let mut meta = None;
    for_each_line_lossy(path, |i, line| {
        if i >= CODEX_META_SCAN_LIMIT {
            return false;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return true;
        }
        if let Ok(d) = serde_json::from_str::<Value>(trimmed) {
            if d.get("type").and_then(|v| v.as_str()) == Some("session_meta") {
                meta = Some(d);
                return false;
            }
        }
        true
    });
    meta
}

pub fn meta_cwd(meta: Option<&Value>) -> Option<String> {
    dict_field(meta?, "payload")?
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

pub fn light_records(paths: &StorePaths) -> Vec<LightRecord> {
    let names = thread_names(paths);
    let (path_index, extra_map) = build_path_index(paths);
    let mut records = Vec::with_capacity(path_index.len());
    for (sid, path) in path_index {
        let Some(mtime) = file_mtime_secs(&path) else {
            continue;
        };
        let meta = session_meta(&path);
        let mut rec = LightRecord::new("codex", sid.clone(), mtime);
        rec.cwd = meta_cwd(meta.as_ref());
        rec.path = Some(path);
        rec.title = names.get(&sid).cloned().flatten();
        rec.extra_home = extra_map.get(&sid).cloned();
        records.push(rec);
    }
    records
}

pub fn is_boilerplate(text: &str) -> bool {
    CODEX_BOILERPLATE_PREFIXES
        .iter()
        .any(|p| text.starts_with(p))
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

/// Extract `cmd\s*:\s*"((?:[^"\\]|\\.)*)"` matching Python's `re.search`.
fn extract_js_cmd_prop(raw: &str) -> Option<String> {
    let mut pos = 0usize;
    while let Some(rel) = raw[pos..].find("cmd") {
        let idx = pos + rel;
        let mut cursor = idx + 3;
        while let Some(ch) = raw[cursor..].chars().next() {
            if ch.is_whitespace() {
                cursor += ch.len_utf8();
            } else {
                break;
            }
        }
        if !raw[cursor..].starts_with(':') {
            pos = idx + 1;
            continue;
        }
        cursor += 1;
        while let Some(ch) = raw[cursor..].chars().next() {
            if ch.is_whitespace() {
                cursor += ch.len_utf8();
            } else {
                break;
            }
        }
        if !raw[cursor..].starts_with('"') {
            pos = idx + 1;
            continue;
        }
        cursor += 1;
        let content_start = cursor;
        let mut closed = false;
        let mut broken = false;
        while cursor < raw.len() {
            let ch = raw[cursor..].chars().next().unwrap();
            if ch == '"' {
                closed = true;
                break;
            }
            if ch == '\n' {
                broken = true;
                break;
            }
            if ch == '\\' {
                cursor += 1;
                if let Some(next_ch) = raw[cursor..].chars().next() {
                    if next_ch == '\n' {
                        broken = true;
                        break;
                    }
                    cursor += next_ch.len_utf8();
                } else {
                    broken = true;
                    break;
                }
            } else {
                cursor += ch.len_utf8();
            }
        }
        if closed && !broken {
            let inner = &raw[content_start..cursor];
            return Some(
                inner
                    .replace("\\\"", "\"")
                    .replace("\\n", "\n")
                    .replace("\\t", "\t")
                    .replace("\\\\", "\\"),
            );
        }
        pos = idx + 1;
    }
    None
}

pub fn codex_tool_call_text(payload: &serde_json::Map<String, Value>) -> String {
    for key in ["arguments", "input"] {
        let Some(raw) = payload.get(key).and_then(|v| v.as_str()) else {
            continue;
        };
        if raw.trim().is_empty() {
            continue;
        }
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
            let cmd_val = map
                .get("command")
                .filter(|v| !is_python_falsy(v))
                .or_else(|| map.get("cmd"));
            if let Some(cmd) = cmd_val.and_then(|v| v.as_str()) {
                if !cmd.trim().is_empty() {
                    return cmd.trim().to_string();
                }
            }
        }
        if let Some(js_cmd) = extract_js_cmd_prop(raw) {
            return js_cmd;
        }
        return raw.trim().to_string();
    }
    String::new()
}

enum ScanEntry {
    Message {
        role: String,
        text: String,
        is_boilerplate: bool,
    },
    Tool(String),
}

fn codex_scan(path: &Path, limit: usize) -> Vec<ScanEntry> {
    let mut entries = Vec::new();
    for_each_line_lossy(path, |i, line| {
        if i > limit {
            return false;
        }
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if d.get("type").and_then(|v| v.as_str()) != Some("response_item") {
            return true;
        }
        let Some(payload) = dict_field(&d, "payload") else {
            return true;
        };
        let ptype = payload.get("type").and_then(|v| v.as_str());
        if matches!(ptype, Some("function_call" | "custom_tool_call")) {
            let text = codex_tool_call_text(payload).replace('\n', " ");
            if !text.is_empty() {
                entries.push(ScanEntry::Tool(text));
            }
            return true;
        }
        if ptype != Some("message") {
            return true;
        }
        let Some(role) = payload.get("role").and_then(|v| v.as_str()) else {
            return true;
        };
        let Some(raw) = extract_text_from_content(
            payload.get("content"),
            &["input_text", "text", "output_text"],
        ) else {
            return true;
        };
        let unwrapped = unwrap_openclaw_ctx(&raw);
        let mut stripped = unwrapped.trim().to_string();
        if stripped.is_empty() {
            return true;
        }
        if let Some(marker_idx) = stripped.find(MY_REQUEST_MARKER) {
            let trailing = stripped[marker_idx + MY_REQUEST_MARKER.len()..].trim();
            if !trailing.is_empty() {
                stripped = trailing.to_string();
            }
        }
        let bp = is_boilerplate(&stripped);
        entries.push(ScanEntry::Message {
            role: role.to_string(),
            text: stripped.replace('\n', " "),
            is_boilerplate: bp,
        });
        true
    });
    entries
}

fn codex_genuine_messages(
    path: &Path,
    max_messages: usize,
    roles: &[&str],
    scan_limit: usize,
    include_tool_calls: bool,
    skip_boilerplate: bool,
    sample: bool,
) -> Vec<String> {
    let mut texts = Vec::new();
    for entry in codex_scan(path, scan_limit) {
        match entry {
            ScanEntry::Tool(cmd) => {
                if include_tool_calls {
                    texts.push(cmd);
                }
            }
            ScanEntry::Message {
                role,
                text,
                is_boilerplate: bp,
            } => {
                if roles.contains(&role.as_str()) {
                    if skip_boilerplate && bp {
                        continue;
                    }
                    texts.push(text);
                }
            }
        }
    }
    if sample {
        sample_stride(&texts, max_messages)
    } else {
        texts.into_iter().take(max_messages).collect()
    }
}

pub fn rollout_title(path: &Path) -> String {
    let genuine = codex_genuine_messages(
        path,
        5,
        &["user"],
        LITERAL_SCAN_LIMIT_CODEX,
        false,
        true,
        false,
    );
    if !genuine.is_empty() {
        for text in &genuine {
            if !is_trivial_title(text) && !is_injected_or_pasted(text) {
                let flat = flatten_whitespace(text);
                return title_or_placeholder(Some(truncate_chars(&flat, 70)), None);
            }
        }
        let flat = flatten_whitespace(&genuine[0]);
        return title_or_placeholder(Some(truncate_chars(&flat, 70)), None);
    }

    for seed in codex_genuine_messages(
        path,
        200,
        &["user"],
        LITERAL_SCAN_LIMIT_CODEX,
        false,
        false,
        false,
    ) {
        if SEED_PREFIXES.iter().any(|p| seed.starts_with(p)) || is_judge_prompt(&seed) {
            return title_or_placeholder(None, Some(truncate_chars(&seed, 70)));
        }
    }
    "(no title)".to_string()
}

pub fn rollout_snippet(
    paths: &StorePaths,
    sid: &str,
    path_opt: Option<&Path>,
    max_messages: usize,
    max_chars: usize,
) -> String {
    let resolved = path_opt
        .map(PathBuf::from)
        .or_else(|| rollout_path(paths, sid));
    let Some(path) = resolved else {
        return String::new();
    };
    let texts = codex_genuine_messages(
        &path,
        max_messages,
        &["user", "assistant"],
        LITERAL_SCAN_LIMIT_CODEX,
        true,
        true,
        true,
    );
    join_with_fair_budget(&texts, max_chars)
}

pub fn cwd_from_path(path: &Path) -> Option<String> {
    meta_cwd(session_meta(path).as_ref())
}

pub fn parent_thread_id(path: &Path, sid: &str) -> Option<String> {
    let meta = session_meta(path)?;
    let parent = dict_field(&meta, "payload")?
        .get("parent_thread_id")
        .and_then(|v| v.as_str())?;
    if !parent.is_empty() && parent != sid {
        Some(parent.to_string())
    } else {
        None
    }
}

pub fn is_subagent(path: &Path) -> bool {
    let Some(meta) = session_meta(path) else {
        return false;
    };
    let Some(payload) = dict_field(&meta, "payload") else {
        return false;
    };
    payload
        .get("source")
        .and_then(|v| v.as_object())
        .is_some_and(|obj| obj.contains_key("subagent"))
}

pub fn fork_parent(path: &Path, sid: &str) -> Option<String> {
    let parent = parent_thread_id(path, sid)?;
    if is_subagent(path) {
        return None;
    }
    Some(parent)
}

pub fn resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let mut ids: HashSet<String> = thread_names(paths)
        .into_keys()
        .filter(|sid| sid.starts_with(prefix))
        .collect();
    for sid in build_path_index(paths).0.into_keys() {
        if sid.starts_with(prefix) {
            ids.insert(sid);
        }
    }
    let mut sorted: Vec<String> = ids.into_iter().collect();
    sorted.sort();
    sorted
}

pub fn handoff_messages(path: &Path) -> Vec<(String, String)> {
    let mut messages = Vec::new();
    for d in read_jsonl(path) {
        if d.get("type").and_then(|v| v.as_str()) != Some("response_item") {
            continue;
        }
        let Some(payload) = dict_field(&d, "payload") else {
            continue;
        };
        if payload.get("type").and_then(|v| v.as_str()) != Some("message") {
            continue;
        }
        let Some(role) = payload.get("role").and_then(|v| v.as_str()) else {
            continue;
        };
        if role != "user" && role != "assistant" {
            continue;
        }
        let texts = all_text_blocks(
            payload.get("content"),
            &["input_text", "text", "output_text"],
        );
        let text = texts.join("\n\n").trim().to_string();
        if !text.is_empty() && !(role == "user" && is_boilerplate(&text)) {
            messages.push((role.to_string(), text));
        }
    }
    messages
}
