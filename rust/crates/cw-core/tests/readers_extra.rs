//! Additional reader fixtures, including reduced versioned records documented
//! in fixtures/README.md. Each test uses an isolated store.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cw_core::common::StorePaths;
use cw_core::stores::{agy, codex, mcode, opencode, step, zcode};
use rusqlite::Connection;
use serde_json::{json, Value};

struct TempHome {
    root: PathBuf,
}

impl TempHome {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cw_readers_extra_{tag}_{nanos}"));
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

fn write_lines(path: &Path, lines: &[Value]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut body = String::new();
    for line in lines {
        body.push_str(&serde_json::to_string(line).unwrap());
        body.push('\n');
    }
    fs::write(path, body).unwrap();
}

fn pairs(messages: Vec<(String, String)>) -> Value {
    json!(messages
        .into_iter()
        .map(|(role, text)| json!([role, text]))
        .collect::<Vec<_>>())
}

#[test]
fn codex_0_180_0_reader_fixture() {
    let home = TempHome::new("codex");
    let paths = home.paths();
    let sid = "01234567-89ab-4cde-8123-456789abcdef";
    let dir = paths.codex_home.join("sessions/2026/02/01");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("rollout-2026-02-01T07-00-00-{sid}.jsonl"));
    fs::write(&file, include_str!("fixtures/codex-0.180.0.jsonl")).unwrap();

    let records = codex::light_records(&paths);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, sid);
    assert_eq!(records[0].cwd.as_deref(), Some("/w"));
    assert_eq!(codex::rollout_title(&file), "Check the parser");
    assert_eq!(
        pairs(codex::handoff_messages(&file)),
        json!([["user", "Check the parser"], ["assistant", "Parser checked."]])
    );
}

#[test]
fn step_reader_fixture() {
    let home = TempHome::new("step");
    let paths = home.paths();
    let file = paths
        .step_sessions
        .join("proj")
        .join("2026-02-01T07-00-00_step-sess-0001.jsonl");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, include_str!("fixtures/step-schema-3.jsonl")).unwrap();

    let records = step::step_light_records(&paths, false);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, "step-sess-0001");
    assert_eq!(records[0].cwd.as_deref(), Some("/w"));
    assert_eq!(step::step_title(&file), "Optimize step prompt scanner");
    assert_eq!(step::step_title_with_name(&file), "Step Named Session");
    assert_eq!(step::step_session_cwd(&paths, "step-sess-0001").as_deref(), Some("/w"));
    assert_eq!(step::step_resolve(&paths, "step-s"), vec!["step-sess-0001"]);
    assert_eq!(
        pairs(step::step_handoff_messages(&file)),
        json!([
            ["user", "Optimize step prompt scanner"],
            ["assistant", "Scanner updated."]
        ])
    );
    let snippet = step::step_snippet(&file, 12, 800);
    assert!(snippet.contains("Optimize step prompt scanner"), "{snippet}");
    assert!(snippet.contains("Scanner updated."), "{snippet}");
}

#[test]
fn pi_reader_fixture() {
    let home = TempHome::new("pi");
    let paths = home.paths();
    let file = paths
        .pi_sessions
        .join("proj")
        .join("2026-02-01T06-00-00_pi-sess-0001.jsonl");
    write_lines(
        &file,
        &[
            json!({"type": "session", "id": "pi-sess-0001", "cwd": "/w", "timestamp": "2026-02-01T06:00:00Z", "name": "Pi Named Session"}),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "Hello pi"}]}}),
            json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "text", "text": "Hi from pi."}]}}),
        ],
    );

    let records = step::pi_light_records(&paths, false);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, "pi-sess-0001");
    assert_eq!(records[0].cwd.as_deref(), Some("/w"));
    assert_eq!(step::step_title(&file), "Hello pi");
    assert_eq!(step::step_title_with_name(&file), "Pi Named Session");
    assert_eq!(step::pi_session_cwd(&paths, "pi-sess-0001").as_deref(), Some("/w"));
    assert_eq!(step::pi_resolve(&paths, "pi-s"), vec!["pi-sess-0001"]);
    assert_eq!(
        pairs(step::step_handoff_messages(&file)),
        json!([["user", "Hello pi"], ["assistant", "Hi from pi."]])
    );
    let snippet = step::step_snippet(&file, 12, 800);
    assert!(snippet.contains("Hello pi"), "{snippet}");
    assert!(snippet.contains("Hi from pi."), "{snippet}");
}

