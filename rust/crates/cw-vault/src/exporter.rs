mod cli;
mod client;

pub use cli::{cmd_export, export_all, ExportAllOpts};
pub use client::{url_quote, ExportError, WikiClient};

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use cw_core::cache::read_list_cache;
use cw_core::common::{
    epoch_to_utc_cal, expand_user_path, now_epoch_secs, plural_word, sha256_hex, StorePaths,
    HANDOFF_PROMPT_PREFIX, TOOLS, TOOL_STARTED_TITLES,
};
use cw_core::model::LightRecord;
use crate::note::{self, py_json_str, py_json_str_list};
use cw_core::rename;
use cw_core::search;
use cw_core::stores::{
    find_record, link_groups, resolve_title_and_cwd, resolve_tool, session_handoff_details,
    session_turns, without_inherited_mark,
};
use cw_core::vault_index::{
    file_mtime_secs, is_stale, read_note, session_notes, topic_note_is_stale,
};

pub const API_URL: &str = "http://127.0.0.1:19828";
pub const TOKEN_ENV: &str = "LLM_WIKI_API_TOKEN";
pub const SNAPSHOT_NAME: &str = "session.md";
pub const TOPIC_NAME: &str = "topic.md";
pub const SESSION_KIND: &str = "crossweave-session-snapshot";
pub const TOPIC_KIND: &str = "crossweave-topic-snapshot";
pub const CONTENT_NOTES: &str = "notes";
pub const CONTENT_TRANSCRIPT: &str = "transcript";


pub fn resolved(paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
    let (title, cwd) = resolve_title_and_cwd(paths, r, 0);
    let flat = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let cwd_opt = (cwd != "?").then_some(cwd);
    (flat, cwd_opt)
}

pub fn note_text(body: &str) -> String {
    let mut out = Vec::new();
    let mut skipping = false;
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with("原文 / Transcript") {
            skipping = true;
            continue;
        }
        if skipping && (line.trim().is_empty() || line.trim_start().starts_with("- `cw show ")) {
            continue;
        }
        skipping = false;
        out.push(line);
    }
    out.join("\n").trim().to_string()
}

pub fn resolve_selection(
    paths: &StorePaths,
    selection: &[String],
) -> Result<(String, String), ExportError> {
    let (tool, sid) = if selection.len() == 1
        && !selection[0].is_empty()
        && selection[0].bytes().all(|b| b.is_ascii_digit())
    {
        let rows = read_list_cache(&paths.list_cache_file);
        let number = selection[0].parse::<usize>().unwrap_or(0);
        if number < 1 || number > rows.len() {
            return Err(ExportError::new(
                "row unavailable -- run `cw sessions` first",
            ));
        }
        let row = &rows[number - 1];
        if row.machine.is_some() {
            return Err(ExportError::new(
                "session lives on another machine; export it there",
            ));
        }
        (row.tool.clone(), row.id.clone())
    } else if selection.len() == 2 && TOOLS.contains(&selection[0].as_str()) {
        let tool = selection[0].clone();
        let matches = resolve_tool(paths, &tool, &selection[1]);
        if matches.len() != 1 {
            return Err(ExportError::new(format!(
                "{} {} match; use a unique session ID",
                matches.len(),
                plural_word(matches.len(), "session", "sessions")
            )));
        }
        (tool, matches[0].clone())
    } else {
        return Err(ExportError::new(
            "select a row number or <tool> <session-id-or-prefix>",
        ));
    };

    if !TOOLS.contains(&tool.as_str()) {
        return Err(ExportError::new(format!("{tool} is no longer supported")));
    }
    Ok((tool, sid))
}

fn real_path(path: &Path) -> PathBuf {
    let res = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = res.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            if !stripped.starts_with(r"UNC\") {
                return PathBuf::from(stripped);
            }
        }
    }
    res
}

pub fn source_root(home: &Path, project: &Path) -> Result<(PathBuf, PathBuf), ExportError> {
    let raw_s = project.to_string_lossy();
    let expanded = expand_user_path(&raw_s, home);
    let proj_real = real_path(&expanded);
    let root = proj_real.join("raw").join("sources");
    if !root.is_dir() || !proj_real.join("wiki").is_dir() {
        return Err(ExportError::new(
            "not an LLM Wiki project: expected raw/sources/ and wiki/; create a project in LLM Wiki first",
        ));
    }
    let root_real = real_path(&root);
    if !root_real.starts_with(&proj_real) {
        return Err(ExportError::new(
            "raw/sources must remain inside the selected project",
        ));
    }
    Ok((proj_real, root_real))
}

pub fn slug_for(sid: &str) -> String {
    let mapped: String = sid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = mapped.trim_matches('-');
    let truncated: String = trimmed.chars().take(80).collect();
    let mut slug = if truncated.is_empty() {
        "session".to_string()
    } else {
        truncated
    };
    if slug != sid {
        let digest = sha256_hex(sid.as_bytes());
        slug.push('-');
        slug.push_str(&digest[..12]);
    }
    slug
}

