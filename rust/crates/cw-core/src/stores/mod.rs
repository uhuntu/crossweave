pub mod agy;
pub mod claude;
pub mod codex;
pub mod kimi;
pub mod kiro;
pub mod mcode;
pub mod opencode;
pub mod step;
pub mod zcode;

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde_json::Value;

use crate::common::{
    all_text_blocks, dict_field, extract_text_from_content, for_each_line_lossy, is_image_only,
    is_injected_or_pasted, is_seed_restatement, is_trivial_title, list_field, now_epoch_secs,
    relative_time, StorePaths, HANDOFF_PROMPT_PREFIX, TOOLS, TOOL_STARTED_TITLES,
};
use crate::model::{LightRecord, ResolvedRow};

pub const HANDOFF_TITLE_MARK: &str = "(handoff) ";
pub const FORK_TITLE_MARK: &str = "(fork) ";
pub const HANDOFF_MAX_DEPTH: usize = 5;
pub const LAST_MESSAGE_MAX: usize = 400;
const LAST_MESSAGE_WINDOWS: &[u64] = &[16384, 262144, 2_097_152];

pub fn light_records_for_tool(paths: &StorePaths, tool: &str, show_all: bool) -> Vec<LightRecord> {
    match tool {
        "claude" => claude::light_records(paths),
        "codex" => codex::light_records(paths),
        "kimi" => kimi::light_records(paths, show_all),
        "kiro" => kiro::light_records(paths),
        "mcode" => mcode::light_records(paths, show_all),
        "step" => step::step_light_records(paths, show_all),
        "pi" => step::pi_light_records(paths, show_all),
        "opencode" => opencode::light_records(paths, show_all),
        "zcode" => zcode::light_records(paths, show_all),
        "agy" => agy::light_records(paths, show_all),
        _ => Vec::new(),
    }
}

pub fn gather_light_records(
    paths: &StorePaths,
    tool_filter: Option<&str>,
    show_all: bool,
) -> Vec<LightRecord> {
    let tools: Vec<&str> = match tool_filter {
        Some(t) => vec![t],
        None => TOOLS.to_vec(),
    };
    let batches: Vec<Vec<LightRecord>> = tools
        .par_iter()
        .map(|tool| light_records_for_tool(paths, tool, show_all))
        .collect();
    batches.into_iter().flatten().collect()
}

pub fn snippet_for(paths: &StorePaths, r: &LightRecord) -> String {
    match r.tool.as_str() {
        "claude" => r
            .path
            .as_deref()
            .map(|p| claude::snippet(p, 12, 800))
            .unwrap_or_default(),
        "codex" => codex::rollout_snippet(paths, &r.id, r.path.as_deref(), 12, 800),
        "step" | "pi" => r
            .path
            .as_deref()
            .map(|p| step::step_snippet(p, 12, 800))
            .unwrap_or_default(),
        "opencode" => opencode::snippet(paths, &r.id, 12, 800),
        "zcode" => zcode::snippet(paths, &r.id, 12, 800),
        "agy" => agy::snippet(paths, &r.id, 12, 800),
        "kiro" => r
            .path
            .as_deref()
            .map(|p| kiro::snippet(p, 12, 800))
            .unwrap_or_default(),
        "mcode" => r
            .path
            .as_deref()
            .map(|p| mcode::snippet(p, 12, 800))
            .unwrap_or_default(),
        "kimi" => r
            .dir
            .as_deref()
            .map(|d| kimi::snippet(d, 12, 800))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

pub fn resolve_tool(paths: &StorePaths, tool: &str, prefix: &str) -> Vec<String> {
    match tool {
        "claude" => claude::resolve(paths, prefix),
        "codex" => codex::resolve(paths, prefix),
        "kimi" => kimi::resolve(paths, prefix),
        "kiro" => kiro::resolve(paths, prefix),
        "mcode" => mcode::resolve(paths, prefix),
        "step" => step::step_resolve(paths, prefix),
        "pi" => step::pi_resolve(paths, prefix),
        "opencode" => opencode::resolve(paths, prefix),
        "zcode" => zcode::resolve(paths, prefix),
        "agy" => agy::resolve(paths, prefix),
        _ => Vec::new(),
    }
}

pub fn resolve_any_id(paths: &StorePaths, prefix: &str) -> Vec<(String, String)> {
    let per_tool: Vec<Vec<(String, String)>> = TOOLS
        .par_iter()
        .map(|tool| {
            resolve_tool(paths, tool, prefix)
                .into_iter()
                .map(|sid| ((*tool).to_string(), sid))
                .collect()
        })
        .collect();
    per_tool.into_iter().flatten().collect()
}

pub fn session_cwd(paths: &StorePaths, tool: &str, sid: &str) -> Option<String> {
    match tool {
        "claude" => claude::session_cwd(paths, sid),
        "codex" => codex::rollout_path(paths, sid).and_then(|p| codex::cwd_from_path(&p)),
        "kimi" => kimi::session_cwd(paths, sid),
        "step" => step::step_session_cwd(paths, sid),
        "pi" => step::pi_session_cwd(paths, sid),
        "opencode" => opencode::session_cwd(paths, sid),
        "zcode" => zcode::session_cwd(paths, sid),
        "agy" => agy::session_cwd(paths, sid),
        "kiro" => kiro::session_cwd(paths, sid),
        "mcode" => mcode::session_cwd(paths, sid),
        _ => None,
    }
}

pub fn find_record(paths: &StorePaths, tool: &str, sid: &str) -> Option<LightRecord> {
    match tool {
        "claude" => claude::light_records(paths)
            .into_iter()
            .find(|r| r.id == sid),
        "codex" => {
            let (mut path_idx, extra_map) = codex::build_path_index(paths);
            let path = path_idx.remove(sid)?;
            let title = codex::thread_names(paths).remove(sid).flatten();
            let mut rec = LightRecord::new("codex", sid.to_string(), 0.0);
            rec.cwd = codex::cwd_from_path(&path);
            rec.path = Some(path);
            rec.title = title;
            rec.extra_home = extra_map.get(sid).cloned();
            Some(rec)
        }
        "kimi" => kimi::record_by_id(paths, sid),
        "kiro" => kiro::light_records(paths).into_iter().find(|r| r.id == sid),
        "mcode" => mcode::light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid),
        "step" => step::step_light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid),
        "pi" => step::pi_light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid),
        "opencode" => opencode::record_by_id(paths, sid),
        "zcode" => zcode::record_by_id(paths, sid),
        "agy" => agy::record_by_id(paths, sid),
        _ => None,
    }
}