#[test]
fn opencode_reader_fixture() {
    let home = TempHome::new("opencode");
    let paths = home.paths();
    fs::create_dir_all(paths.opencode_db.parent().unwrap()).unwrap();
    let con = Connection::open(&paths.opencode_db).unwrap();
    con.execute_batch(
        "CREATE TABLE session_v2 (
             id TEXT PRIMARY KEY, directory TEXT, title TEXT,
             time_created INTEGER, time_updated INTEGER,
             parent_id TEXT, time_archived INTEGER);
         CREATE TABLE session_message (
             session_id TEXT, seq INTEGER, type TEXT, data TEXT);
         INSERT INTO session_v2 VALUES
             ('op1', '/w', NULL, 1700000000000, 1700000001000, NULL, NULL);
         INSERT INTO session_message VALUES
             ('op1', 1, 'user', '{\"text\":\"Opencode prompt\"}');
         INSERT INTO session_message VALUES
             ('op1', 2, 'assistant',
              '{\"content\":[{\"type\":\"text\",\"text\":\"Opencode reply\"}]}');",
    )
    .unwrap();
    drop(con);

    assert_eq!(opencode::opencode_schema(&paths), Some("v2"));
    let records = opencode::light_records(&paths, false);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, "op1");
    // OpenCode reports POSIX-style directories; the reader converts them on Windows.
    let expected_cwd = if cfg!(windows) { r"\w" } else { "/w" };
    assert_eq!(records[0].cwd.as_deref(), Some(expected_cwd));
    assert_eq!(records[0].title.as_deref(), Some("Opencode prompt"));
    assert_eq!(records[0].ts, 1_700_000_001.0);
    assert_eq!(opencode::session_cwd(&paths, "op1").as_deref(), Some(expected_cwd));
    assert_eq!(opencode::resolve(&paths, "op"), vec!["op1"]);
    assert_eq!(opencode::session_turns(&paths, "op1"), Some(1));
    assert_eq!(
        pairs(opencode::handoff_messages(&paths, "op1")),
        json!([["user", "Opencode prompt"], ["assistant", "Opencode reply"]])
    );
    let snippet = opencode::snippet(&paths, "op1", 12, 800);
    assert!(snippet.contains("Opencode prompt"), "{snippet}");
    assert!(snippet.contains("Opencode reply"), "{snippet}");
}

#[test]
fn zcode_reader_fixture() {
    let home = TempHome::new("zcode");
    let paths = home.paths();
    fs::create_dir_all(paths.zcode_db.parent().unwrap()).unwrap();
    let con = Connection::open(&paths.zcode_db).unwrap();
    con.execute_batch(
        "CREATE TABLE session (
             id TEXT PRIMARY KEY, directory TEXT, title TEXT, title_source TEXT,
             time_title_updated INTEGER, time_created INTEGER, time_updated INTEGER,
             parent_id TEXT);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, sequence INTEGER, data TEXT);
         CREATE TABLE part (
             id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, sequence INTEGER, data TEXT);
         INSERT INTO session VALUES
             ('z1', '/w', NULL, NULL, 0, 1700000000000, 1700000001000, NULL);
         INSERT INTO message VALUES ('zm1', 'z1', 1, '{\"role\":\"user\"}');
         INSERT INTO message VALUES ('zm2', 'z1', 2, '{\"role\":\"assistant\"}');
         INSERT INTO part VALUES
             ('zp1', 'zm1', 'z1', 1, '{\"type\":\"text\",\"text\":\"Zcode prompt\"}');
         INSERT INTO part VALUES
             ('zp2', 'zm2', 'z1', 1, '{\"type\":\"text\",\"text\":\"Zcode reply\"}');",
    )
    .unwrap();
    drop(con);

    let records = zcode::light_records(&paths, false);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, "z1");
    assert_eq!(records[0].cwd.as_deref(), Some("/w"));
    assert_eq!(records[0].title.as_deref(), Some("Zcode prompt"));
    assert_eq!(records[0].ts, 1_700_000_001.0);
    assert_eq!(zcode::session_cwd(&paths, "z1").as_deref(), Some("/w"));
    assert_eq!(zcode::resolve(&paths, "z"), vec!["z1"]);
    assert_eq!(zcode::session_turns(&paths, "z1"), Some(1));
    assert_eq!(zcode::first_user_text(&paths, "z1"), "Zcode prompt");
    assert_eq!(zcode::last_message(&paths, "z1").as_deref(), Some("Zcode reply"));
    assert_eq!(
        pairs(zcode::handoff_messages(&paths, "z1")),
        json!([["user", "Zcode prompt"], ["assistant", "Zcode reply"]])
    );
    let snippet = zcode::snippet(&paths, "z1", 12, 800);
    assert!(snippet.contains("Zcode prompt"), "{snippet}");
    assert!(snippet.contains("Zcode reply"), "{snippet}");
}

