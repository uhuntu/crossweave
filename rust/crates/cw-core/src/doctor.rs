use std::collections::HashSet;
use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::color::ColorConfig;
use crate::common::{for_each_line_lossy, plural_word, read_json, read_jsonl, StorePaths, TOOLS};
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
            Some(format!(
                "{files} {} on disk",
                plural_word(files, "file", "files")
            ))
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

fn count_non_empty_lines(path: &Path) -> usize {
    let mut count = 0usize;
    for_each_line_lossy(path, |_idx, line| {
        if !line.trim().is_empty() {
            count += 1;
        }
        true
    });
    count
}

fn sqlite_queries_ok(con: &Connection, queries: &[&str]) -> bool {
    queries.iter().all(|sql| {
        con.prepare(sql)
            .and_then(|mut stmt| stmt.query([]).map(|_| ()))
            .is_ok()
    })
}

fn open_sqlite_ro(path: &Path) -> Option<Connection> {
    let con = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    sqlite_queries_ok(&con, &["SELECT 1 FROM sqlite_master LIMIT 1"]).then_some(con)
}

fn check_kimi(paths: &StorePaths) -> (Status, usize, Option<String>) {
    let index = paths.kimi_home.join("session_index.jsonl");
    if !index.is_file() {
        return (Status::Missing, 0, None);
    }
    let idx_count = kimi::kimi_index(&paths.kimi_home)
        .len()
        .max(count_non_empty_lines(&index));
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
        Some("v2") => {
            let Some(con) = open_sqlite_ro(&paths.opencode_db) else {
                return (
                    Status::Broken,
                    0,
                    Some("the store exists but cannot be opened".to_string()),
                );
            };
            if !sqlite_queries_ok(
                &con,
                &[
                    "SELECT id, directory, title, time_created, time_updated, parent_id, time_archived FROM session_v2 LIMIT 1",
                    "SELECT session_id, type, data, seq FROM session_message LIMIT 1",
                ],
            ) {
                return (
                    Status::Broken,
                    0,
                    Some(
                        "the db opens but session_v2/session_message columns changed -- schema changed?"
                            .to_string(),
                    ),
                );
            }
            drop(con);
            (
                Status::Ok,
                opencode::light_records(paths, true).len(),
                None,
            )
        }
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
    let Some(con) = open_sqlite_ro(&paths.zcode_db) else {
        return (
            Status::Broken,
            0,
            Some("the store exists but cannot be opened".to_string()),
        );
    };
    for table in ["session", "message", "part"] {
        if !sqlite_queries_ok(&con, &[&format!("SELECT 1 FROM {table} LIMIT 1")]) {
            return (
                Status::Broken,
                0,
                Some("the db opens but is missing a table this reader queries (session/message/part) -- schema changed?".to_string()),
            );
        }
    }
    if !sqlite_queries_ok(
        &con,
        &[
            "SELECT id, directory, title, time_created, time_updated, parent_id FROM session LIMIT 1",
            "SELECT id, session_id, sequence, data FROM message LIMIT 1",
            "SELECT message_id, sequence, data FROM part LIMIT 1",
        ],
    ) {
        return (
            Status::Broken,
            0,
            Some(
                "the db opens but session/message/part columns changed -- schema changed?"
                    .to_string(),
            ),
        );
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
        Some("v1") => {
            let Some(con) = open_sqlite_ro(&db) else {
                return (
                    Status::Broken,
                    0,
                    Some("the store exists but cannot be opened".to_string()),
                );
            };
            if !sqlite_queries_ok(
                &con,
                &[
                    "SELECT conversation_id, title, preview, last_modified_time, workspace_uris, parent_conversation_id, nesting_depth FROM conversation_summaries LIMIT 1",
                ],
            ) {
                return (
                    Status::Broken,
                    0,
                    Some(
                        "the db opens but conversation_summaries columns changed -- schema changed?"
                            .to_string(),
                    ),
                );
            }
            drop(con);
            (Status::Ok, agy::light_records(paths, true).len(), None)
        }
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
    let state_db = root.join("v2").join("sqlite").join("runtime-state.sqlite");
    let mut parts = vec![if crate::stores::mcode::cli_on_path() {
        "CLI on PATH".to_string()
    } else {
        "no mcode CLI on PATH".to_string()
    }];
    if !state_db.is_file() {
        parts.push("no state db: titles from first prompts, no directories".to_string());
    } else {
        let readable = open_sqlite_ro(&state_db).is_some_and(|con| {
            sqlite_queries_ok(
                &con,
                &[
                    "SELECT session_id, title, workspace_dir, created_at_ms, updated_at_ms, archived, visibility, session_kind, parent_session_id FROM local_runtime_sessions LIMIT 1",
                ],
            )
        });
        if !readable {
            parts.push(
                "state db unreadable/schema changed: titles from first prompts, no directories"
                    .to_string(),
            );
        }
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

    struct TempHome {
        root: std::path::PathBuf,
    }

    impl TempHome {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "cw_doctor_{tag}_{}_{}_{id}",
                std::process::id(),
                nanos
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn paths(&self) -> StorePaths {
            StorePaths::for_home(&self.root)
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn doctor_tool(paths: &StorePaths, tool: &str) -> i32 {
        cmd_doctor(paths, &["--tool".into(), tool.into()])
    }

    #[test]
    fn doctor_kiro_corrupted_and_drifted_records() {
        let home = TempHome::new("kiro_corrupt");
        let paths = home.paths();
        let sdir = paths
            .kiro_home
            .join("sessions")
            .join("ws1")
            .join("sess_k1");
        fs::create_dir_all(&sdir).unwrap();

        // Corrupted session.json -> broken
        fs::write(sdir.join("session.json"), "{truncated").unwrap();
        fs::write(
            sdir.join("messages.jsonl"),
            r#"{"payload":{"type":"user","content":"hello"}}"#,
        )
        .unwrap();
        let (status, count, note) = check_kiro(&paths);
        assert_eq!((status, count), (Status::Broken, 0));
        assert!(note.as_deref().unwrap_or("").contains("resolved to no sessions"));
        assert_eq!(doctor_tool(&paths, "kiro"), 1);

        // Valid session.json + corrupted messages.jsonl -> broken
        fs::write(
            sdir.join("session.json"),
            include_str!("../tests/fixtures/kiro-schema-1.0.0.json"),
        )
        .unwrap();
        fs::write(sdir.join("messages.jsonl"), "not-json\n").unwrap();
        assert_eq!(check_kiro(&paths).0, Status::Broken);
        assert_eq!(doctor_tool(&paths, "kiro"), 1);

        // Drifted messages.jsonl (missing payload wrapper) -> broken
        fs::write(
            sdir.join("messages.jsonl"),
            r#"{"role":"user","text":"drifted shape"}"#,
        )
        .unwrap();
        assert_eq!(check_kiro(&paths).0, Status::Broken);
        assert_eq!(doctor_tool(&paths, "kiro"), 1);

        // One valid session beside one corrupted session -> ok with file-count note
        let good = paths
            .kiro_home
            .join("sessions")
            .join("ws1")
            .join("sess_k2");
        fs::create_dir_all(&good).unwrap();
        fs::write(
            good.join("session.json"),
            include_str!("../tests/fixtures/kiro-schema-1.0.0.json"),
        )
        .unwrap();
        fs::write(
            good.join("messages.jsonl"),
            r#"{"payload":{"type":"user","content":"valid"}}"#,
        )
        .unwrap();
        let (status, count, note) = check_kiro(&paths);
        assert_eq!((status, count), (Status::Ok, 1));
        assert_eq!(note.as_deref(), Some("2 files on disk"));
        assert_eq!(doctor_tool(&paths, "kiro"), 0);
    }

    #[test]
    fn doctor_codex_filename_drift_and_unrecognized_files() {
        let home = TempHome::new("codex_drift");
        let paths = home.paths();
        let dir = paths.codex_home.join("sessions").join("2026/02/01");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(check_codex(&paths).0, Status::Empty);

        // Filename drift (no UUID in rollout name, plus non-jsonl file) -> broken
        fs::write(
            dir.join("rollout-2026-02-01T07-00-00-no-uuid.jsonl"),
            include_str!("../tests/fixtures/codex-0.180.0.jsonl"),
        )
        .unwrap();
        fs::write(dir.join("session.json"), "{}").unwrap();
        let (status, count, note) = check_codex(&paths);
        assert_eq!((status, count), (Status::Broken, 0));
        assert!(note.as_deref().unwrap_or("").contains("2 transcript file(s)"));
        assert_eq!(doctor_tool(&paths, "codex"), 1);

        // Adding a recognizable UUID rollout turns it ok with skipped-file note
        let sid = "01234567-89ab-4cde-8123-456789abcdef";
        fs::write(
            dir.join(format!("rollout-2026-02-01T07-00-00-{sid}.jsonl")),
            include_str!("../tests/fixtures/codex-0.180.0.jsonl"),
        )
        .unwrap();
        let (status, count, note) = check_codex(&paths);
        assert_eq!((status, count), (Status::Ok, 1));
        let note = note.unwrap_or_default();
        assert!(note.contains("2 files on disk"), "{note}");
        assert!(note.contains("1 unrecognized file(s) skipped"), "{note}");
        assert_eq!(doctor_tool(&paths, "codex"), 0);
    }

    #[test]
    fn doctor_kimi_corrupted_and_drifted_index() {
        let home = TempHome::new("kimi_corrupt");
        let paths = home.paths();
        fs::create_dir_all(&paths.kimi_home).unwrap();
        let index = paths.kimi_home.join("session_index.jsonl");

        // Empty index -> empty
        fs::write(&index, "\n").unwrap();
        assert_eq!(check_kimi(&paths).0, Status::Empty);
        assert_eq!(doctor_tool(&paths, "kimi"), 0);

        // Corrupted (non-JSON) index -> broken
        fs::write(&index, "{truncated-json\n").unwrap();
        let (status, count, note) = check_kimi(&paths);
        assert_eq!((status, count), (Status::Broken, 0));
        assert!(note.as_deref().unwrap_or("").contains("resolved to no sessions"));
        assert_eq!(doctor_tool(&paths, "kimi"), 1);

        // Drifted JSON keys (renamed sessionId/sessionDir) -> broken
        fs::write(&index, "{\"id\":\"k1\",\"dir\":\"/w\"}\n").unwrap();
        assert_eq!(check_kimi(&paths).0, Status::Broken);
        assert_eq!(doctor_tool(&paths, "kimi"), 1);

        // Valid index -> ok
        let sdir = paths.kimi_home.join("wd_w").join("k1");
        fs::create_dir_all(&sdir).unwrap();
        fs::write(
            &index,
            format!(
                "{}\n",
                serde_json::json!({"sessionId": "k1", "sessionDir": sdir})
            ),
        )
        .unwrap();
        assert_eq!(check_kimi(&paths), (Status::Ok, 1, None));
        assert_eq!(doctor_tool(&paths, "kimi"), 0);
    }

    #[test]
    fn doctor_opencode_corrupted_legacy_and_schema_drift() {
        let home = TempHome::new("opencode_drift");
        let paths = home.paths();
        fs::create_dir_all(paths.opencode_db.parent().unwrap()).unwrap();

        // Corrupt non-SQLite file -> broken ("cannot be opened")
        fs::write(&paths.opencode_db, "not a sqlite database").unwrap();
        let (status, count, note) = check_opencode(&paths);
        assert_eq!((status, count), (Status::Broken, 0));
        assert!(note.as_deref().unwrap_or("").contains("cannot be opened"));
        assert_eq!(doctor_tool(&paths, "opencode"), 1);

        // Legacy 1.x layout (session/message/part) -> broken with 1.x hint
        fs::remove_file(&paths.opencode_db).unwrap();
        let con = Connection::open(&paths.opencode_db).unwrap();
        con.execute_batch(
            "CREATE TABLE session (id TEXT);
             CREATE TABLE message (id TEXT);
             CREATE TABLE part (id TEXT);",
        )
        .unwrap();
        drop(con);
        let (status, _, note) = check_opencode(&paths);
        assert_eq!(status, Status::Broken);
        assert!(note.as_deref().unwrap_or("").contains("opencode 1.x store"));
        assert_eq!(doctor_tool(&paths, "opencode"), 1);

        // Unknown table layout (e.g. session_v3) -> broken
        fs::remove_file(&paths.opencode_db).unwrap();
        let con = Connection::open(&paths.opencode_db).unwrap();
        con.execute("CREATE TABLE session_v3 (id TEXT)", []).unwrap();
        drop(con);
        let (status, _, note) = check_opencode(&paths);
        assert_eq!(status, Status::Broken);
        assert!(note
            .as_deref()
            .unwrap_or("")
            .contains("no session_v2/session_message tables"));
        assert_eq!(doctor_tool(&paths, "opencode"), 1);

        // Column drift on session_v2 -> broken
        fs::remove_file(&paths.opencode_db).unwrap();
        let con = Connection::open(&paths.opencode_db).unwrap();
        con.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, cwd TEXT);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, seq INTEGER, type TEXT, data TEXT);",
        )
        .unwrap();
        drop(con);
        let (status, _, note) = check_opencode(&paths);
        assert_eq!(status, Status::Broken);
        assert!(note.as_deref().unwrap_or("").contains("columns changed"));
        assert_eq!(doctor_tool(&paths, "opencode"), 1);

        // Valid v2 fixture -> ok
        fs::remove_file(&paths.opencode_db).unwrap();
        let con = Connection::open(&paths.opencode_db).unwrap();
        con.execute_batch(include_str!("../tests/fixtures/opencode-2.2.6.sql"))
            .unwrap();
        drop(con);
        assert_eq!(check_opencode(&paths), (Status::Ok, 1, None));
        assert_eq!(doctor_tool(&paths, "opencode"), 0);
    }

    #[test]
    fn doctor_zcode_corrupted_and_schema_drift() {
        let home = TempHome::new("zcode_drift");
        let paths = home.paths();
        fs::create_dir_all(paths.zcode_db.parent().unwrap()).unwrap();

        // Corrupt non-SQLite file -> broken ("cannot be opened")
        fs::write(&paths.zcode_db, "not a sqlite database").unwrap();
        let (status, count, note) = check_zcode(&paths);
        assert_eq!((status, count), (Status::Broken, 0));
        assert!(note.as_deref().unwrap_or("").contains("cannot be opened"));
        assert_eq!(doctor_tool(&paths, "zcode"), 1);

        // Missing part table -> broken ("missing a table")
        fs::remove_file(&paths.zcode_db).unwrap();
        let con = Connection::open(&paths.zcode_db).unwrap();
        con.execute_batch(
            "CREATE TABLE session (id TEXT);
             CREATE TABLE message (id TEXT);",
        )
        .unwrap();
        drop(con);
        let (status, _, note) = check_zcode(&paths);
        assert_eq!(status, Status::Broken);
        assert!(note.as_deref().unwrap_or("").contains("missing a table"));
        assert_eq!(doctor_tool(&paths, "zcode"), 1);

        // Column drift on session table -> broken ("columns changed")
        fs::remove_file(&paths.zcode_db).unwrap();
        let con = Connection::open(&paths.zcode_db).unwrap();
        con.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, cwd TEXT);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, sequence INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, sequence INTEGER, data TEXT);",
        )
        .unwrap();
        drop(con);
        let (status, _, note) = check_zcode(&paths);
        assert_eq!(status, Status::Broken);
        assert!(note.as_deref().unwrap_or("").contains("columns changed"));
        assert_eq!(doctor_tool(&paths, "zcode"), 1);

        // Valid fixture -> ok
        fs::remove_file(&paths.zcode_db).unwrap();
        let con = Connection::open(&paths.zcode_db).unwrap();
        con.execute_batch(include_str!("../tests/fixtures/zcode-desktop-0.16.9.sql"))
            .unwrap();
        drop(con);
        let (status, count, _) = check_zcode(&paths);
        assert_eq!((status, count), (Status::Ok, 1));
        assert_eq!(doctor_tool(&paths, "zcode"), 0);
    }

    #[test]
    fn doctor_agy_corrupted_and_schema_drift() {
        let home = TempHome::new("agy_drift");
        let paths = home.paths();
        fs::create_dir_all(&paths.agy_dir).unwrap();
        let db = paths.agy_dir.join("conversation_summaries.db");

        // Corrupt non-SQLite file -> broken ("cannot be opened")
        fs::write(&db, "not a sqlite database").unwrap();
        let (status, count, note) = check_agy(&paths);
        assert_eq!((status, count), (Status::Broken, 0));
        assert!(note.as_deref().unwrap_or("").contains("cannot be opened"));
        assert_eq!(doctor_tool(&paths, "agy"), 1);

        // Missing conversation_summaries table -> broken
        fs::remove_file(&db).unwrap();
        let con = Connection::open(&db).unwrap();
        con.execute("CREATE TABLE summaries_v2 (id TEXT)", [])
            .unwrap();
        drop(con);
        let (status, _, note) = check_agy(&paths);
        assert_eq!(status, Status::Broken);
        assert!(note
            .as_deref()
            .unwrap_or("")
            .contains("no conversation_summaries table"));
        assert_eq!(doctor_tool(&paths, "agy"), 1);

        // Column drift on conversation_summaries -> broken
        fs::remove_file(&db).unwrap();
        let con = Connection::open(&db).unwrap();
        con.execute(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT)",
            [],
        )
        .unwrap();
        drop(con);
        let (status, _, note) = check_agy(&paths);
        assert_eq!(status, Status::Broken);
        assert!(note.as_deref().unwrap_or("").contains("columns changed"));
        assert_eq!(doctor_tool(&paths, "agy"), 1);

        // Valid fixture -> ok
        fs::remove_file(&db).unwrap();
        let con = Connection::open(&db).unwrap();
        con.execute_batch(include_str!("../tests/fixtures/agy-user-version-3.sql"))
            .unwrap();
        drop(con);
        assert_eq!(check_agy(&paths), (Status::Ok, 1, None));
        assert_eq!(doctor_tool(&paths, "agy"), 0);
    }

    #[test]
    fn doctor_mcode_corrupted_transcript_and_state_db_drift() {
        let home = TempHome::new("mcode_drift");
        let paths = home.paths();
        let sessions = paths.home.join(".minimax/v2/sessions");
        fs::create_dir_all(&sessions).unwrap();
        assert_eq!(check_mcode(&paths).0, Status::Empty);

        let sid = "mvs_427af96b7721495a8a0057b9b2079662";
        let sdir = sessions.join(
            "2023/11/14/22-13-20-000-session_bXZzXzQyN2FmOTZiNzcyMTQ5NWE4YTAwNTdiOWIyMDc5NjYy",
        );
        fs::create_dir_all(&sdir).unwrap();
        fs::write(
            sdir.join("manifest.json"),
            format!(
                "{{\"schemaVersion\":1,\"sessionId\":\"{sid}\",\"createdAtMs\":1700000000000,\"updatedAtMs\":1700000000000}}"
            ),
        )
        .unwrap();

        // Corrupted messages.jsonl with no state DB -> broken
        fs::write(sdir.join("messages.jsonl"), "{truncated\n").unwrap();
        assert_eq!(check_mcode(&paths).0, Status::Broken);
        assert_eq!(doctor_tool(&paths, "mcode"), 1);

        // Drifted messages.jsonl shape (missing nested message.content) -> broken
        fs::write(
            sdir.join("messages.jsonl"),
            "{\"role\":\"user\",\"text\":\"drifted\"}\n",
        )
        .unwrap();
        assert_eq!(check_mcode(&paths).0, Status::Broken);
        assert_eq!(doctor_tool(&paths, "mcode"), 1);

        // Valid messages.jsonl without state DB -> ok with fallback note
        fs::write(
            sdir.join("messages.jsonl"),
            include_str!("../tests/fixtures/mcode-schema-1.jsonl"),
        )
        .unwrap();
        let (status, count, note) = check_mcode(&paths);
        assert_eq!((status, count), (Status::Ok, 1));
        assert!(note.as_deref().unwrap_or("").contains("no state db"));
        assert_eq!(doctor_tool(&paths, "mcode"), 0);

        // Corrupted non-SQLite runtime-state.sqlite -> ok with unreadable state db note
        let db = paths
            .home
            .join(".minimax/v2/sqlite/runtime-state.sqlite");
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        fs::write(&db, "not a sqlite database").unwrap();
        let (status, count, note) = check_mcode(&paths);
        assert_eq!((status, count), (Status::Ok, 1));
        assert!(note
            .as_deref()
            .unwrap_or("")
            .contains("state db unreadable/schema changed"));

        // Schema-drifted runtime-state.sqlite (missing columns) -> same warning note
        fs::remove_file(&db).unwrap();
        let con = Connection::open(&db).unwrap();
        con.execute(
            "CREATE TABLE local_runtime_sessions (session_id TEXT PRIMARY KEY, title TEXT)",
            [],
        )
        .unwrap();
        drop(con);
        let (status, count, note) = check_mcode(&paths);
        assert_eq!((status, count), (Status::Ok, 1));
        assert!(note
            .as_deref()
            .unwrap_or("")
            .contains("state db unreadable/schema changed"));

        // Valid runtime-state.sqlite -> warning disappears
        fs::remove_file(&db).unwrap();
        let con = Connection::open(&db).unwrap();
        con.execute_batch(
            "CREATE TABLE local_runtime_sessions (
                 session_id TEXT PRIMARY KEY, title TEXT, workspace_dir TEXT,
                 created_at_ms INTEGER, updated_at_ms INTEGER, archived INTEGER,
                 visibility TEXT, session_kind TEXT, parent_session_id TEXT);",
        )
        .unwrap();
        drop(con);
        let (status, count, note) = check_mcode(&paths);
        assert_eq!((status, count), (Status::Ok, 1));
        assert!(!note.as_deref().unwrap_or("").contains("state db"));
    }

    #[test]
    fn doctor_claude_step_and_pi_empty_ok_and_corrupt_settings() {
        let home = TempHome::new("claude_step_pi");
        let paths = home.paths();

        // Empty directories -> empty
        fs::create_dir_all(&paths.claude_projects).unwrap();
        fs::create_dir_all(&paths.step_sessions).unwrap();
        fs::create_dir_all(&paths.pi_sessions).unwrap();
        assert_eq!(check_claude(&paths).0, Status::Empty);
        assert_eq!(check_step(&paths).0, Status::Empty);
        assert_eq!(check_pi(&paths).0, Status::Empty);

        // Claude with corrupt settings.json and history.jsonl does not panic
        let cproj = paths.claude_projects.join("-w");
        fs::create_dir_all(&cproj).unwrap();
        fs::write(
            cproj.join("c1.jsonl"),
            include_str!("../tests/fixtures/claude-2.1.92.jsonl"),
        )
        .unwrap();
        let cdir = paths.claude_projects.parent().unwrap();
        fs::write(cdir.join("settings.json"), "{not-json").unwrap();
        fs::write(
            cdir.join("history.jsonl"),
            "{corrupt\n{\"sessionId\":\"c1\"}\n{\"sessionId\":\"c2\"}\n",
        )
        .unwrap();
        let (status, count, note) = check_claude(&paths);
        assert_eq!((status, count), (Status::Ok, 1));
        assert!(note
            .as_deref()
            .unwrap_or("")
            .contains("2 in history.jsonl vs 1 on disk"));

        // Step & Pi valid fixtures -> ok
        let sfile = paths
            .step_sessions
            .join("proj/2026-02-01T07-00-00_step-sess-0001.jsonl");
        fs::create_dir_all(sfile.parent().unwrap()).unwrap();
        fs::write(&sfile, include_str!("../tests/fixtures/step-schema-3.jsonl")).unwrap();
        assert_eq!(check_step(&paths), (Status::Ok, 1, None));

        let pfile = paths
            .pi_sessions
            .join("proj/2026-02-01T06-00-00_pi-sess-0001.jsonl");
        fs::create_dir_all(pfile.parent().unwrap()).unwrap();
        fs::write(&pfile, include_str!("../tests/fixtures/pi-schema-3.jsonl")).unwrap();
        assert_eq!(check_pi(&paths), (Status::Ok, 1, None));
    }
}