pub fn history_root(paths: &StorePaths) -> PathBuf {
    paths
        .handoff_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("export-history")
}

fn without_time(text: &str) -> String {
    if let Some((header, body)) = text.split_once("\n---\n") {
        let kept: Vec<&str> = header
            .split('\n')
            .filter(|line| {
                !line
                    .strip_suffix('\r')
                    .unwrap_or(line)
                    .starts_with("exported_at: ")
            })
            .collect();
        format!("{}\n---\n{body}", kept.join("\n"))
    } else {
        let kept: Vec<&str> = text
            .split('\n')
            .filter(|line| {
                !line
                    .strip_suffix('\r')
                    .unwrap_or(line)
                    .starts_with("exported_at: ")
            })
            .collect();
        kept.join("\n")
    }
}

fn is_snapshot(text: &str) -> bool {
    let head = text.split("\n---\n").next().unwrap_or("");
    if !head.starts_with("---\n") {
        return false;
    }
    let session_line = format!("kind: \"{SESSION_KIND}\"");
    let topic_line = format!("kind: \"{TOPIC_KIND}\"");
    head.lines()
        .any(|line| line == session_line || line == topic_line)
}

fn revision_of(text: &str) -> String {
    let head = text.split("\n---\n").next().unwrap_or("");
    for line in head.lines() {
        if let Some(rest) = line.strip_prefix("source_revision: ") {
            if let Ok(Value::String(s)) = serde_json::from_str::<Value>(rest) {
                return s;
            }
            return String::new();
        }
    }
    String::new()
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_old_revision_name(name: &str) -> bool {
    name.strip_suffix(".md").is_some_and(is_hex64)
}

fn keep_revision(paths: &StorePaths, path: &Path, tool: &str, slug: &str) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    let rev = revision_of(&text);
    let name = if is_hex64(&rev) {
        rev
    } else {
        sha256_hex(&bytes)
    };
    let folder = history_root(paths).join(tool).join(slug);
    if fs::create_dir_all(&folder).is_err() {
        return;
    }
    let mut dest = folder.join(format!("{name}.md"));
    if dest.exists() {
        if fs::read(&dest).ok().as_deref() == Some(bytes.as_slice()) {
            return;
        }
        let sub = &sha256_hex(&bytes)[..12];
        dest = folder.join(format!("{name}-{sub}.md"));
        if dest.exists() {
            return;
        }
    }
    let _ = fs::copy(path, &dest);
}

fn clear_old_revisions(paths: &StorePaths, folder: &Path, tool: &str, slug: &str) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for ent in entries.flatten() {
        let p = ent.path();
        let name = ent.file_name().to_string_lossy().into_owned();
        if name == SNAPSHOT_NAME || !is_old_revision_name(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        keep_revision(paths, &p, tool, slug);
        let _ = fs::remove_file(&p);
    }
}

fn session_data(
    paths: &StorePaths,
    tool: &str,
    sid: &str,
    record: Option<&LightRecord>,
) -> Result<(LightRecord, Option<String>, String, String), ExportError> {
    let Some((cwd, transcript)) = session_handoff_details(paths, tool, sid) else {
        return Err(ExportError::new("session transcript unavailable"));
    };
    let rec = match record {
        Some(r) => r.clone(),
        None => find_record(paths, tool, sid)
            .ok_or_else(|| ExportError::new("session no longer exists"))?,
    };
    let (raw_title, _) = resolve_title_and_cwd(paths, &rec, 0);
    let flat_title = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if flat_title.is_empty() {
        sid.to_string()
    } else {
        flat_title
    };
    Ok((rec, cwd, title, transcript))
}

fn revision_hash(payload: &Value) -> String {
    let s = serde_json::to_string(payload).unwrap_or_default();
    sha256_hex(s.as_bytes())
}

fn folder_under(root: &Path, parts: &[&str]) -> Result<PathBuf, ExportError> {
    let mut folder = root.join("crossweave");
    for p in parts {
        folder.push(p);
    }
    let resolved = real_path(&folder);
    if !resolved.starts_with(root) {
        return Err(ExportError::new(
            "export folder resolves outside raw/sources",
        ));
    }
    Ok(folder)
}

fn utc_iso_seconds_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let c = epoch_to_utc_cal(secs);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        c.year, c.month, c.day, c.hour, c.min, c.sec
    )
}