pub fn without_inherited_mark(title: &str) -> &str {
    for mark in [HANDOFF_TITLE_MARK, FORK_TITLE_MARK] {
        if let Some(rest) = title.strip_prefix(mark) {
            return rest;
        }
    }
    title
}

/// Match `^Continue the work from this (\w+) session \(([^)\s]+)\)` at start of `text`.
fn parse_handoff_seed(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix(HANDOFF_PROMPT_PREFIX)?;
    let mut tool_end = 0usize;
    for (idx, ch) in rest.char_indices() {
        if ch.is_alphanumeric() || ch == '_' {
            tool_end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if tool_end == 0 {
        return None;
    }
    let tool = &rest[..tool_end];
    let after_tool = rest[tool_end..].strip_prefix(" session (")?;
    let close_paren = after_tool.find(')')?;
    let sid = &after_tool[..close_paren];
    if sid.is_empty() || sid.chars().any(char::is_whitespace) {
        return None;
    }
    Some((tool.to_string(), sid.to_string()))
}

fn handoff_seed_texts(tool: &str, d: &Value) -> Vec<String> {
    let kind = d.get("type").and_then(|v| v.as_str());
    match tool {
        "claude" => {
            if !matches!(kind, Some("user" | "assistant")) {
                return Vec::new();
            }
            let content = dict_field(d, "message").and_then(|m| m.get("content"));
            all_text_blocks(content, &["text"])
        }
        "codex" => {
            if kind != Some("response_item") {
                return Vec::new();
            }
            let Some(payload) = dict_field(d, "payload") else {
                return Vec::new();
            };
            if payload.get("type").and_then(|v| v.as_str()) != Some("message") {
                return Vec::new();
            }
            if !matches!(
                payload.get("role").and_then(|v| v.as_str()),
                Some("user" | "assistant")
            ) {
                return Vec::new();
            }
            all_text_blocks(
                payload.get("content"),
                &["input_text", "text", "output_text"],
            )
        }
        "step" | "pi" => {
            if kind != Some("message") {
                return Vec::new();
            }
            let Some(message) = dict_field(d, "message") else {
                return Vec::new();
            };
            if !matches!(
                message.get("role").and_then(|v| v.as_str()),
                Some("user" | "assistant")
            ) {
                return Vec::new();
            }
            all_text_blocks(message.get("content"), &["text"])
        }
        "kiro" => {
            let Some(payload) = dict_field(d, "payload") else {
                return Vec::new();
            };
            if !matches!(
                payload.get("type").and_then(|v| v.as_str()),
                Some("user" | "assistant")
            ) {
                return Vec::new();
            }
            all_text_blocks(payload.get("content"), &["text"])
        }
        "mcode" => {
            let Some(message) = dict_field(d, "message") else {
                return Vec::new();
            };
            if !matches!(
                message.get("role").and_then(|v| v.as_str()),
                Some("user" | "assistant")
            ) {
                return Vec::new();
            }
            all_text_blocks(message.get("content"), &["text"])
        }
        "opencode" | "zcode" => Vec::new(),
        _ => {
            if kind == Some("turn.prompt") {
                return all_text_blocks(d.get("input"), &["text"]);
            }
            if kind == Some("context.append_loop_event") {
                if let Some(event) = dict_field(d, "event") {
                    if event.get("type").and_then(|v| v.as_str()) == Some("content.part") {
                        let part = event.get("part").cloned().unwrap_or(Value::Null);
                        let arr = Value::Array(vec![part]);
                        return all_text_blocks(Some(&arr), &["text"]);
                    }
                }
            }
            Vec::new()
        }
    }
}

pub fn handoff_source_from_path(path: &Path, tool: &str) -> Option<(String, String)> {
    let limit = 200usize;
    let raw_cap = limit.max(2000);
    let mut seen = 0usize;
    let mut found = None;

    for_each_line_lossy(path, |i, line| {
        if i >= raw_cap || seen >= limit {
            return false;
        }
        if tool == "claude" && line.contains("\"file-history-snapshot\"") {
            return true;
        }
        seen += 1;
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        let mut texts = handoff_seed_texts(tool, &d);
        if texts.is_empty() {
            return true;
        }
        texts.retain(|t| !t.trim().is_empty());
        for t in &mut texts {
            *t = t.trim_start().to_string();
        }
        if tool == "codex" {
            texts.retain(|t| {
                t.starts_with(HANDOFF_PROMPT_PREFIX)
                    || !codex::CODEX_BOILERPLATE_PREFIXES
                        .iter()
                        .any(|p| t.starts_with(p))
            });
        }
        if texts.is_empty() {
            return true;
        }
        for t in &texts {
            if let Some(hit) = parse_handoff_seed(t) {
                found = Some(hit);
                return false;
            }
        }
        false
    });

    found
}

fn transcript_path(paths: &StorePaths, r: &LightRecord) -> Option<PathBuf> {
    if matches!(r.tool.as_str(), "kiro" | "mcode") {
        return r.path.as_ref().map(|d| d.join("messages.jsonl"));
    }
    if let Some(ref p) = r.path {
        return Some(p.clone());
    }
    match r.tool.as_str() {
        "claude" | "step" | "pi" | "zcode" | "opencode" | "agy" => None,
        "codex" => codex::rollout_path(paths, &r.id),
        "kimi" => r.dir.as_ref().map(|d| kimi::wire_path(d)),
        _ => None,
    }
}

pub fn handoff_source_of(paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
    if r.tool == "opencode" {
        let first = opencode::first_user_text(paths, &r.id);
        return parse_handoff_seed(first.trim_start());
    }
    if r.tool == "agy" {
        let first = agy::first_user_text(paths, &r.id);
        return parse_handoff_seed(first.trim_start());
    }
    if r.tool == "zcode" {
        let first = zcode::first_user_text(paths, &r.id);
        return parse_handoff_seed(first.trim_start());
    }
    let path = transcript_path(paths, r)?;
    handoff_source_from_path(&path, &r.tool)
}

pub fn session_parents(paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
    let mut parents = Vec::new();
    if let Some(src) = handoff_source_of(paths, r) {
        parents.push(src);
    }
    if r.tool == "claude" {
        if let Some(ref path) = r.path {
            let (prior, clear_title, clear_ts) = claude::head_continuation(path);
            if let Some(prior_id) = prior {
                if let Some(parent_dir) = path.parent() {
                    if parent_dir.join(format!("{prior_id}.jsonl")).exists() {
                        parents.push(("claude".to_string(), prior_id));
                    }
                }
            } else if let Some(ct) = clear_title {
                if let Some(inferred) = claude::clear_inherited_parent(path, &ct, clear_ts) {
                    parents.push(("claude".to_string(), inferred));
                }
            }
        }
    }
    if r.tool == "codex" {
        let path_opt = r.path.clone().or_else(|| codex::rollout_path(paths, &r.id));
        if let Some(path) = path_opt {
            if let Some(fork) = codex::fork_parent(&path, &r.id) {
                parents.push(("codex".to_string(), fork));
            }
        }
    }
    parents
}

pub fn link_groups(
    paths: &StorePaths,
    records: &[&LightRecord],
) -> HashMap<(String, String), usize> {
    // Precompute parents in parallel using rayon so large listings stay snappy.
    let all_parents: Vec<Vec<(String, String)>> = records
        .par_iter()
        .map(|r| session_parents(paths, r))
        .collect();

    let mut parent: HashMap<(String, String), (String, String)> = HashMap::new();

    fn find(
        parent: &mut HashMap<(String, String), (String, String)>,
        mut k: (String, String),
    ) -> (String, String) {
        parent.entry(k.clone()).or_insert_with(|| k.clone());
        loop {
            let p = parent[&k].clone();
            if p == k {
                return k;
            }
            let gp = parent[&p].clone();
            parent.insert(k.clone(), gp.clone());
            k = p;
        }
    }

    for (r, parents) in records.iter().zip(all_parents) {
        let me = find(&mut parent, (r.tool.clone(), r.id.clone()));
        for (ptool, pid) in parents {
            let other = find(&mut parent, (ptool, pid));
            if other != me {
                parent.insert(other, me.clone());
            }
        }
    }

    let mut roots: HashMap<(String, String), usize> = HashMap::new();
    let mut out = HashMap::new();
    for r in records {
        let key = (r.tool.clone(), r.id.clone());
        let root = find(&mut parent, key.clone());
        let next_idx = roots.len();
        let gid = *roots.entry(root).or_insert(next_idx);
        out.insert(key, gid);
    }
    out
}

fn has_user_title(paths: &StorePaths, r: &LightRecord) -> bool {
    match r.tool.as_str() {
        "claude" => r.path.as_deref().and_then(claude::custom_title).is_some(),
        "step" | "pi" => r
            .path
            .as_deref()
            .and_then(step::step_display_name)
            .is_some(),
        "kimi" => r.dir.as_deref().is_some_and(kimi::has_custom_title),
        "agy" => agy::has_custom_title(paths, &r.id),
        "zcode" => zcode::has_custom_title(paths, &r.id),
        "mcode" => mcode::has_custom_title(paths, &r.id),
        _ => false,
    }
}

pub fn resolve_title_and_cwd(
    paths: &StorePaths,
    r: &LightRecord,
    depth: usize,
) -> (String, String) {
    let (mut title, cwd_opt) = match r.tool.as_str() {
        "step" | "pi" => {
            let t = r
                .path
                .as_deref()
                .map(step::step_title_with_name)
                .unwrap_or_else(|| "(no title)".to_string());
            (t, r.cwd.clone())
        }
        "claude" => {
            if let Some(ref p) = r.path {
                claude::title_and_cwd(p, r.cwd.as_deref())
            } else {
                ("(no title)".to_string(), r.cwd.clone())
            }
        }
        "codex" => {
            let t = r
                .title
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    r.path
                        .as_deref()
                        .map(codex::rollout_title)
                        .or_else(|| {
                            codex::rollout_path(paths, &r.id).map(|p| codex::rollout_title(&p))
                        })
                        .unwrap_or_else(|| "(no title)".to_string())
                });
            let c = r
                .cwd
                .clone()
                .or_else(|| r.path.as_deref().and_then(codex::cwd_from_path))
                .or_else(|| {
                    codex::rollout_path(paths, &r.id).and_then(|p| codex::cwd_from_path(&p))
                });
            (t, c)
        }
        "zcode" | "opencode" | "agy" => (
            r.title
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("(no title)")
                .to_string(),
            r.cwd.clone(),
        ),
        "kiro" => {
            let t = r
                .path
                .as_deref()
                .and_then(kiro::title)
                .unwrap_or_else(|| "(no title)".to_string());
            (t, r.cwd.clone())
        }
        "mcode" => {
            // The runtime own titler keeps the stored title current, and the
            // light record normalized it on the way in.
            let t = r
                .title
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("(no title)")
                .to_string();
            (t, r.cwd.clone())
        }
        _ => {
            let t = r
                .dir
                .as_deref()
                .map(kimi::title)
                .unwrap_or_else(|| "(no title)".to_string());
            (t, r.cwd.clone())
        }
    };
    let cwd_show = cwd_opt.unwrap_or_else(|| "?".to_string());

    let has_stored_topic_title = match r.tool.as_str() {
        "codex" | "mcode" => r.title.as_deref().is_some_and(|s| !s.is_empty()),
        "kiro" => r.path.as_deref().and_then(kiro::stored_title).is_some(),
        _ => false,
    };
    let own_topic_title = has_stored_topic_title
        && title != "(no title)"
        && !is_trivial_title(&title)
        && !title.starts_with(HANDOFF_PROMPT_PREFIX)
        && !is_seed_restatement(&title);

    if depth < HANDOFF_MAX_DEPTH && !own_topic_title && !has_user_title(paths, r) {
        if let Some((src_tool, src_id)) = handoff_source_of(paths, r) {
            if let Some(src_rec) = find_record(paths, &src_tool, &src_id) {
                let (src_title, _) = resolve_title_and_cwd(paths, &src_rec, depth + 1);
                let clean = without_inherited_mark(&src_title);
                if clean != "(no title)" && !TOOL_STARTED_TITLES.contains(&clean) {
                    title = format!("{HANDOFF_TITLE_MARK}{clean}");
                }
            }
        }
    }

    if title == "(no title)" && r.tool == "codex" && depth < HANDOFF_MAX_DEPTH {
        let path_opt = r.path.clone().or_else(|| codex::rollout_path(paths, &r.id));
        if let Some(parent_id) = path_opt.and_then(|p| codex::parent_thread_id(&p, &r.id)) {
            if let Some(parent_row) = find_record(paths, "codex", &parent_id) {
                let (p_title, _) = resolve_title_and_cwd(paths, &parent_row, depth + 1);
                let clean = without_inherited_mark(&p_title);
                if clean != "(no title)" && !TOOL_STARTED_TITLES.contains(&clean) {
                    title = format!("{FORK_TITLE_MARK}{clean}");
                }
            }
        }
    }

    (title, cwd_show)
}