#[test]
fn agy_reader_fixture() {
    let home = TempHome::new("agy");
    let paths = home.paths();
    let db = paths.agy_dir.join("conversation_summaries.db");
    fs::create_dir_all(paths.agy_dir.as_path()).unwrap();
    let con = Connection::open(&db).unwrap();
    con.execute_batch(
        "CREATE TABLE conversation_summaries (
             conversation_id TEXT PRIMARY KEY, title TEXT, preview TEXT,
             last_modified_time TEXT, workspace_uris TEXT,
             parent_conversation_id TEXT, nesting_depth INTEGER, step_count INTEGER);
         INSERT INTO conversation_summaries VALUES
             ('agy1', 'Agy Stored Title', 'Agy preview', '2026-02-01T08:00:00Z',
              '[\"file:///w\"]', NULL, 0, 1);",
    )
    .unwrap();
    drop(con);
    let transcript = paths
        .agy_dir
        .join("brain")
        .join("agy1")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    write_lines(
        &transcript,
        &[
            json!({"type": "USER_INPUT", "content": "Agy user prompt"}),
            json!({"type": "PLANNER_RESPONSE", "content": "Agy assistant reply"}),
        ],
    );

    assert_eq!(agy::agy_schema(&paths), Some("v1"));
    let records = agy::light_records(&paths, false);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, "agy1");
    assert_eq!(records[0].title.as_deref(), Some("Agy Stored Title"));
    assert_eq!(records[0].ts, 1_769_932_800.0);
    let expected_cwd = if cfg!(windows) { r"\w" } else { "/w" };
    assert_eq!(records[0].cwd.as_deref(), Some(expected_cwd));
    assert_eq!(agy::session_cwd(&paths, "agy1").as_deref(), Some(expected_cwd));
    assert_eq!(agy::resolve(&paths, "ag"), vec!["agy1"]);
    assert_eq!(agy::session_turns(&paths, "agy1"), Some(1));
    assert_eq!(
        pairs(agy::handoff_messages(&paths, "agy1")),
        json!([["user", "Agy user prompt"], ["assistant", "Agy assistant reply"]])
    );
    let snippet = agy::snippet(&paths, "agy1", 12, 800);
    assert!(snippet.contains("Agy user prompt"), "{snippet}");
    assert!(snippet.contains("Agy assistant reply"), "{snippet}");
}

#[test]
fn mcode_reader_fixture() {
    let home = TempHome::new("mcode");
    let paths = home.paths();
    let sid = "mvs_427af96b7721495a8a0057b9b2079662";
    let db_dir = home.root.join(".minimax").join("v2").join("sqlite");
    fs::create_dir_all(&db_dir).unwrap();
    let con = Connection::open(db_dir.join("runtime-state.sqlite")).unwrap();
    con.execute_batch(
        "CREATE TABLE local_runtime_sessions (
             session_id TEXT PRIMARY KEY, title TEXT, workspace_dir TEXT,
             created_at_ms INTEGER, updated_at_ms INTEGER, archived INTEGER,
             visibility TEXT, session_kind TEXT, parent_session_id TEXT);
         CREATE TABLE local_runtime_message_rows (
             id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, data_json TEXT);
         INSERT INTO local_runtime_sessions VALUES
             ('mvs_427af96b7721495a8a0057b9b2079662', 'Mcode Title', '/w',
              1700000000000, 1700000000000, 0, 'visible', 'conversation', NULL);
         INSERT INTO local_runtime_message_rows VALUES
             (1, 'mvs_427af96b7721495a8a0057b9b2079662', '{}');",
    )
    .unwrap();
    drop(con);
    let sdir = home
        .root
        .join(".minimax")
        .join("v2")
        .join("sessions")
        .join("2023")
        .join("11")
        .join("14")
        .join("22-13-20-000-session_bXZzXzQyN2FmOTZiNzcyMTQ5NWE4YTAwNTdiOWIyMDc5NjYy");
    fs::create_dir_all(&sdir).unwrap();
    fs::write(
        sdir.join("manifest.json"),
        format!(
            "{{\"schemaVersion\":1,\"sessionId\":\"{sid}\",\"createdAtMs\":1700000000000,\"updatedAtMs\":1700000000000}}"
        ),
    )
    .unwrap();
    fs::write(sdir.join("messages.jsonl"), include_str!("fixtures/mcode-schema-1.jsonl")).unwrap();

    let records = mcode::light_records(&paths, false);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, sid);
    assert_eq!(records[0].cwd.as_deref(), Some("/w"));
    assert_eq!(records[0].title.as_deref(), Some("Mcode Title"));
    assert_eq!(mcode::session_cwd(&paths, sid).as_deref(), Some("/w"));
    assert_eq!(mcode::resolve(&paths, "mvs_"), vec![sid]);
    assert_eq!(mcode::turn_count(&sdir), Some(1));
    assert_eq!(mcode::last_message(&sdir).as_deref(), Some("Mcode reply"));
    assert_eq!(
        pairs(mcode::handoff_messages(&sdir)),
        json!([["user", "Mcode prompt"], ["assistant", "Mcode reply"]])
    );
    let snippet = mcode::snippet(&sdir, 12, 800);
    assert!(snippet.contains("Mcode prompt"), "{snippet}");
    assert!(snippet.contains("Mcode reply"), "{snippet}");
}
