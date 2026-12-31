//! Reader for MiniMax Code's session store: the runtime data directory at
//! `~/.minimax` (a profile keeps its own at `~/.minimax-<name>`), read-only.
//!
//! Every session is a dated directory under `v2/sessions/<YYYY>/<MM>/<DD>/`,
//! named `<HH-MM-SS-mmm>-session_<base64url id>`, holding `manifest.json`
//! (schemaVersion, sessionId, createdAtMs, updatedAtMs, paths) and
//! `messages.jsonl` -- one JSON line per message:
//!
//! ```json
//! {"message_id": "...", "turn_id": "...", "message": {
//!     "role": "user" | "assistant" | "toolResult",
//!     "content": [{"type": "text", "text": ...},
//!                 {"type": "thinking", "thinking": ...},
//!                 {"type": "toolCall", "id": ..., "name": ..., "arguments": {...}},
//!                 {"type": "image", "data": ..., "mimeType": ...}],
//!     "timestamp": <epoch ms>, ...}}
//! ```
//!
//! The transcript alone does not say where a session happened or what it is
//! called: the title and the workspace live in the runtime's own state
//! database, `v2/sqlite/runtime-state.sqlite`, table `local_runtime_sessions`
//! (session_id, title, workspace_dir, created_at_ms, updated_at_ms,
//! archived, visibility, session_kind, parent_session_id). This reader joins
//! the two when the database is readable and falls back to the files alone
//! when it is not -- a title from the first genuine prompt, a timestamp from
//! the manifest, and no cwd at all.
//!
//! This reader never writes. The store belongs to a live runtime: the
//! SQLite connection is opened read-only (never created, never
//! checkpointed, no lock the app could trip over), and the session files
//! are only ever read. Writing to the store is a separate, explicit act:
//! `cw rename` and `cw delete` open the state database read-write for the
//! one row they are about, and leave a session the runtime is still using
//! alone.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::common::{
    as_title_str, block_text, dict_field, flatten_whitespace, is_image_only, is_injected_or_pasted,
    is_trivial_title, join_with_fair_budget, list_field, read_json, read_jsonl, sample_stride,
    strip_leading_system_reminders, title_or_placeholder, truncate_chars, StorePaths,
};
use super::handoff_source_from_path;
use crate::model::LightRecord;

pub const TITLE_SCAN_MESSAGES: usize = 50;

const MANIFEST_FILE: &str = "manifest.json";
const MESSAGES_FILE: &str = "messages.jsonl";

/// The default profile's data directory. `--profile <name>` puts a second one
/// beside it at `~/.minimax-<name>`; both are read, and so is the same path
/// under any configured extra home.
fn mcode_home(paths: &StorePaths) -> PathBuf {
    paths.home.join(".minimax")
}

/// Every data directory to read, with the extra home it came from (None for
/// the machine's own profiles).
///
/// The default profile first, then any `~/.minimax-<name>` profile beside
/// it, then the same path under each configured extra home. A directory
/// that does not exist is still yielded -- the readers treat an absent
/// store as an empty one, and the caller needs no special case.
fn roots(paths: &StorePaths) -> Vec<(PathBuf, Option<String>)> {
    let default_home = mcode_home(paths);
    let mut out: Vec<(PathBuf, Option<String>)> = vec![(default_home.clone(), None)];

    // Profiles are siblings of the default directory, named after it -- so
    // they are found relative to the default directory rather than by
    // scanning the home directory, and a reader pointed somewhere else (a
    // test's tmp dir, a relocated store) never picks up the machine's own
    // profiles.
    if let Some(parent) = default_home.parent() {
        let prefix = format!(
            "{}-",
            default_home
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(".minimax")
        );
        let mut names: Vec<PathBuf> = fs::read_dir(parent)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.is_dir()
                            && p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.starts_with(&prefix))
                    })
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        out.extend(names.into_iter().map(|p| (p, None)));
    }

    for extra in &paths.extra_homes {
        out.push((
            extra.join(".minimax"),
            Some(extra.to_string_lossy().into_owned()),
        ));
    }
    out
}