pub fn resolve_row(paths: &StorePaths, r: &LightRecord) -> ResolvedRow {
    resolve_row_at(paths, r, now_epoch_secs())
}

pub fn resolve_row_at(paths: &StorePaths, r: &LightRecord, now: f64) -> ResolvedRow {
    let (title, cwd) = resolve_title_and_cwd(paths, r, 0);
    ResolvedRow {
        tool: r.tool.clone(),
        full_id: r.id.clone(),
        when: relative_time(r.ts, now),
        short_id: ResolvedRow::short_id_for(&r.id),
        cwd,
        title,
    }
}

pub fn is_tool_started(paths: &StorePaths, r: &LightRecord, title: &str) -> bool {
    if r.tool == "codex" {
        let is_sub = r
            .path
            .as_deref()
            .map(codex::is_subagent)
            .unwrap_or_else(|| {
                codex::rollout_path(paths, &r.id)
                    .map(|p| codex::is_subagent(&p))
                    .unwrap_or(false)
            });
        if is_sub {
            return true;
        }
    }
    TOOL_STARTED_TITLES.contains(&title)
}

pub fn is_tool_started_row(
    paths: &StorePaths,
    row: &ResolvedRow,
    rec: Option<&LightRecord>,
) -> bool {
    if row.tool == "codex" {
        let is_sub = rec
            .and_then(|r| r.path.as_deref())
            .map(codex::is_subagent)
            .unwrap_or_else(|| {
                codex::rollout_path(paths, &row.full_id)
                    .map(|p| codex::is_subagent(&p))
                    .unwrap_or(false)
            });
        if is_sub {
            return true;
        }
    }
    TOOL_STARTED_TITLES.contains(&row.title.as_str())
}