enum FrontField {
    Str(&'static str, String),
    StrList(&'static str, Vec<String>),
}

fn format_document(fields: &[FrontField], body: &str) -> String {
    let mut head_lines = Vec::with_capacity(fields.len() + 1);
    for f in fields {
        match f {
            FrontField::Str(k, v) => head_lines.push(format!("{k}: {}", py_json_str(v))),
            FrontField::StrList(k, v) => head_lines.push(format!("{k}: {}", py_json_str_list(v))),
        }
    }
    let exported_at = utc_iso_seconds_now();
    head_lines.push(format!("exported_at: \"{}\"", exported_at));
    let normalized_body = body.replace("\r\n", "\n").replace('\r', "\n");
    format!("---\n{}\n---\n{normalized_body}", head_lines.join("\n"))
}

fn write_snapshot(
    paths: &StorePaths,
    folder: &Path,
    name: &str,
    document: &str,
    tool: &str,
    slug: &str,
) -> Result<(PathBuf, bool), ExportError> {
    fs::create_dir_all(folder)
        .map_err(|e| ExportError::new(format!("could not create export folder: {e}")))?;
    let target = folder.join(name);
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err(ExportError::new(
                "snapshot path is a symlink; refusing to replace it",
            ));
        }
        if !meta.is_file() {
            return Err(ExportError::new(
                "snapshot path exists and is not a regular file",
            ));
        }
        let existing = fs::read_to_string(&target)
            .map_err(|e| ExportError::new(format!("could not read snapshot: {e}")))?;
        if !is_snapshot(&existing.replace("\r\n", "\n")) {
            return Err(ExportError::new(format!(
                "{name} exists and is not a crossweave export; refusing to overwrite it"
            )));
        }
        if without_time(&existing) == without_time(document) {
            return Ok((target, false));
        }
        keep_revision(paths, &target, tool, slug);
    }

    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = folder.join(format!(".cw-{}-{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut fh = File::create(&tmp)?;
        fh.write_all(document.as_bytes())?;
        fh.flush()?;
        fh.sync_all()?;
        fs::rename(&tmp, &target)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(ExportError::new(format!("failed writing snapshot: {e}")));
    }
    Ok((target, true))
}

pub fn snapshot(
    paths: &StorePaths,
    project: &Path,
    tool: &str,
    sid: &str,
    record: Option<&LightRecord>,
) -> Result<(PathBuf, bool), ExportError> {
    let (_proj, root) = source_root(&paths.home, project)?;
    let (_rec, cwd, title, transcript) = session_data(paths, tool, sid, record)?;
    let revision = revision_hash(&json!({
        "tool": tool,
        "session": sid,
        "cwd": cwd,
        "title": title,
        "transcript": transcript,
    }));
    let slug = slug_for(sid);
    let folder = folder_under(&root, &[tool, &slug])?;
    fs::create_dir_all(&folder)
        .map_err(|e| ExportError::new(format!("could not create export folder: {e}")))?;
    clear_old_revisions(paths, &folder, tool, &slug);
    let fields = [
        FrontField::Str("kind", SESSION_KIND.to_string()),
        FrontField::Str("title", title.clone()),
        FrontField::Str("source_tool", tool.to_string()),
        FrontField::Str("source_session", sid.to_string()),
        FrontField::Str("source_directory", cwd.unwrap_or_default()),
        FrontField::Str("source_revision", revision),
        FrontField::Str("content_scope", "user_assistant_text".to_string()),
        FrontField::Str("view_command", format!("cw show {tool} {sid}")),
        FrontField::Str("resume_command", format!("cw resume {tool} {sid}")),
    ];
    let after_first = transcript
        .split_once('\n')
        .map(|(_, r)| r)
        .unwrap_or(transcript.as_str())
        .trim_start();
    let body = format!(
        "# {title}\n\n\
         > Conversation snapshot: user and assistant text only; reasoning and tool calls/results are excluded. \
         cw replaces this file when the conversation changes, so it is the current state of one session, not independent evidence. \
         Earlier revisions stay in cw's local history.\n\n\
         View current session: `cw show {tool} {sid}`\n\n{after_first}"
    );
    write_snapshot(
        paths,
        &folder,
        SNAPSHOT_NAME,
        &format_document(&fields, &body),
        tool,
        &slug,
    )
}

fn topic_part(transcript: &str) -> String {
    let mut text = transcript
        .split_once('\n')
        .map(|(_, r)| r)
        .unwrap_or(transcript)
        .trim_start()
        .to_string();

    // Rewrite handoff seed section into a compact note
    let needle = format!("## User\n\n{HANDOFF_PROMPT_PREFIX}");
    let mut rewritten = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(pos) = rest.find(&needle) {
        rewritten.push_str(&rest[..pos]);
        let after = &rest[pos + needle.len()..];
        let end_of_sec = after.find("\n## ").map(|i| i + 1).unwrap_or(after.len());
        let sec = &after[..end_of_sec];
        let first_line = sec.lines().next().unwrap_or("");
        if let Some((tool_word, sid_rest)) = first_line.split_once(" session (") {
            let sid_ok = !tool_word.is_empty()
                && tool_word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if sid_ok {
                if let Some((sid_val, _)) = sid_rest.split_once(')') {
                    if !sid_val.is_empty() && !sid_val.chars().any(char::is_whitespace) {
                        rewritten.push_str(&format!(
                            "## User\n\n_(cw handoff: continues the {tool_word} session `{sid_val}` above)_\n"
                        ));
                        rest = &after[end_of_sec..];
                        continue;
                    }
                }
            }
        }
        rewritten.push_str(&needle);
        rest = after;
    }
    rewritten.push_str(rest);
    text = rewritten;

    let mut out = Vec::new();
    for line in text.split('\n') {
        if line == "## User" {
            out.push("### User");
        } else if line == "## Assistant" {
            out.push("### Assistant");
        } else {
            out.push(line);
        }
    }
    out.join("\n")
}

pub fn topic_key(members: &[LightRecord]) -> String {
    let first = &members[0];
    format!("{}-{}", first.tool, slug_for(&first.id))
}

fn members_of(text: &str) -> HashSet<String> {
    let head = text.split("\n---\n").next().unwrap_or("");
    for line in head.lines() {
        if let Some(rest) = line.strip_prefix("source_sessions: ") {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(rest) {
                return arr
                    .into_iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
            }
            return HashSet::new();
        }
    }
    HashSet::new()
}

fn retire_topic_superseded(
    paths: &StorePaths,
    root: &Path,
    members: &[LightRecord],
    keep: &Path,
) -> Result<Vec<PathBuf>, ExportError> {
    let ids: HashSet<String> = members
        .iter()
        .map(|r| format!("{}:{}", r.tool, r.id))
        .collect();
    let mut found: Vec<(PathBuf, String, String)> = members
        .iter()
        .map(|r| {
            let s = slug_for(&r.id);
            let p = folder_under(root, &[&r.tool, &s])
                .map(|f| f.join(SNAPSHOT_NAME))
                .unwrap_or_default();
            (p, r.tool.clone(), s)
        })
        .collect();

    let topics_dir = root.join("crossweave").join("topic");
    if topics_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&topics_dir) {
            for ent in entries.flatten() {
                let p = ent.path().join(TOPIC_NAME);
                if p != keep {
                    let parent_name = ent.file_name().to_string_lossy().into_owned();
                    found.push((p, "topic".to_string(), parent_name));
                }
            }
        }
    }

    let mut retired = Vec::new();
    for (path, tool, slug) in found {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if !is_snapshot(&text.replace("\r\n", "\n")) {
            continue;
        }
        if tool == "topic" && members_of(&text).is_disjoint(&ids) {
            continue;
        }
        keep_revision(paths, &path, &tool, &slug);
        if fs::remove_file(&path).is_ok() {
            retired.push(path.clone());
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
    Ok(retired)
}

pub fn topic_snapshot(
    paths: &StorePaths,
    project: &Path,
    members: &[LightRecord],
    title: &str,
) -> Result<(PathBuf, bool, Vec<PathBuf>), ExportError> {
    let (_proj, root) = source_root(&paths.home, project)?;
    let mut parts = Vec::with_capacity(members.len());
    for r in members {
        parts.push(session_data(paths, &r.tool, &r.id, Some(r))?);
    }
    let ids: Vec<String> = parts
        .iter()
        .map(|(r, _, _, _)| format!("{}:{}", r.tool, r.id))
        .collect();
    let rev_sessions: Vec<Value> = parts
        .iter()
        .map(|(r, cwd, t, tx)| {
            json!({
                "tool": r.tool,
                "session": r.id,
                "cwd": cwd,
                "title": t,
                "transcript": tx,
            })
        })
        .collect();
    let revision = revision_hash(&json!({
        "title": title,
        "sessions": rev_sessions,
    }));
    let key = topic_key(members);
    let folder = folder_under(&root, &["topic", &key])?;
    let newest = members.last().unwrap();
    let dirs_set: BTreeSet<String> = parts
        .iter()
        .filter_map(|(_, cwd, _, _)| cwd.as_ref().filter(|s| !s.is_empty()).cloned())
        .collect();
    let dirs: Vec<String> = dirs_set.into_iter().collect();

    let fields = [
        FrontField::Str("kind", TOPIC_KIND.to_string()),
        FrontField::Str("title", title.to_string()),
        FrontField::StrList("source_sessions", ids),
        FrontField::StrList("source_directories", dirs),
        FrontField::Str("source_revision", revision),
        FrontField::Str("content_scope", "user_assistant_text".to_string()),
        FrontField::Str(
            "resume_command",
            format!("cw resume {} {}", newest.tool, newest.id),
        ),
    ];

    let mut lines = vec![
        format!("# {title}\n"),
        format!(
            "> Topic snapshot: {} {} that continue one another \
             (cw handoffs, Claude /clear, codex forks), oldest first. They are one \
             line of work merged into one source, not independent evidence: a later \
             session restates and revises the earlier ones. User and assistant text \
             only; reasoning and tool calls/results are excluded. cw replaces this \
             file when any of them changes.\n",
            parts.len(),
            plural_word(parts.len(), "session", "sessions")
        ),
        format!(
            "Continue the newest: `cw resume {} {}`\n",
            newest.tool, newest.id
        ),
        "## Sessions\n".to_string(),
    ];
    for (idx, (r, cwd, t, _)) in parts.iter().enumerate() {
        let mut item = format!("{}. {} `{}` — {t}", idx + 1, r.tool, r.id);
        if let Some(c) = cwd.as_ref().filter(|s| !s.is_empty()) {
            item.push_str(&format!(" — `{c}`"));
        }
        lines.push(item);
    }
    for (idx, (r, _, t, tx)) in parts.iter().enumerate() {
        lines.push(format!(
            "\n## Session {}/{} · {} · {t}\n\nView: `cw show {} {}`\n\n{}",
            idx + 1,
            parts.len(),
            r.tool,
            r.tool,
            r.id,
            topic_part(tx).trim_end()
        ));
    }

    let doc = format_document(&fields, &format!("{}\n", lines.join("\n")));
    let (target, written) = write_snapshot(paths, &folder, TOPIC_NAME, &doc, "topic", &key)?;
    let retired = retire_topic_superseded(paths, &root, members, &target)?;
    Ok((target, written, retired))
}

#[derive(Debug, Clone)]
pub struct ExportUnit {
    pub members: Vec<LightRecord>,
    pub title: String,
    pub cwds: Vec<Option<String>>,
    pub turns: Vec<Option<usize>>,
}

#[derive(Debug, Default, Clone)]
pub struct ExportSkipped {
    pub live: usize,
    pub recent: usize,
    pub short: usize,
    pub tool: usize,
    pub empty: usize,
}

fn under_dir(cwd: Option<&str>, root: &Path) -> bool {
    let Some(c) = cwd.filter(|s| !s.is_empty() && *s != "?") else {
        return false;
    };
    let p = real_path(Path::new(c));
    p.starts_with(root)
}

fn topic_title(members: &[LightRecord], titles: &[String]) -> String {
    let cleaned: Vec<String> = titles
        .iter()
        .map(|t| without_inherited_mark(t).to_string())
        .collect();
    let known: Vec<String> = cleaned
        .iter()
        .filter(|t| !t.is_empty() && t.as_str() != "(no title)")
        .cloned()
        .collect();
    let pool = if known.is_empty() { cleaned } else { known };
    if pool.is_empty() {
        return members
            .first()
            .map(|r| r.id.clone())
            .unwrap_or_else(|| "topic".to_string());
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for s in &pool {
        *counts.entry(s.as_str()).or_insert(0) += 1;
    }
    let mut best = pool[pool.len() - 1].as_str();
    let mut best_count = *counts.get(best).unwrap_or(&0);
    for s in pool.iter().rev() {
        let c = *counts.get(s.as_str()).unwrap_or(&0);
        if c > best_count {
            best = s.as_str();
            best_count = c;
        }
    }
    best.to_string()
}

pub fn ts_of(r: &LightRecord) -> f64 {
    note::ts_secs(r)
}

fn build_unit(paths: &StorePaths, group: Vec<LightRecord>) -> (Option<ExportUnit>, usize) {
    let mut sorted = group;
    sorted.sort_by(|a, b| {
        ts_of(a)
            .partial_cmp(&ts_of(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let total_len = sorted.len();
    let mut members = Vec::new();
    let mut titles = Vec::new();
    let mut cwds = Vec::new();
    let mut turns = Vec::new();
    let mut tool_skipped = 0usize;

    for r in sorted {
        let (title, cwd) = resolved(paths, &r);
        let is_tool = cw_core::stores::is_tool_started(paths, &r, &title)
            || TOOL_STARTED_TITLES.contains(&title.as_str());
        if is_tool {
            tool_skipped += 1;
            continue;
        }
        let n = session_turns(paths, &r);
        if n == Some(0) && total_len > 1 {
            continue;
        }
        titles.push(if title.is_empty() {
            r.id.clone()
        } else {
            title
        });
        members.push(r);
        cwds.push(cwd);
        turns.push(n);
    }
    if members.is_empty() {
        return (None, tool_skipped);
    }
    let t = topic_title(&members, &titles);
    (
        Some(ExportUnit {
            members,
            title: t,
            cwds,
            turns,
        }),
        tool_skipped,
    )
}

fn grouped_records(paths: &StorePaths, records: Vec<LightRecord>) -> Vec<Vec<LightRecord>> {
    let refs: Vec<&LightRecord> = records.iter().collect();
    let gmap = link_groups(paths, &refs);
    let mut buckets: HashMap<usize, Vec<LightRecord>> = HashMap::new();
    let mut order: Vec<usize> = Vec::new();
    for r in records {
        let gid = *gmap.get(&(r.tool.clone(), r.id.clone())).unwrap_or(&0);
        if !buckets.contains_key(&gid) {
            order.push(gid);
        }
        buckets.entry(gid).or_default().push(r);
    }
    order
        .into_iter()
        .filter_map(|gid| buckets.remove(&gid))
        .collect()
}

fn last_active(r: &LightRecord) -> f64 {
    let t = ts_of(r);
    if t > 0.0 {
        return t;
    }
    r.path.as_deref().map(file_mtime_secs).unwrap_or(0.0)
}

fn has_role_text(paths: &StorePaths, r: &LightRecord) -> bool {
    let Some((_, transcript)) = session_handoff_details(paths, &r.tool, &r.id) else {
        return true;
    };
    transcript
        .lines()
        .any(|line| line == "## User" || line == "## Assistant")
}

pub fn pick_sessions(
    paths: &StorePaths,
    since_seconds: Option<f64>,
    under: Option<&Path>,
    quiet_seconds: Option<f64>,
) -> (Vec<ExportUnit>, ExportSkipped, Vec<LightRecord>) {
    let now = now_epoch_secs();
    let cutoff = since_seconds.map(|s| now - s).unwrap_or(0.0);
    let root = under.map(|u| real_path(&expand_user_path(&u.to_string_lossy(), &paths.home)));
    let quiet_cutoff = quiet_seconds.map(|q| now - q).unwrap_or(0.0);

    let candidates = search::gather_candidates(paths, None, false);
    let mut picked = Vec::new();
    let mut empty = Vec::new();
    let mut skipped = ExportSkipped::default();

    for group in grouped_records(paths, candidates) {
        if cutoff > 0.0 && !group.iter().any(|r| ts_of(r) == 0.0 || ts_of(r) >= cutoff) {
            continue;
        }
        let (unit_opt, started_tool) = build_unit(paths, group);
        let Some(mut unit) = unit_opt else {
            if root.is_none() {
                skipped.tool += started_tool;
            }
            continue;
        };
        if let Some(ref root_dir) = root {
            if !unit.cwds.iter().any(|c| under_dir(c.as_deref(), root_dir)) {
                continue;
            }
        }
        skipped.tool += started_tool;

        if unit.members.iter().any(|r| rename::is_live(paths, r)) {
            skipped.live += unit.members.len();
            continue;
        }
        if quiet_cutoff > 0.0 && unit.members.iter().any(|r| last_active(r) > quiet_cutoff) {
            skipped.recent += unit.members.len();
            continue;
        }
        let known: Vec<usize> = unit.turns.iter().flatten().copied().collect();
        if known.len() == unit.turns.len() && known.iter().sum::<usize>() < note::MIN_TURNS {
            skipped.short += unit.members.len();
            continue;
        }

        let mut non_hollow = Vec::new();
        let mut hollow = Vec::new();
        for r in std::mem::take(&mut unit.members) {
            if has_role_text(paths, &r) {
                non_hollow.push(r);
            } else {
                hollow.push(r);
            }
        }
        if !hollow.is_empty() {
            skipped.empty += hollow.len();
            empty.extend(hollow);
            if non_hollow.is_empty() {
                continue;
            }
            let titles: Vec<String> = non_hollow.iter().map(|r| resolved(paths, r).0).collect();
            unit.title = topic_title(&non_hollow, &titles);
        }
        unit.members = non_hollow;
        picked.push(unit);
    }

    picked.sort_by(|a, b| {
        let ma = a.members.iter().map(ts_of).fold(0.0f64, f64::max);
        let mb = b.members.iter().map(ts_of).fold(0.0f64, f64::max);
        mb.partial_cmp(&ma).unwrap_or(std::cmp::Ordering::Equal)
    });
    (picked, skipped, empty)
}

pub fn retire_sessions(
    paths: &StorePaths,
    project: &Path,
    records: &[LightRecord],
) -> Result<Vec<PathBuf>, ExportError> {
    let (_proj, root) = source_root(&paths.home, project)?;
    let mut retired = Vec::new();
    for r in records {
        let slug = slug_for(&r.id);
        let path = folder_under(&root, &[&r.tool, &slug])?.join(SNAPSHOT_NAME);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if !is_snapshot(&text.replace("\r\n", "\n")) {
            continue;
        }
        keep_revision(paths, &path, &r.tool, &slug);
        if fs::remove_file(&path).is_ok() {
            retired.push(path.clone());
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
    Ok(retired)
}

pub fn topic_of(paths: &StorePaths, tool: &str, sid: &str) -> Option<ExportUnit> {
    let records = search::gather_candidates(paths, None, false);
    for group in grouped_records(paths, records) {
        if group.iter().any(|r| r.tool == tool && r.id == sid) {
            let (unit_opt, _) = build_unit(paths, group);
            if let Some(unit) = unit_opt {
                if unit.members.iter().any(|r| r.tool == tool && r.id == sid) {
                    return Some(unit);
                }
            }
        }
    }
    None
}

pub fn export_unit(
    paths: &StorePaths,
    project: &Path,
    unit: &ExportUnit,
    got: Option<&(HashMap<String, Value>, String)>,
) -> Result<(PathBuf, bool, Vec<PathBuf>), ExportError> {
    if let Some((meta, body)) = got {
        return note_snapshot(paths, project, unit, meta, body);
    }
    if unit.members.len() > 1 {
        return topic_snapshot(paths, project, &unit.members, &unit.title);
    }
    let r = &unit.members[0];
    let (target, written) = snapshot(paths, project, &r.tool, &r.id, Some(r))?;
    Ok((target, written, Vec::new()))
}

pub type NotesState = (
    HashMap<String, cw_core::vault_index::SessionNote>,
    Vec<(f64, HashSet<String>, HashMap<String, Value>, String)>,
);

pub fn notes_state(vault: &Path) -> NotesState {
    let mut topics = Vec::new();
    for dir in note::sorted_subdirs(vault) {
        for path in note::sorted_md_files(&dir) {
            if path.file_name().and_then(|n| n.to_str()) == Some(note::INDEX_NAME) {
                continue;
            }
            let Some((meta, body)) = read_note(&path, "topic_key") else {
                continue;
            };
            let noted_raw = meta
                .get("noted")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let noted = cw_core::vault_index::parse_local_hm(noted_raw)
                .unwrap_or_else(|| file_mtime_secs(&path));
            let sids: HashSet<String> = meta
                .get("sessions")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            topics.push((noted, sids, meta, body));
        }
    }
    (session_notes(Some(vault)), topics)
}

pub fn fresh_note(
    unit: &ExportUnit,
    state: &NotesState,
) -> Option<(HashMap<String, Value>, String)> {
    let (singles, topics) = state;
    if unit.members.len() == 1 {
        let r = &unit.members[0];
        let got = singles.get(&r.id)?;
        if is_stale(Some(r), got.noted) {
            return None;
        }
        return read_note(&got.path, "session");
    }
    let ids: HashSet<String> = unit.members.iter().map(|r| r.id.clone()).collect();
    let best = topics
        .iter()
        .max_by_key(|t| t.1.intersection(&ids).count())?;
    if !ids.is_subset(&best.1) {
        return None;
    }
    let member_refs: Vec<&LightRecord> = unit.members.iter().collect();
    let entry = cw_core::vault_index::TopicNoteEntry {
        noted: best.0,
        sessions: best.1.clone(),
    };
    if topic_note_is_stale(&member_refs, &entry) {
        return None;
    }
    Some((best.2.clone(), best.3.clone()))
}

type NoteDoc = (HashMap<String, Value>, String);
type NoteWriteResult = Result<(NoteDoc, PathBuf), ExportError>;

pub fn write_note(
    paths: &StorePaths,
    unit: &ExportUnit,
    vault: &Path,
    judge: &str,
    judge_explicit: bool,
) -> NoteWriteResult {
    if unit.members.len() == 1 {
        let path_opt = note::note_one(paths, &unit.members[0], vault, judge, judge_explicit);
        let Some(path) = path_opt else {
            return Err(ExportError::new("no note could be written (see above)"));
        };
        let got = read_note(&path, "session")
            .ok_or_else(|| ExportError::new("no note could be written (see above)"))?;
        Ok((got, path))
    } else {
        let mut newest_first = unit.members.clone();
        newest_first.sort_by(|a, b| {
            ts_of(b)
                .partial_cmp(&ts_of(a))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let path_opt = note::note_topic(paths, &newest_first, vault, judge, judge_explicit);
        let Some(path) = path_opt else {
            return Err(ExportError::new("no note could be written (see above)"));
        };
        let got = read_note(&path, "topic_key")
            .ok_or_else(|| ExportError::new("no note could be written (see above)"))?;
        Ok((got, path))
    }
}

pub fn write_notes(
    paths: &StorePaths,
    units: &[ExportUnit],
    vault: &Path,
    judge: &str,
    judge_explicit: bool,
    prog: &str,
) -> (HashMap<usize, NoteDoc>, Vec<(usize, ExportError)>) {
    let results: Vec<NoteWriteResult> =
        if units.len() <= 1 {
            units
                .iter()
                .map(|u| write_note(paths, u, vault, judge, judge_explicit))
                .collect()
        } else {
            let mut out: Vec<Option<NoteWriteResult>> = vec![None; units.len()];
            let next_idx = std::sync::atomic::AtomicUsize::new(0);
            let workers = note::WORKERS.min(units.len()).max(1);
            let slots: Vec<std::sync::Mutex<Option<NoteWriteResult>>> = (0..units.len())
                .map(|_| std::sync::Mutex::new(None))
                .collect();
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= units.len() {
                            break;
                        }
                        let res = write_note(paths, &units[i], vault, judge, judge_explicit);
                        *slots[i].lock().unwrap() = Some(res);
                    });
                }
            });
            for (slot, dest) in slots.into_iter().zip(out.iter_mut()) {
                *dest = slot.into_inner().unwrap();
            }
            out.into_iter().map(|o| o.unwrap()).collect()
        };

    let mut notes = HashMap::new();
    let mut failed = Vec::new();
    let mut written = Vec::new();
    for (idx, (unit, res)) in units.iter().zip(results).enumerate() {
        match res {
            Ok((got, path)) => {
                println!("noted: {}", path.display());
                let _ = std::io::stdout().flush();
                notes.insert(idx, got);
                written.push(path);
            }
            Err(err) => {
                let r = unit.members.last().unwrap();
                eprintln!("{prog}: {} {}: {err}", r.tool, r.id);
                failed.push((idx, err));
            }
        }
    }
    note::index_folders_of(&written);
    (notes, failed)
}

pub fn note_snapshot(
    paths: &StorePaths,
    project: &Path,
    unit: &ExportUnit,
    meta: &HashMap<String, Value>,
    body: &str,
) -> Result<(PathBuf, bool, Vec<PathBuf>), ExportError> {
    let (_proj, root) = source_root(&paths.home, project)?;
    let text = note_text(body);
    let title = &unit.title;
    let tools_set: BTreeSet<String> = unit.members.iter().map(|r| r.tool.clone()).collect();
    let tools: Vec<String> = tools_set.into_iter().collect();
    let updated_or_noted = meta
        .get("updated")
        .or_else(|| meta.get("noted"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let date: String = updated_or_noted.chars().take(10).collect();
    let newest = unit
        .members
        .iter()
        .max_by(|a, b| {
            ts_of(a)
                .partial_cmp(&ts_of(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap();
    let session_ids: Vec<String> = unit
        .members
        .iter()
        .map(|r| format!("{}:{}", r.tool, r.id))
        .collect();
    let revision = revision_hash(&json!({
        "title": title,
        "note": text,
        "sessions": session_ids,
    }));

    let cwd_meta = meta
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (folder, name, hist_tool, hist_slug, fields): (
        PathBuf,
        &str,
        String,
        String,
        Vec<FrontField>,
    ) = if unit.members.len() > 1 {
        let key = topic_key(&unit.members);
        let f = folder_under(&root, &["topic", &key])?;
        let dirs = if cwd_meta.is_empty() {
            Vec::new()
        } else {
            vec![cwd_meta]
        };
        let flds = vec![
            FrontField::Str("kind", TOPIC_KIND.to_string()),
            FrontField::Str("title", title.clone()),
            FrontField::StrList("source_sessions", session_ids),
            FrontField::StrList("source_directories", dirs),
            FrontField::StrList("tools", tools),
            FrontField::Str("date", date),
            FrontField::Str("source_revision", revision),
            FrontField::Str("content_scope", "cw_note".to_string()),
            FrontField::Str(
                "resume_command",
                format!("cw resume {} {}", newest.tool, newest.id),
            ),
        ];
        (f, TOPIC_NAME, "topic".to_string(), key, flds)
    } else {
        let r = &unit.members[0];
        let slug = slug_for(&r.id);
        let f = folder_under(&root, &[&r.tool, &slug])?;
        fs::create_dir_all(&f)
            .map_err(|e| ExportError::new(format!("could not create export folder: {e}")))?;
        clear_old_revisions(paths, &f, &r.tool, &slug);
        let flds = vec![
            FrontField::Str("kind", SESSION_KIND.to_string()),
            FrontField::Str("title", title.clone()),
            FrontField::Str("source_tool", r.tool.clone()),
            FrontField::Str("source_session", r.id.clone()),
            FrontField::Str("source_directory", cwd_meta),
            FrontField::StrList("tools", tools),
            FrontField::Str("date", date),
            FrontField::Str("source_revision", revision),
            FrontField::Str("content_scope", "cw_note".to_string()),
            FrontField::Str("view_command", format!("cw show {} {}", r.tool, r.id)),
            FrontField::Str("resume_command", format!("cw resume {} {}", r.tool, r.id)),
        ];
        (f, SNAPSHOT_NAME, r.tool.clone(), slug, flds)
    };

    let doc = format_document(&fields, &format!("# {title}\n\n{text}\n"));
    let (target, written) = write_snapshot(paths, &folder, name, &doc, &hist_tool, &hist_slug)?;
    let retired = if unit.members.len() > 1 {
        retire_topic_superseded(paths, &root, &unit.members, &target)?
    } else {
        Vec::new()
    };
    Ok((target, written, retired))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn slug_sanitizes_and_hashes_paths() {
        assert_eq!(slug_for("saved-123"), "saved-123");
        let s = slug_for("../../escape");
        assert!(!s.contains(".."));
        assert!(!s.contains('/'));
        assert!(s.starts_with("escape-"));
    }

    #[test]
    fn wiki_client_rejects_non_loopback() {
        assert!(WikiClient::new("http://example.com:19828", "").is_err());
        assert!(WikiClient::new("http://127.0.0.1:19828?foo=1", "").is_err());
        assert!(WikiClient::new("http://user:pw@127.0.0.1:19828", "").is_err());
        assert!(WikiClient::new("http://127.0.0.1:19828/api/v1", "tok").is_ok());
        assert!(WikiClient::new("http://[::1]:19828", "").is_ok());
    }

    #[test]
    fn note_text_strips_transcript_pointers() {
        let body = "原文 / Transcript: `cw show claude 123`\n\n## 做了什么\n- x\n";
        assert_eq!(note_text(body), "## 做了什么\n- x");

        let topic =
            "原文 / Transcripts:\n\n- `cw show claude 1`\n- `cw show step 2`\n\n## 现状\n- ok\n";
        assert_eq!(note_text(topic), "## 现状\n- ok");
    }
}