/// The id encoded in a session directory's name, or None.
///
/// The suffix is the id (`mvs_<hex>`) in unpadded base64url.
fn id_from_dir_name(sdir: &Path) -> Option<String> {
    let name = sdir.file_name()?.to_str()?;
    if !is_session_dir_name(name) {
        return None;
    }
    let (_, token) = name.split_once("-session_")?;
    // Unpadded base64url -> padded.
    let mut padded = token.to_string();
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    decode_base64url(&padded)
}

fn decode_base64url(s: &str) -> Option<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut lookup = [255u8; 256];
    for (i, c) in ALPHABET.iter().enumerate() {
        lookup[*c as usize] = i as u8;
    }
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for b in bytes {
        if *b == b'=' {
            break;
        }
        let v = lookup[*b as usize];
        if v == 255 {
            return None;
        }
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    String::from_utf8(out).ok().filter(|s| !s.is_empty())
}

/// Every session directory of one data directory, oldest name first.
///
/// A directory counts when it holds a manifest or carries the runtime's own
/// `<HH-MM-SS-mmm>-session_<id>` name -- globbing manifests alone made a
/// session whose manifest was never written (or was lost) invisible, even
/// though its transcript and its id were both still on disk.
fn session_dirs(root: &Path) -> Vec<PathBuf> {
    let base = root.join("v2").join("sessions");
    let mut dirs = Vec::new();
    for y in read_dirs(&base) {
        for m in read_dirs(&y) {
            for d in read_dirs(&m) {
                for s in read_dirs(&d) {
                    let has_manifest = s.join(MANIFEST_FILE).is_file();
                    let named = s
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(is_session_dir_name);
                    if has_manifest || named {
                        dirs.push(s);
                    }
                }
            }
        }
    }
    dirs.sort();
    dirs
}

