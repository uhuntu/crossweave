use std::collections::HashSet;
use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::color::ColorConfig;
use crate::common::{read_json, read_jsonl, StorePaths, TOOLS};
use crate::stores::{agy, claude, codex, kimi, kiro, opencode, step, zcode as zcode_store};
use crate::zcode;

const TOOL_WIDTH: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Empty,
    Missing,
    Broken,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Empty => "empty",
            Status::Missing => "missing",
            Status::Broken => "broken",
        }
    }

    fn color_code(self) -> &'static str {
        match self {
            Status::Ok => "32",
            Status::Empty => "33",
            Status::Missing => "2",
            Status::Broken => "31",
        }
    }
}

fn verdict(files: usize, records: usize) -> (Status, usize, Option<String>) {
    if files > 0 && records == 0 {
        return (
            Status::Broken,
            0,
            Some(format!(
                "{files} transcript file(s) resolved to no sessions -- the records may not be the shape this reader knows"
            )),
        );
    }
    if records > 0 {
        let note = if files > records {
            Some(format!("{files} files on disk"))
        } else {
            None
        };
        return (Status::Ok, records, note);
    }
    (Status::Empty, 0, None)
}

fn count_claude_jsonl(root: &Path) -> usize {
    let mut total = 0usize;
    let Ok(projects) = fs::read_dir(root) else {
        return 0;
    };
    for proj in projects.flatten() {
        let Some(pname) = proj.file_name().into_string().ok() else {
            continue;
        };
        if pname.starts_with('.') {
            continue;
        }
        let ppath = proj.path();
        if !ppath.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(&ppath) else {
            continue;
        };
        for f in files.flatten() {
            let Some(fname) = f.file_name().into_string().ok() else {
                continue;
            };
            if fname.starts_with('.') || !fname.ends_with(".jsonl") {
                continue;
            }
            if f.path().exists() {
                total += 1;
            }
        }
    }
    total
}

fn claude_notes(claude_dir: &Path, records: usize) -> Vec<String> {
    let mut notes = Vec::new();
    let history_path = claude_dir.join("history.jsonl");
    if history_path.is_file() {
        let mut sids = HashSet::new();
        for d in read_jsonl(&history_path) {
            if let Some(sid) = d
                .as_object()
                .and_then(|m| m.get("sessionId"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                sids.insert(sid.to_string());
            }
        }
        if sids.len() > records {
            notes.push(format!(
                "{} in history.jsonl vs {records} on disk",
                sids.len()
            ));
        }
    }

    let settings_path = claude_dir.join("settings.json");
    if settings_path.is_file() {
        if let Some(Value::Object(settings)) = read_json(&settings_path) {
            let days = settings.get("cleanupPeriodDays");
            let warn = match days {
                None | Some(Value::Null) => true,
                Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v <= 30.0),
                _ => false,
            };
            if warn {
                notes.push("cleanupPeriodDays unset/<=30 (auto-deletes >30d)".to_string());
            }
        }
    }
    notes
}

fn check_claude(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let root = &paths.claude_projects;
    if !root.is_dir() {
        return (Status::Missing, 0, None);
    }
    let files = count_claude_jsonl(root);
    let records = claude::light_records(paths).len();
    let (state, count, note) = verdict(files, records);
    let mut notes = Vec::new();
    if let Some(n) = note {
        notes.push(n);
    }
    if let Some(claude_dir) = root.parent() {
        notes.extend(claude_notes(claude_dir, records));
    }
    let joined = (!notes.is_empty()).then(|| notes.join("; "));
    (state, count, joined)
}

fn codex_total_files(root: &Path) -> usize {
    let mut total = 0usize;
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            // `os.walk(..., followlinks=False)` yields symlinked files in filenames,
            // and only skips recursing symlinked directories.
            if !path.is_dir() {
                total += 1;
            }
            continue;
        }
        if meta.is_dir() {
            total += codex_total_files(&path);
        } else {
            total += 1;
        }
    }
    total
}

fn check_codex(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let root = paths.codex_home.join("sessions");
    if !root.is_dir() {
        return (Status::Missing, 0, None);
    }
    let files = codex::rollout_files(&paths.codex_home).len();
    let total_files = codex_total_files(&root);
    let records = codex::light_records(paths).len();
    if total_files > 0 && records == 0 {
        return (
            Status::Broken,
            0,
            Some(format!(
                "{total_files} transcript file(s) resolved to no sessions -- the records may not be the shape this reader knows"
            )),
        );
    }
    let (state, count, note) = verdict(files, records);
    let mut notes = Vec::new();
    if let Some(n) = note {
        notes.push(n);
    }
    if total_files > files {
        notes.push(format!(
            "{} unrecognized file(s) skipped",
            total_files - files
        ));
    }
    let joined = (!notes.is_empty()).then(|| notes.join("; "));
    (state, count, joined)
}