pub fn session_turns(paths: &StorePaths, r: &LightRecord) -> Option<usize> {
    match r.tool.as_str() {
        "kiro" => r.path.as_deref().and_then(kiro::turn_count),
        "mcode" => r.path.as_deref().and_then(mcode::turn_count),
        "zcode" => zcode::session_turns(paths, &r.id),
        "opencode" => opencode::session_turns(paths, &r.id),
        "agy" => agy::session_turns(paths, &r.id),
        _ => {
            let (path, marker, exclude): (PathBuf, &[u8], Option<&[u8]>) = match r.tool.as_str() {
                "kimi" => (
                    r.dir.as_deref().map(kimi::wire_path)?,
                    b"\"turn.prompt\"",
                    None,
                ),
                "claude" => (
                    r.path.clone()?,
                    b"\"type\":\"user\"",
                    Some(b"\"tool_result\""),
                ),
                "codex" | "step" | "pi" => (r.path.clone()?, b"\"role\":\"user\"", None),
                _ => return None,
            };
            let is_zst = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("zst"));
            let mut turns = 0usize;
            if is_zst {
                let marker_str = std::str::from_utf8(marker).ok()?;
                let exclude_str = exclude.and_then(|e| std::str::from_utf8(e).ok());
                for_each_line_lossy(&path, |_, line| {
                    if line.contains(marker_str) && !exclude_str.is_some_and(|ex| line.contains(ex))
                    {
                        turns += 1;
                    }
                    true
                });
            } else {
                let file = File::open(&path).ok()?;
                let mut reader = BufReader::with_capacity(64 * 1024, file);
                let mut buf = Vec::with_capacity(4096);
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf) {
                        Ok(0) => break,
                        Ok(_) => {
                            if contains_bytes(&buf, marker)
                                && !exclude.is_some_and(|ex| contains_bytes(&buf, ex))
                            {
                                turns += 1;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            (turns > 0).then_some(turns)
        }
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn tail_lines(path: &Path, window: u64) -> Vec<Vec<u8>> {
    let Ok(mut fh) = File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = fh.metadata() else {
        return Vec::new();
    };
    let size = meta.len();
    let offset = size.saturating_sub(window);
    if fh.seek(SeekFrom::Start(offset)).is_err() {
        return Vec::new();
    }
    let mut chunk = Vec::new();
    if fh.read_to_end(&mut chunk).is_err() {
        return Vec::new();
    }
    chunk
        .split(|&b| b == b'\n')
        .rev()
        .filter(|line| line.iter().any(|b| !b.is_ascii_whitespace()))
        .map(|line| line.to_vec())
        .collect()
}

fn last_text_from_record(tool: &str, d: &Value) -> Option<String> {
    let kind = d.get("type").and_then(|v| v.as_str());
    match tool {
        "step" | "pi" => {
            if kind != Some("message") {
                return None;
            }
            let message = d.get("message").filter(|v| v.is_object())?;
            let role = message.get("role").and_then(|v| v.as_str())?;
            if role != "user" && role != "assistant" {
                return None;
            }
            step::step_message_text(message)
        }
        "claude" => {
            if !matches!(kind, Some("user" | "assistant")) {
                return None;
            }
            if d.get("isApiErrorMessage")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                return None;
            }
            let msg = dict_field(d, "message")?;
            if msg.get("model").and_then(|v| v.as_str()) == Some("<synthetic>") {
                return None;
            }
            extract_text_from_content(msg.get("content"), &["text"])
        }
        "codex" => {
            if kind != Some("response_item") {
                return None;
            }
            let payload = dict_field(d, "payload")?;
            if payload.get("type").and_then(|v| v.as_str()) != Some("message") {
                return None;
            }
            extract_text_from_content(
                payload.get("content"),
                &["output_text", "input_text", "text"],
            )
        }
        _ => {
            if kind == Some("turn.prompt") {
                for block in list_field(d, "input") {
                    if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                        return block
                            .get("text")
                            .and_then(|v| v.as_str())
                            .map(ToString::to_string);
                    }
                }
                return None;
            }
            if kind == Some("context.append_loop_event") {
                let event = dict_field(d, "event")?;
                if event.get("type").and_then(|v| v.as_str()) != Some("content.part") {
                    return None;
                }
                let part = event.get("part")?.as_object()?;
                let ptype = part.get("type").and_then(|v| v.as_str())?;
                if ptype == "text" || ptype == "think" {
                    return part
                        .get("text")
                        .or_else(|| part.get("think"))
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                }
            }
            None
        }
    }
}

fn is_md_table_rule(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    let inner = t.strip_prefix('|').unwrap_or(t);
    let mut parts: Vec<&str> = inner.split('|').collect();
    if parts.len() < 2 {
        return false;
    }
    let last = parts.pop().unwrap_or("");
    let is_rule_cell = |c: &str, allow_empty: bool| -> bool {
        let s = c.trim();
        if s.is_empty() {
            return allow_empty;
        }
        let core = s.strip_prefix(':').unwrap_or(s);
        let core = core.strip_suffix(':').unwrap_or(core);
        core.len() >= 3 && core.bytes().all(|b| b == b'-')
    };
    let is_last_cell = |c: &str| -> bool {
        let s = c.trim();
        if s.is_empty() {
            return true;
        }
        let core = s.strip_prefix(':').unwrap_or(s);
        let core = core.strip_suffix(':').unwrap_or(core);
        !core.is_empty() && core.bytes().all(|b| b == b'-')
    };
    parts.into_iter().all(|c| is_rule_cell(c, false)) && is_last_cell(last)
}

fn is_md_fence(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("```") || t.starts_with("~~~")
}

fn strip_md_heading(line: &str) -> &str {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let after = &trimmed[hashes..];
        let after_ws = after.trim_start_matches([' ', '\t']);
        if after_ws.len() < after.len() {
            return after_ws;
        }
    }
    line
}

fn replace_md_links(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close_bracket) = after_open.find(']') {
            let label = &after_open[..close_bracket];
            let after_bracket = &after_open[close_bracket + 1..];
            if !label.is_empty() && !label.contains('\n') && after_bracket.starts_with('(') {
                if let Some(close_paren) = after_bracket[1..].find(')') {
                    let target = &after_bracket[1..1 + close_paren];
                    if !target.contains('\n') {
                        out.push_str(label);
                        rest = &after_bracket[1 + close_paren + 1..];
                        continue;
                    }
                }
            }
        }
        out.push('[');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

pub fn preview_text(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.lines() {
        if is_md_table_rule(line) || is_md_fence(line) {
            continue;
        }
        let h = strip_md_heading(line);
        let l = replace_md_links(h);
        let stripped = l.replace("**", "").replace('`', "").replace('|', " ");
        lines.push(stripped);
    }
    let joined = lines.join(" ");
    let mut flat = String::with_capacity(joined.len());
    for word in joined.split_whitespace() {
        if !flat.is_empty() {
            flat.push(' ');
        }
        flat.push_str(word);
    }
    flat.chars().take(LAST_MESSAGE_MAX).collect()
}

pub fn session_last_message(paths: &StorePaths, r: &LightRecord) -> Option<String> {
    let direct = match r.tool.as_str() {
        "zcode" => Some(zcode::last_message(paths, &r.id)),
        "opencode" => Some(opencode::last_message(paths, &r.id)),
        "kiro" => Some(r.path.as_deref().and_then(kiro::last_message)),
        "mcode" => Some(r.path.as_deref().and_then(mcode::last_message)),
        "agy" => Some(agy::last_message(paths, &r.id)),
        _ => None,
    };
    if let Some(maybe_last) = direct {
        let last = maybe_last?;
        let p = preview_text(&last);
        return (!p.is_empty()).then_some(p);
    }

    let path = transcript_path(paths, r)?;
    let Ok(meta) = std::fs::metadata(&path) else {
        return None;
    };
    let size = meta.len();
    for &window in LAST_MESSAGE_WINDOWS {
        for raw in tail_lines(&path, window) {
            let line = String::from_utf8_lossy(&raw);
            let Ok(d) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if !d.is_object() {
                continue;
            }
            let Some(text) = last_text_from_record(&r.tool, &d) else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            if is_image_only(&text) || is_injected_or_pasted(&text) {
                continue;
            }
            let p = preview_text(&text);
            if !p.is_empty() {
                return Some(p);
            }
            return None;
        }
        if window >= size {
            break;
        }
    }
    None
}

pub fn session_messages(paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
    match r.tool.as_str() {
        "claude" => r
            .path
            .as_deref()
            .map(claude::handoff_messages)
            .unwrap_or_default(),
        "codex" => r
            .path
            .clone()
            .or_else(|| codex::rollout_path(paths, &r.id))
            .as_deref()
            .map(codex::handoff_messages)
            .unwrap_or_default(),
        "step" | "pi" => r
            .path
            .as_deref()
            .map(step::step_handoff_messages)
            .unwrap_or_default(),
        "opencode" => opencode::handoff_messages(paths, &r.id),
        "kimi" => r
            .dir
            .as_deref()
            .map(kimi::handoff_messages)
            .unwrap_or_default(),
        "zcode" => zcode::handoff_messages(paths, &r.id),
        "agy" => agy::handoff_messages(paths, &r.id),
        "kiro" => r
            .path
            .as_deref()
            .map(kiro::handoff_messages)
            .unwrap_or_default(),
        "mcode" => r
            .path
            .as_deref()
            .map(mcode::handoff_messages)
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub fn session_handoff_details(
    paths: &StorePaths,
    tool: &str,
    sid: &str,
) -> Option<(Option<String>, String)> {
    if !TOOLS.contains(&tool) {
        return None;
    }
    let (cwd, messages) = match tool {
        "claude" => {
            let rec = claude::light_records(paths)
                .into_iter()
                .find(|r| r.id == sid)?;
            let path = rec.path?;
            let (_, cwd) = claude::title_and_cwd(&path, rec.cwd.as_deref());
            (cwd, claude::handoff_messages(&path))
        }
        "codex" => {
            let path = codex::rollout_path(paths, sid)?;
            let cwd = codex::cwd_from_path(&path);
            (cwd, codex::handoff_messages(&path))
        }
        "step" => {
            let rec = step::step_light_records(paths, true)
                .into_iter()
                .find(|r| r.id == sid)?;
            let path = rec.path?;
            (rec.cwd, step::step_handoff_messages(&path))
        }
        "pi" => {
            let rec = step::pi_light_records(paths, true)
                .into_iter()
                .find(|r| r.id == sid)?;
            let path = rec.path?;
            (rec.cwd, step::step_handoff_messages(&path))
        }
        "opencode" => {
            let cwd = opencode::session_cwd(paths, sid);
            if cwd.is_none() && !opencode::resolve(paths, sid).iter().any(|x| x == sid) {
                return None;
            }
            (cwd, opencode::handoff_messages(paths, sid))
        }
        "agy" => {
            let cwd = agy::session_cwd(paths, sid);
            if cwd.is_none() && !agy::resolve(paths, sid).iter().any(|x| x == sid) {
                return None;
            }
            (cwd, agy::handoff_messages(paths, sid))
        }
        "zcode" => {
            let rec = zcode::record_by_id(paths, sid)?;
            (rec.cwd, zcode::handoff_messages(paths, sid))
        }
        "kiro" => {
            let rec = kiro::light_records(paths)
                .into_iter()
                .find(|r| r.id == sid)?;
            let path = rec.path?;
            (rec.cwd, kiro::handoff_messages(&path))
        }
        "mcode" => {
            let rec = mcode::light_records(paths, true)
                .into_iter()
                .find(|r| r.id == sid)?;
            let path = rec.path?;
            (rec.cwd, mcode::handoff_messages(&path))
        }
        "kimi" => {
            let rec = kimi::record_by_id(paths, sid)?;
            let dir = rec.dir?;
            (rec.cwd, kimi::handoff_messages(&dir))
        }
        _ => return None,
    };

    let mut sections = vec![
        format!("# Crossweave handoff from {tool}\n"),
        format!("Source session: `{sid}`\n"),
    ];
    for (role, text) in &messages {
        let role_title = titlecase_ascii(role);
        sections.push(format!("## {role_title}\n\n{}\n", text.trim()));
    }
    if messages.is_empty() {
        sections.push("_No textual user or assistant messages were found._\n".to_string());
    }
    Some((cwd, sections.join("\n")))
}

fn titlecase_ascii(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_text_strips_markdown() {
        let md = "### Heading\nSee [utils.py](file:///a/b.py) and `code` **bold**\n| a | b |\n|---|---|\n| 1 | 2 |\n```rust\nfn x() {}\n```";
        assert_eq!(
            preview_text(md),
            "Heading See utils.py and code bold a b 1 2 fn x() {}"
        );
    }

    #[test]
    fn handoff_seed_parsing() {
        assert_eq!(
            parse_handoff_seed("Continue the work from this codex session (019eb5f4-abc). Read"),
            Some(("codex".into(), "019eb5f4-abc".into()))
        );
        assert_eq!(parse_handoff_seed("hello world"), None);
    }

    #[test]
    fn kiro_mcode_zcode_handoff_grouping() {
        let base = std::env::temp_dir().join(format!(
            "cw-handoff-group-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let paths = StorePaths::for_home(&base);

        // 1. kiro session handed off from codex
        let kiro_dir = base.join("kiro_sess");
        std::fs::create_dir_all(&kiro_dir).unwrap();
        std::fs::write(
            kiro_dir.join("messages.jsonl"),
            concat!(
                "{\"payload\":{\"type\":\"user\",\"content\":\"Continue the work from this codex session (codex-1). Read the export.\"}}\n",
                "{\"payload\":{\"type\":\"assistant\",\"content\":\"On it.\"}}\n"
            ),
        )
        .unwrap();
        let mut kiro_rec = LightRecord::new("kiro", "sess_kiro_1", 200.0);
        kiro_rec.path = Some(kiro_dir);

        // 2. mcode session handed off from kiro
        let mcode_dir = base.join("mcode_sess");
        std::fs::create_dir_all(&mcode_dir).unwrap();
        std::fs::write(
            mcode_dir.join("messages.jsonl"),
            concat!(
                "{\"message_id\":\"m1\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Continue the work from this kiro session (sess_kiro_1). Read the export.\"}]}}\n",
                "{\"message_id\":\"m2\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Continuing.\"}]}}\n"
            ),
        )
        .unwrap();
        let mut mcode_rec = LightRecord::new("mcode", "mvs_1", 300.0);
        mcode_rec.path = Some(mcode_dir);

        // 3. zcode session handed off from mcode
        std::fs::create_dir_all(paths.zcode_db.parent().unwrap()).unwrap();
        let con = rusqlite::Connection::open(&paths.zcode_db).unwrap();
        con.execute_batch(
            "CREATE TABLE session (id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, parent_id TEXT);
             CREATE TABLE message (id TEXT, session_id TEXT, sequence INTEGER, data TEXT);
             CREATE TABLE part (id TEXT, session_id TEXT, message_id TEXT, sequence INTEGER, data TEXT);
             INSERT INTO session VALUES ('z-1', '/tmp', '', 400000, 400000, NULL);
             INSERT INTO message VALUES ('msg-1', 'z-1', 1, '{\"role\":\"user\"}');
             INSERT INTO part VALUES ('p-1', 'z-1', 'msg-1', 1, '{\"type\":\"text\",\"text\":\"Continue the work from this mcode session (mvs_1). Read the export.\"}');",
        )
        .unwrap();
        let zcode_rec = LightRecord::new("zcode", "z-1", 400.0);

        // 4. unrelated kiro session (handoff text only in 2nd message should not link)
        let kiro_other_dir = base.join("kiro_other");
        std::fs::create_dir_all(&kiro_other_dir).unwrap();
        std::fs::write(
            kiro_other_dir.join("messages.jsonl"),
            concat!(
                "{\"payload\":{\"type\":\"user\",\"content\":\"normal opening prompt\"}}\n",
                "{\"payload\":{\"type\":\"user\",\"content\":\"Continue the work from this codex session (codex-1).\"}}\n"
            ),
        )
        .unwrap();
        let mut kiro_other = LightRecord::new("kiro", "sess_kiro_other", 500.0);
        kiro_other.path = Some(kiro_other_dir);

        let codex_rec = LightRecord::new("codex", "codex-1", 100.0);

        assert_eq!(
            handoff_source_of(&paths, &kiro_rec),
            Some(("codex".into(), "codex-1".into()))
        );
        assert_eq!(
            handoff_source_of(&paths, &mcode_rec),
            Some(("kiro".into(), "sess_kiro_1".into()))
        );
        assert_eq!(
            handoff_source_of(&paths, &zcode_rec),
            Some(("mcode".into(), "mvs_1".into()))
        );
        assert_eq!(handoff_source_of(&paths, &kiro_other), None);

        let recs = [&zcode_rec, &mcode_rec, &kiro_rec, &codex_rec, &kiro_other];
        let groups = link_groups(&paths, &recs);
        let g_codex = groups[&("codex".into(), "codex-1".into())];
        assert_eq!(groups[&("kiro".into(), "sess_kiro_1".into())], g_codex);
        assert_eq!(groups[&("mcode".into(), "mvs_1".into())], g_codex);
        assert_eq!(groups[&("zcode".into(), "z-1".into())], g_codex);
        assert_ne!(groups[&("kiro".into(), "sess_kiro_other".into())], g_codex);

        let _ = std::fs::remove_dir_all(&base);
    }
}