/// `<HH-MM-SS-mmm>-session_<base64url id>`
fn is_session_dir_name(name: &str) -> bool {
    let Some((prefix, token)) = name.split_once("-session_") else {
        return false;
    };
    // HH-MM-SS-mmm
    let parts: Vec<&str> = prefix.split('-').collect();
    if parts.len() != 4 {
        return false;
    }
    if parts.iter().any(|p| !p.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    if parts[0].len() != 2 || parts[1].len() != 2 || parts[2].len() != 2 || parts[3].len() != 3 {
        return false;
    }
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn read_dirs(path: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(path) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

fn manifest_of(sdir: &Path) -> Value {
    read_json(&sdir.join(MANIFEST_FILE))
        .filter(|v| v.is_object())
        .unwrap_or(Value::Null)
}

fn messages_path(sdir: &Path) -> PathBuf {
    sdir.join(MESSAGES_FILE)
}

/// The session's context snapshots (`snapshots/*.jsonl`), oldest first.
///
/// The runtime copies the conversation at each context checkpoint. Names
/// start with a zero-padded `g<digits>` generation counter, so sorting by
/// name is chronological.
fn snapshot_files(sdir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(sdir.join("snapshots")) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect();
    out.sort();
    out
}

/// Where a session was handed off from, or None when it opened on its own.
///
/// The transcript is the normal source. Compaction rewrites
/// `messages.jsonl` so it opens with a `compactionSummary`, which drops the
/// handoff prompt the session started from -- that prompt survives only in
/// the context snapshots. Fall back to those, oldest first, so a compacted
/// session stays linked to the chain it came from.
pub fn handoff_source(sdir: &Path) -> Option<(String, String)> {
    if let Some(hit) = handoff_source_from_path(&messages_path(sdir), "mcode") {
        return Some(hit);
    }
    snapshot_files(sdir)
        .into_iter()
        .find_map(|path| handoff_source_from_path(&path, "mcode"))
}

/// Each message object of a transcript, in file order.
///
/// A line whose `message` is missing or not an object is skipped, the way
/// every reader here skips a line it cannot parse.
fn messages(path: &Path) -> Vec<Value> {
    read_jsonl(path)
        .into_iter()
        .filter_map(|d| dict_field(&d, "message").map(|m| Value::Object(m.clone())))
        .collect()
}

/// The `message` object of a transcript line, as a Value the shared text
/// helpers understand.
fn message_of(entry: &Value) -> Option<Value> {
    dict_field(entry, "message").map(|m| Value::Object(m.clone()))
}

/// What a user or assistant message said -- its text blocks joined, or ""
/// when it carried none (a pure tool call, a captionless screenshot).
///
/// MiniMax Code prepends `<system-reminder><agent-context>...</agent-context></system-reminder>`
/// to user prompts; strip those leading blocks so titles, previews and handoff
/// exports reflect what the user actually asked.
fn message_text(message: &Value) -> String {
    let is_user = message.get("role").and_then(|v| v.as_str()) == Some("user");
    let texts: Vec<&str> = list_field(message, "content")
        .iter()
        .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
        .map(|b| {
            let raw = block_text(b);
            if is_user {
                strip_leading_system_reminders(raw)
            } else {
                raw
            }
        })
        .filter(|t| !t.trim().is_empty())
        .collect();
    texts.join("\n\n")
}

/// Human-meaningful text of a toolCall block: the tool name and its
/// arguments. A term often appears only inside a call's arguments, which is
/// why the snippet and the literal scan both reach into them.
fn tool_call_text(block: &Value) -> String {
    let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let body = match block.get("arguments") {
        Some(Value::String(s)) => s.clone(),
        Some(v @ Value::Object(_)) | Some(v @ Value::Array(_)) => {
            serde_json::to_string(v).unwrap_or_default()
        }
        _ => String::new(),
    };
    let joined = [name, body.as_str()]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&joined, 400)
}

/// Every text one transcript line offers: what was said, what a tool
/// call carried, and -- when asked for -- what it returned and what the
/// model thought.
///
/// `with_tool_output` is the literal scan's setting (a term may appear only
/// in a result); the snippet reader leaves both off, because thinking runs
/// long and a result is not what a session was about.
pub fn record_texts(entry: &Value, with_tool_output: bool, with_thinking: bool) -> Vec<String> {
    let Some(message) = message_of(entry) else {
        return Vec::new();
    };
    let role = message.get("role").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(role, "user" | "assistant" | "toolResult") {
        return Vec::new();
    }
    if role == "toolResult" && !with_tool_output {
        return Vec::new();
    }
    let mut texts = Vec::new();
    for block in list_field(&message, "content") {
        if !block.is_object() {
            continue;
        }
        match block.get("type").and_then(|v| v.as_str()) {
            Some("text") => {
                let raw = block_text(block);
                let text = if role == "user" {
                    strip_leading_system_reminders(raw)
                } else {
                    raw
                };
                if !text.trim().is_empty() {
                    texts.push(text.to_string());
                }
            }
            Some("thinking") if with_thinking => {
                let thinking = block.get("thinking").and_then(|v| v.as_str()).unwrap_or("");
                if !thinking.trim().is_empty() {
                    texts.push(thinking.to_string());
                }
            }
            Some("toolCall") => {
                let text = tool_call_text(block);
                if !text.is_empty() {
                    texts.push(text);
                }
            }
            _ => {}
        }
    }
    texts
}

/// (genuine_title, first_prompt_at_all) from a session's user messages.
///
/// The runtime titles its own sessions, so this is only the fallback for a
/// row whose stored title is missing or blank -- but the fallback then has
/// to be as good as the other tools': injected reminders, pasted
/// transcripts and captionless screenshots name nothing.
fn first_prompt(path: &Path) -> (Option<String>, Option<String>) {
    let mut fallback = None;
    let mut title = None;
    for (i, message) in messages(path).into_iter().enumerate() {
        if i >= TITLE_SCAN_MESSAGES || (title.is_some() && fallback.is_some()) {
            break;
        }
        if message.get("role").and_then(|v| v.as_str()) != Some("user") {
            continue;
        }
        let text = message_text(&message);
        if text.trim().is_empty() {
            continue;
        }
        let stripped = flatten_whitespace(&text);
        if is_image_only(&stripped) || is_injected_or_pasted(&text) {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(truncate_chars(&stripped, 70));
        }
        if title.is_none() && !is_trivial_title(&stripped) {
            title = Some(truncate_chars(&stripped, 70));
        }
    }
    (title, fallback)
}

/// The stored title when it is a real one, else the first genuine
/// prompt, else the placeholder every tool's untitled row shows.
pub fn title(path: &Path, stored: Option<&str>) -> String {
    if let Some(t) = as_title_str(stored).filter(|s| !s.is_empty()) {
        return t;
    }
    let (genuine, fallback) = first_prompt(path);
    title_or_placeholder(genuine, fallback)
}

/// The runtime's state database, opened read-only, or None when there is
/// nothing to read.
///
/// Read-only never creates the file and never writes -- not even the WAL
/// checkpoint a read-write connection would perform -- which is what
/// sharing a database with a running app requires.
fn state_db(root: &Path) -> Option<Connection> {
    let db = root.join("v2").join("sqlite").join("runtime-state.sqlite");
    if !db.is_file() {
        return None;
    }
    Connection::open_with_flags(
        &db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}

const SESSION_COLUMNS: &[&str] = &[
    "session_id",
    "title",
    "workspace_dir",
    "created_at_ms",
    "updated_at_ms",
    "archived",
    "visibility",
    "session_kind",
    "parent_session_id",
];

/// One row of the state database.
#[derive(Default, Clone)]
pub struct SessionRow {
    pub title: Option<String>,
    pub workspace_dir: Option<String>,
    pub created_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
    pub archived: bool,
    pub visibility: Option<String>,
    pub session_kind: Option<String>,
    pub parent_session_id: Option<String>,
}

/// `{session id: row}` from a state database, or an empty map when it is
/// missing, locked, or of a schema this reader does not know.
///
/// A future runtime that renames a column is a store this reader cannot
/// see -- the same treatment an absent store gets, not a traceback over
/// every command at once.
fn session_rows(root: &Path) -> HashMap<String, SessionRow> {
    let Some(con) = state_db(root) else {
        return HashMap::new();
    };
    let sql = format!(
        "SELECT {} FROM local_runtime_sessions",
        SESSION_COLUMNS.join(", ")
    );
    let Ok(mut stmt) = con.prepare(&sql) else {
        return HashMap::new();
    };
    let Ok(mut rows) = stmt.query([]) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    while let Ok(Some(row)) = rows.next() {
        let sid: Option<String> = row.get(0).ok();
        let Some(sid) = sid.filter(|s| !s.is_empty()) else {
            continue;
        };
        let archived = match row.get_ref(5) {
            Ok(rusqlite::types::ValueRef::Integer(i)) => i != 0,
            Ok(rusqlite::types::ValueRef::Real(f)) => f != 0.0,
            Ok(rusqlite::types::ValueRef::Text(s)) => !s.is_empty(),
            _ => false,
        };
        out.insert(
            sid,
            SessionRow {
                title: row.get(1).ok().flatten(),
                workspace_dir: row.get(2).ok().flatten(),
                created_at_ms: row.get(3).ok().flatten(),
                updated_at_ms: row.get(4).ok().flatten(),
                archived,
                visibility: row.get(6).ok().flatten(),
                session_kind: row.get(7).ok().flatten(),
                parent_session_id: row.get(8).ok().flatten(),
            },
        );
    }
    out
}

/// State database paths for the machine's own writable MiniMax Code profiles
/// (excluding read-only extra homes).
pub fn writable_state_dbs(paths: &StorePaths) -> Vec<PathBuf> {
    roots(paths)
        .into_iter()
        .filter(|(_, extra)| extra.is_none())
        .map(|(root, _)| root.join("v2").join("sqlite").join("runtime-state.sqlite"))
        .collect()
}

/// True when `sid` carries `titleSource == "manual"` in `extra_data_json`.
pub fn has_custom_title(paths: &StorePaths, sid: &str) -> bool {
    if sid.is_empty() {
        return false;
    }
    for (root, _) in roots(paths) {
        let Some(con) = state_db(&root) else {
            continue;
        };
        let Ok(raw) = con.query_row(
            "SELECT extra_data_json FROM local_runtime_sessions WHERE session_id = ?1",
            [sid],
            |row| row.get::<_, Option<String>>(0),
        ) else {
            continue;
        };
        if let Some(text) = raw.filter(|s| !s.trim().is_empty()) {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) {
                if map.get("titleSource").and_then(|v| v.as_str()) == Some("manual") {
                    return true;
                }
            }
        }
    }
    false
}

/// The store keeps times as epoch milliseconds; the listing works in
/// whole seconds. A stamp that truncates to zero -- missing, or under a
/// second old -- reads as None, which is what the caller falls back
/// from: `relative_time` renders a zero stamp as "?".
fn epoch(ms: i64) -> Option<f64> {
    let secs = (ms as f64 / 1000.0).trunc();
    (secs != 0.0).then_some(secs)
}

/// True for a session the listing leaves out unless --all asks for it:
/// an archived one, a subagent's, or one the runtime keeps out of its own
/// list. An empty row (no state database) is visible -- the files alone
/// cannot say otherwise.
fn is_hidden(row: Option<&SessionRow>) -> bool {
    let Some(row) = row else {
        return false;
    };
    if row.archived {
        return true;
    }
    if row
        .parent_session_id
        .as_ref()
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    if row
        .session_kind
        .as_ref()
        .is_some_and(|k| !k.is_empty() && k != "conversation")
    {
        return true;
    }
    if row
        .visibility
        .as_ref()
        .is_some_and(|v| !v.is_empty() && v != "visible")
    {
        return true;
    }
    false
}

/// One record per MiniMax Code session, newest write winning per id.
///
/// A session with no user message at all is left out, the way claude's
/// empty sessions and kiro's are. Archived sessions, subagent runs and
/// anything the runtime hides appear only under --all.
pub fn light_records(paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
    let mut by_id: HashMap<String, LightRecord> = HashMap::new();
    // The ids in the order they were found. The listing sorts by timestamp
    // and keeps the rest of the order for the ties, so two sessions of the
    // same second have to come out in the same order every time -- a hash
    // map's iteration order would reshuffle them from run to run.
    let mut order: Vec<String> = Vec::new();
    for (root, extra_home) in roots(paths) {
        let rows = session_rows(&root);
        for sdir in session_dirs(&root) {
            let messages = messages_path(&sdir);
            if !messages.is_file() {
                continue;
            }
            let manifest = manifest_of(&sdir);
            let sid = manifest
                .get("sessionId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| id_from_dir_name(&sdir));
            let Some(sid) = sid else {
                continue;
            };
            let row = rows.get(&sid);
            if !show_all && is_hidden(row) {
                continue;
            }
            let Ok(mtime) = messages.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            let mtime_secs = mtime
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as f64)
                .unwrap_or(0.0);
            let ts = row
                .and_then(|r| r.updated_at_ms.and_then(epoch))
                .or_else(|| {
                    manifest
                        .get("updatedAtMs")
                        .and_then(|v| v.as_i64())
                        .and_then(epoch)
                })
                .unwrap_or(mtime_secs);
            let started = row
                .and_then(|r| r.created_at_ms.and_then(epoch))
                .or_else(|| {
                    manifest
                        .get("createdAtMs")
                        .and_then(|v| v.as_i64())
                        .and_then(epoch)
                })
                .unwrap_or(mtime_secs);
            if let Some(prev) = by_id.get(&sid) {
                if extra_home.is_some() && prev.extra_home.is_none() {
                    continue;
                }
                if prev.ts >= ts {
                    continue;
                }
            }
            // The runtime titles its own sessions, so the prompt scan is
            // only the fallback -- and a session nobody ever asked anything
            // of is not a session to list.
            let stored = row
                .and_then(|r| r.title.as_deref())
                .and_then(|t| as_title_str(Some(t)))
                .filter(|s| !s.is_empty());
            let (genuine, fallback) = if stored.is_some() {
                (None, None)
            } else {
                first_prompt(&messages)
            };
            if stored.is_none() && fallback.is_none() {
                continue; // nothing was ever asked: not a session to list
            }
            let cwd = row
                .and_then(|r| r.workspace_dir.clone())
                .filter(|c| !c.is_empty());
            let mut rec = LightRecord::new("mcode", sid.clone(), ts);
            rec.started = Some(started);
            rec.path = Some(sdir.clone());
            rec.dir = Some(sdir);
            rec.cwd = cwd;
            rec.title = Some(match stored {
                Some(t) => t,
                None => title_or_placeholder(genuine, fallback),
            });
            rec.extra_home = extra_home.clone();
            if !by_id.contains_key(&sid) {
                order.push(sid.clone());
            }
            by_id.insert(sid, rec);
        }
    }
    order
        .into_iter()
        .filter_map(|sid| by_id.remove(&sid))
        .collect()
}

/// Sorted full session ids that start with `prefix`. A bare hex prefix
/// also matches the `mvs_` form the ids carry.
pub fn resolve(paths: &StorePaths, prefix: &str) -> Vec<String> {
    let ids: Vec<String> = light_records(paths, true)
        .into_iter()
        .map(|r| r.id)
        .collect();
    let mut matches: Vec<String> = ids
        .iter()
        .filter(|id| id.starts_with(prefix))
        .cloned()
        .collect();
    if matches.is_empty() && !prefix.starts_with("mvs_") {
        let alt = format!("mvs_{prefix}");
        matches = ids.into_iter().filter(|id| id.starts_with(&alt)).collect();
    }
    matches.sort();
    matches.dedup();
    matches
}

pub fn session_dir(paths: &StorePaths, sid: &str) -> Option<PathBuf> {
    light_records(paths, true)
        .into_iter()
        .find(|r| r.id == sid)
        .and_then(|r| r.path)
}

pub fn session_cwd(paths: &StorePaths, sid: &str) -> Option<String> {
    light_records(paths, true)
        .into_iter()
        .find(|r| r.id == sid)
        .and_then(|r| r.cwd)
}

/// Visit snapshots oldest first, then the live transcript. Overlapping
/// generations repeat message IDs. Keep ID-less messages even when their
/// text matches, since the user may have sent the same prompt twice.
fn visit_history(sdir: &Path, users_only: bool, mut visit: impl FnMut(&Value)) {
    let mut seen = HashSet::new();
    let mut files = snapshot_files(sdir);
    files.push(messages_path(sdir));
    for path in files {
        crate::common::for_each_line_lossy(&path, |_, line| {
            // Listing counts every session. Skip large tool results before parsing.
            if users_only && !line.contains(r#""user""#) {
                return true;
            }
            let Ok(entry) = serde_json::from_str::<Value>(line) else {
                return true;
            };
            let Some(message) = entry.get("message") else {
                return true;
            };
            match message.get("role").and_then(Value::as_str) {
                Some("user") => {}
                Some("assistant") if !users_only => {}
                _ => return true,
            }
            if let Some(id) = entry.get("message_id").and_then(Value::as_str) {
                if !id.is_empty() && !seen.insert(id.to_owned()) {
                    return true;
                }
            }
            visit(message);
            true
        });
    }
}

pub fn turn_count(sdir: &Path) -> Option<usize> {
    let mut turns = 0;
    visit_history(sdir, true, |_| turns += 1);
    (turns > 0).then_some(turns)
}

/// Every user and assistant message of a session, in order, as the
/// (role, text) pairs a handoff export is built from.
///
/// Tool calls, their results and the model's thinking are left out, so the
/// export is what was said rather than everything that happened -- the same
/// line step's and claude's exporters hold.
pub fn handoff_messages(sdir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    visit_history(sdir, false, |message| {
        let text = message_text(message);
        if !text.trim().is_empty() {
            let role = message["role"].as_str().unwrap();
            out.push((role.to_owned(), text));
        }
    });
    out
}

/// Longer excerpt than a title, for `cw search`: sampled evenly across
/// the conversation (sample_stride -- first-N is not enough), what was
/// said plus what tool calls carried, thinking and results left out.
pub fn snippet(sdir: &Path, max_messages: usize, max_chars: usize) -> String {
    let mut texts: Vec<String> = Vec::new();
    for entry in read_jsonl(&messages_path(sdir)) {
        for text in record_texts(&entry, false, false) {
            let flat = flatten_whitespace(&text);
            if !flat.is_empty() {
                texts.push(flat);
            }
        }
    }
    let sampled = sample_stride(&texts, max_messages);
    join_with_fair_budget(&sampled, max_chars)
}

/// The last `window` bytes of a transcript, as complete lines, newest
/// first. A line cut by the seek fails to parse and the caller keeps walking
/// backwards, the same tolerance the forward readers have.
fn tail_lines(path: &Path, window: u64) -> Vec<Vec<u8>> {
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    use std::io::{Read, Seek, SeekFrom};
    let mut file = file;
    if file
        .seek(SeekFrom::Start(len.saturating_sub(window)))
        .is_err()
    {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    buf.split(|b| *b == b'\n')
        .filter(|l| !l.iter().all(|b| b.is_ascii_whitespace()))
        .rev()
        .map(|l| l.to_vec())
        .collect()
}

/// What the session ended on: the last thing anyone actually said.
///
/// Walks backwards past tool calls, tool results, thinking and injected
/// reminders to the newest text either party spoke -- the same filters the
/// other readers apply.
pub fn last_message(sdir: &Path) -> Option<String> {
    let path = messages_path(sdir);
    for raw in tail_lines(&path, 262_144) {
        let Ok(text) = std::str::from_utf8(&raw) else {
            continue;
        };
        let Ok(d) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let Some(message) = message_of(&d) else {
            continue;
        };
        let role = message.get("role").and_then(|v| v.as_str()).unwrap_or("");
        if role != "user" && role != "assistant" {
            continue;
        }
        let spoken = message_text(&message);
        if spoken.trim().is_empty() {
            continue;
        }
        if is_image_only(&spoken) || is_injected_or_pasted(&spoken) {
            continue;
        }
        return Some(spoken);
    }
    None
}

/// True when the `mcode` terminal CLI is on PATH -- the thing that
/// resumes a session by id and starts one from a prompt.
pub fn cli_on_path() -> bool {
    crate::zcode::which_on_path("mcode").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL_NAME: &str = "01-48-57-354-session_bXZzXzQyN2FmOTZiNzcyMTQ5NWE4YTAwNTdiOWIyMDc5NjYy";

    #[test]
    fn session_dir_names_match_the_runtime_shape() {
        // HH-MM-SS-mmm-session_<base64url id>
        assert!(is_session_dir_name(REAL_NAME));
        // A second without the milliseconds, an empty id, and a bare id are
        // all something else -- not a session directory.
        assert!(!is_session_dir_name("01-48-57-session_abc"));
        assert!(!is_session_dir_name("01-48-57-354-session_"));
        assert!(!is_session_dir_name("session_abc"));
        assert!(!is_session_dir_name("aa-bb-cc-dd-session_abc"));
    }

    #[test]
    fn id_comes_from_the_base64url_suffix() {
        let dir = Path::new("/tmp").join(REAL_NAME);
        assert_eq!(
            id_from_dir_name(&dir).as_deref(),
            Some("mvs_427af96b7721495a8a0057b9b2079662")
        );
        assert_eq!(
            id_from_dir_name(Path::new("/tmp/01-48-57-session_abc")),
            None
        );
    }

    #[test]
    fn epoch_treats_a_zero_stamp_as_missing() {
        // The listing falls back from a missing stamp to the file's own
        // timestamp, so a stamp that truncates to zero reads as absent.
        assert_eq!(epoch(0), None);
        assert_eq!(epoch(500), None);
        assert_eq!(epoch(1_700_000_000_000), Some(1_700_000_000.0));
    }

    #[test]
    fn strips_leading_agent_context_system_reminder_from_user_prompts() {
        let dir = std::env::temp_dir().join(format!(
            "cw_mcode_reminder_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(MESSAGES_FILE),
            concat!(
                "{\"message_id\":\"m1\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"<system-reminder>\\n<agent-context>\\n  sessionId: mvs_1\\n</agent-context>\\n</system-reminder>\\n\\nRetrain screw-hole detector\"}]}}\n",
                "{\"message_id\":\"m2\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"Training started.\"}]}}\n"
            ),
        )
        .unwrap();

        assert_eq!(title(&dir.join(MESSAGES_FILE), None), "Retrain screw-hole detector");
        assert_eq!(
            handoff_messages(&dir),
            vec![
                ("user".to_string(), "Retrain screw-hole detector".to_string()),
                ("assistant".to_string(), "Training started.".to_string()),
            ]
        );
        let snip = snippet(&dir, 12, 800);
        assert!(snip.contains("Retrain screw-hole detector"), "{snip}");
        assert!(!snip.contains("<system-reminder>"), "{snip}");

        let _ = fs::remove_dir_all(&dir);
    }

    /// A compacted session: the transcript opens with a `compactionSummary`
    /// and an assistant reply, and the context snapshot holds whatever the
    /// session opened with.
    fn compacted_session(dir: &Path, snapshot: &str) {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(dir.join("snapshots")).unwrap();
        fs::write(
            dir.join(MESSAGES_FILE),
            concat!(
                r#"{"message_id":"m1","turn_id":"t1:compaction","message":{"role":"compactionSummary","summary":"Goal: continue the AOI work"}}"#,
                "\n",
                r#"{"message_id":"m2","message":{"role":"assistant","content":[{"type":"text","text":"Training started."}]}}"#,
                "\n"
            ),
        )
        .unwrap();
        fs::write(
            dir.join("snapshots")
                .join("g000000000000--ctx_585aa882-2653-4062-9a7a-40d0ec842efd.jsonl"),
            snapshot,
        )
        .unwrap();
    }

    #[test]
    fn history_merges_overlapping_compactions_in_generation_order() {
        let dir = std::env::temp_dir().join(format!("cw_mcode_history_{}", std::process::id()));
        let first = r#"{"message_id":"u1","message":{"role":"user","content":[{"type":"text","text":"Start"}]}}"#;
        let reply = r#"{"message_id":"a1","message":{"role":"assistant","content":[{"type":"text","text":"Ready"}]}}"#;
        let next = r#"{"message_id":"u2","message":{"role":"user","content":[{"type":"text","text":"Go"}]}}"#;
        compacted_session(&dir, &format!("{first}\n{reply}"));
        fs::write(
            dir.join("snapshots/g000000000001--ctx_next.jsonl"),
            format!("{first}\n{reply}\nbroken\n{next}"),
        )
        .unwrap();
        let live = fs::read_to_string(messages_path(&dir)).unwrap();
        fs::write(messages_path(&dir), format!("{next}\n{live}")).unwrap();

        assert_eq!(turn_count(&dir), Some(2));
        assert_eq!(
            handoff_messages(&dir),
            vec![
                ("user".into(), "Start".into()),
                ("assistant".into(), "Ready".into()),
                ("user".into(), "Go".into()),
                ("assistant".into(), "Training started.".into()),
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn history_keeps_repeated_prompts_without_ids_or_snapshots() {
        let dir = std::env::temp_dir().join(format!("cw_mcode_plain_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let prompt = r#"{"message":{"role": "user","content":[{"type":"text","text":"Retry"}]}}"#;
        fs::write(messages_path(&dir), format!("{prompt}\n{prompt}")).unwrap();
        assert_eq!(turn_count(&dir), Some(2));
        assert_eq!(handoff_messages(&dir).len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_source_falls_back_to_a_context_snapshot_after_compaction() {
        let dir = std::env::temp_dir().join(format!("cw_mcode_snapshot_{}", std::process::id()));
        compacted_session(
            &dir,
            concat!(
                r#"{"message_id":"m0","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>\n<agent-context>\n  sessionId: mvs_1\n</agent-context>\n</system-reminder>\n\nContinue the work from this kiro session (sess_c9af39b8-4951-401a-b630-0eba142c3ae7). Read the complete conversation export."}]}}"#,
                "\n"
            ),
        );

        assert_eq!(
            handoff_source(&dir),
            Some((
                "kiro".to_string(),
                "sess_c9af39b8-4951-401a-b630-0eba142c3ae7".to_string()
            ))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_source_prefers_the_transcript_over_a_snapshot() {
        let dir = std::env::temp_dir().join(format!("cw_mcode_prefers_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("snapshots")).unwrap();
        fs::write(
            dir.join(MESSAGES_FILE),
            concat!(
                r#"{"message_id":"m1","message":{"role":"user","content":[{"type":"text","text":"Continue the work from this kiro session (sess_from_transcript). Go on."}]}}"#,
                "\n"
            ),
        )
        .unwrap();
        fs::write(
            dir.join("snapshots").join("g000000000000--ctx_old.jsonl"),
            concat!(
                r#"{"message_id":"m0","message":{"role":"user","content":[{"type":"text","text":"Continue the work from this agy session (00b8d2f5-cfd4-42ff-a2ac-0f6bbe45c3a0). Go on."}]}}"#,
                "\n"
            ),
        )
        .unwrap();

        assert_eq!(
            handoff_source(&dir),
            Some(("kiro".to_string(), "sess_from_transcript".to_string()))
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handoff_source_is_none_without_a_seed_in_transcript_or_snapshots() {
        let dir = std::env::temp_dir().join(format!("cw_mcode_noseed_{}", std::process::id()));
        compacted_session(
            &dir,
            concat!(
                r#"{"message_id":"m0","message":{"role":"user","content":[{"type":"text","text":"Retrain screw-hole detector"}]}}"#,
                "\n"
            ),
        );

        assert_eq!(handoff_source(&dir), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