fn check_kimi(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let index = paths.kimi_home.join("session_index.jsonl");
    if !index.is_file() {
        return (Status::Missing, 0, None);
    }
    let idx_count = kimi::kimi_index(&paths.kimi_home).len();
    let records = kimi::light_records(paths, true).len();
    verdict(idx_count, records)
}

fn check_step(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let root = &paths.step_sessions;
    if !root.is_dir() {
        return (Status::Missing, 0, None);
    }
    let files = step::tree_store_files(root).len();
    let records = step::step_light_records(paths, true).len();
    verdict(files, records)
}

fn check_pi(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let root = &paths.pi_sessions;
    if !root.is_dir() {
        return (Status::Missing, 0, None);
    }
    let files = step::tree_store_files(root).len();
    let records = step::pi_light_records(paths, true).len();
    verdict(files, records)
}

fn check_opencode(paths: &StorePaths) -> (Status, usize, Option<String>) {
    if !paths.opencode_db.is_file() {
        return (Status::Missing, 0, None);
    }
    match opencode::opencode_schema(paths) {
        None => (
            Status::Broken,
            0,
            Some("the store exists but cannot be opened".to_string()),
        ),
        Some("legacy") => (
            Status::Broken,
            0,
            Some(
                "an opencode 1.x store (session/message/part tables) -- this reader knows the 2.x session_v2 layout"
                    .to_string(),
            ),
        ),
        Some("v2") => (
            Status::Ok,
            opencode::light_records(paths, true).len(),
            None,
        ),
        Some(_) => (
            Status::Broken,
            0,
            Some("the db opens but has no session_v2/session_message tables -- schema changed?".to_string()),
        ),
    }
}

fn check_zcode(paths: &StorePaths) -> (Status, usize, Option<String>) {
    if !paths.zcode_db.is_file() {
        return (Status::Missing, 0, None);
    }
    let Ok(con) = Connection::open_with_flags(
        &paths.zcode_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return (
            Status::Broken,
            0,
            Some("the store exists but cannot be opened".to_string()),
        );
    };
    for table in ["session", "message", "part"] {
        if con
            .prepare(&format!("SELECT 1 FROM {table} LIMIT 1"))
            .and_then(|mut stmt| stmt.query([]).map(|_| ()))
            .is_err()
        {
            return (
                Status::Broken,
                0,
                Some("the db opens but is missing a table this reader queries (session/message/part) -- schema changed?".to_string()),
            );
        }
    }
    drop(con);
    let records = zcode_store::light_records(paths, true).len();
    let note = if zcode::zcode_cli_on_path() {
        "CLI on PATH"
    } else {
        "desktop app only"
    };
    (Status::Ok, records, Some(note.to_string()))
}

fn check_agy(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let db = paths.agy_dir.join("conversation_summaries.db");
    if !db.is_file() {
        return (Status::Missing, 0, None);
    }
    match agy::agy_schema(paths) {
        None => (
            Status::Broken,
            0,
            Some("the store exists but cannot be opened".to_string()),
        ),
        Some("v1") => (Status::Ok, agy::light_records(paths, true).len(), None),
        Some(_) => (
            Status::Broken,
            0,
            Some(
                "the db opens but has no conversation_summaries table -- schema changed?"
                    .to_string(),
            ),
        ),
    }
}

fn check_kiro(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let root = paths.kiro_home.join("sessions");
    if !root.is_dir() {
        return (Status::Missing, 0, None);
    }
    let mut files = 0usize;
    for ws in read_dirs(&root) {
        for s in read_dirs(&ws) {
            if s.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("sess_"))
            {
                files += 1;
            }
        }
    }
    let records = kiro::light_records(paths).len();
    verdict(files, records)
}

/// MiniMax Code dated session directories under the runtime data dir.
///
/// The state database beside them is what carries titles and workspaces, so
/// its absence is not a broken store -- it is a listing with first-prompt
/// titles and no directories, and the note says so rather than the verdict
/// claiming health it cannot see.
fn check_mcode(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let root = paths.home.join(".minimax");
    let sessions_dir = root.join("v2").join("sessions");
    if !sessions_dir.is_dir() {
        return (Status::Missing, 0, None);
    }
    let mut files = 0usize;
    for y in read_dirs(&sessions_dir) {
        for m in read_dirs(&y) {
            for d in read_dirs(&m) {
                for s in read_dirs(&d) {
                    if s.join("messages.jsonl").is_file() {
                        files += 1;
                    }
                }
            }
        }
    }
    let records = crate::stores::mcode::light_records(paths, true).len();
    let (state, count, note) = verdict(files, records);
    if state != Status::Ok {
        return (state, count, note);
    }
    let has_db = root
        .join("v2")
        .join("sqlite")
        .join("runtime-state.sqlite")
        .is_file();
    let mut parts = vec![if crate::stores::mcode::cli_on_path() {
        "CLI on PATH".to_string()
    } else {
        "no mcode CLI on PATH".to_string()
    }];
    if !has_db {
        parts.push("no state db: titles from first prompts, no directories".to_string());
    }
    let suffix = parts.join("; ");
    let note = match note {
        Some(n) => Some(format!("{n}; {suffix}")),
        None => Some(suffix),
    };
    (Status::Ok, count, note)
}

fn read_dirs(path: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = fs::read_dir(path) else {
        return Vec::new();
    };
    let mut out: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    out.sort();
    out
}

type CheckFn = fn(&StorePaths) -> (Status, usize, Option<String>);

const CHECKS: &[(&str, CheckFn)] = &[
    ("claude", check_claude),
    ("codex", check_codex),
    ("kimi", check_kimi),
    ("step", check_step),
    ("pi", check_pi),
    ("opencode", check_opencode),
    ("zcode", check_zcode),
    ("agy", check_agy),
    ("kiro", check_kiro),
    ("mcode", check_mcode),
];

pub fn cmd_doctor(paths: &StorePaths, argv: &[String]) -> i32 {
    let mut tool_filter: Option<&str> = None;
    let mut i = 0usize;
    while i < argv.len() {
        let a = &argv[i];
        if a == "--tool" {
            let Some(val) = argv.get(i + 1) else {
                eprintln!("cw doctor: --tool requires a value");
                return 1;
            };
            let Some(&matched) = TOOLS.iter().find(|&&t| t == val.as_str()) else {
                eprintln!("cw doctor: --tool must be one of {}", TOOLS.join(", "));
                return 1;
            };
            tool_filter = Some(matched);
            i += 2;
        } else {
            eprintln!("cw doctor: unknown option '{a}'");
            return 1;
        }
    }

    let color = ColorConfig::from_env();
    let mut worst = 0i32;

    for &(tool, check) in CHECKS {
        if let Some(filter) = tool_filter {
            if tool != filter {
                continue;
            }
        }
        let (status, count, note) = check(paths);
        if status == Status::Broken {
            worst = 1;
        }
        let name = format!("{tool:<TOOL_WIDTH$}");
        let status_padded = format!("{:<7}", status.as_str());
        let painted_status = color.paint(&status_padded, &[status.color_code()]);
        let counts = format!("{count} session{}", if count == 1 { "" } else { "s" });
        let counts_padded = format!("{counts:>6}");
        let mut line = format!("{name} {painted_status} {counts_padded}");
        if let Some(n) = note {
            line.push_str(&format!("  ({n})"));
        }
        println!("{}", line.trim_end());
    }

    worst
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn doctor_checks_each_tool_exactly_once() {
        let mut expected = TOOLS.to_vec();
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(expected.len(), TOOLS.len(), "duplicate tool in TOOLS");
        let mut checked: Vec<_> = CHECKS.iter().map(|&(name, _)| name).collect();
        checked.sort_unstable();
        assert_eq!(checked, expected);
    }

    #[test]
    fn doctor_empty_missing_and_broken_stores() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("cw_doctor_test_{nanos}"));
        fs::create_dir_all(&tmp).unwrap();
        let paths = StorePaths::for_home(&tmp);

        // Empty world -> all missing -> exit 0
        assert_eq!(cmd_doctor(&paths, &[]), 0);

        // Broken zcode DB -> exit 1
        fs::create_dir_all(paths.zcode_db.parent().unwrap()).unwrap();
        let con = Connection::open(&paths.zcode_db).unwrap();
        con.execute("CREATE TABLE bogus (id TEXT)", []).unwrap();
        drop(con);
        assert_eq!(cmd_doctor(&paths, &["--tool".into(), "zcode".into()]), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn doctor_kiro_missing_ok_and_broken() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("cw_doctor_kiro_test_{nanos}"));
        fs::create_dir_all(&tmp).unwrap();
        let paths = StorePaths::for_home(&tmp);

        assert_eq!(check_kiro(&paths).0, Status::Missing);

        let sdir = paths
            .kiro_home
            .join("sessions")
            .join("ws1")
            .join("sess_k1");
        fs::create_dir_all(&sdir).unwrap();
        fs::write(
            sdir.join("session.json"),
            include_str!("../tests/fixtures/kiro-schema-1.0.0.json"),
        )
        .unwrap();
        fs::write(
            sdir.join("messages.jsonl"),
            r#"{"payload":{"type":"user","content":"hello"}}"#,
        )
        .unwrap();
        assert_eq!(kiro::stored_title(&sdir).as_deref(), Some("Kiro"));
        let (status, count, _) = check_kiro(&paths);
        assert_eq!((status, count), (Status::Ok, 1));

        // A session directory without a readable transcript is a broken store,
        // not a silently empty one.
        fs::remove_file(sdir.join("messages.jsonl")).unwrap();
        assert_eq!(check_kiro(&paths).0, Status::Broken);

        let _ = fs::remove_dir_all(&tmp);
    }
}
