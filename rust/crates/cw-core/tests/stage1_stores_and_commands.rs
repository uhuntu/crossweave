use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cw_core::cache::{read_list_cache, write_list_cache};
use cw_core::color::ColorConfig;
use cw_core::common::StorePaths;
use cw_core::list::{parse_list_args, run_list};
use cw_core::model::{LightRecord, ListCacheEntry};
use cw_core::resume::{cmd_resume, ResumeAction};
use cw_core::show::cmd_show;
use cw_core::stores::{
    gather_light_records, is_tool_started_row, resolve_any_id, resolve_row_at, resolve_tool,
    session_handoff_details, session_last_message, session_turns,
};
use rusqlite::Connection;
use serde_json::json;

struct TempHome {
    root: PathBuf,
}

impl TempHome {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cw_core_test_{tag}_{nanos}"));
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

fn write_lines(path: &Path, lines: &[serde_json::Value]) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let mut body = String::new();
    for line in lines {
        body.push_str(&serde_json::to_string(line).unwrap());
        body.push('\n');
    }
    fs::write(path, body).unwrap();
}

fn seed_all_nine_stores(home: &Path, workdir: &Path, extra_home: &Path) -> f64 {
    let base_ts = 1_770_000_000.0;
    let wd = workdir.to_string_lossy().into_owned();
    // Both CLIs name the project folder by turning the path's separators (and,
    // on Windows, the drive colon) into '-'; a raw `C:\...` would nest folders.
    let wd_slug = wd.replace(['/', '\\', ':'], "-");

    // 1. claude: parent + /clear child + custom-title + handoff + empty session
    let claude_proj = home.join(".claude").join("projects").join(&wd_slug);
    let claude_parent = "11111111-1111-4111-8111-111111111111";
    let claude_child = "22222222-2222-4222-8222-222222222222";
    let claude_empty = "33333333-3333-4333-8333-333333333333";

    write_lines(
        &claude_proj.join(format!("{claude_parent}.jsonl")),
        &[
            json!({
                "type": "user",
                "timestamp": "2026-02-01T10:00:00Z",
                "message": {"role": "user", "content": "Refactor SQLite parser for stores"}
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-02-01T10:01:00Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "Updated sqlite schema queries."}]}
            }),
        ],
    );
    write_lines(
        &claude_proj.join(format!("{claude_child}.jsonl")),
        &[
            json!({
                "type": "user",
                "timestamp": "2026-02-01T10:05:00Z",
                "message": {"role": "user", "content": format!("Continue the work from this claude session ({claude_parent})\n\n# Crossweave handoff from claude\n")}
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-02-01T10:06:00Z",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "Finished integration tests."}]}
            }),
            json!({"type": "custom-title", "customTitle": "SQLite Store Parity"}),
        ],
    );
    // The folded listing and cache use the newest session, even on coarse clocks.
    for (id, offset) in [(claude_parent, 60), (claude_child, 120)] {
        fs::File::options()
            .write(true)
            .open(claude_proj.join(format!("{id}.jsonl")))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(base_ts as u64 + offset))
            .unwrap();
    }
    write_lines(
        &claude_proj.join(format!("{claude_empty}.jsonl")),
        &[json!({"type": "file-history-snapshot", "snapshot": {}})],
    );

    // 2. codex: normal jsonl + zstd rollout + fork + subagent
    let codex_dir = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("02")
        .join("01");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_main = "019c0000-0000-7000-8000-000000000001";
    let codex_fork = "019c0000-0000-7000-8000-000000000002";
    let codex_sub = "019c0000-0000-7000-8000-000000000003";

    let zst_lines = format!(
        "{}\n{}\n{}\n",
        json!({"type": "session_meta", "timestamp": "2026-02-01T09:00:00Z", "payload": {"id": codex_main, "cwd": wd}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Build codex zstd rollout reader"}]}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Added streaming zstd decoder."}]}}),
    );
    let compressed = zstd::encode_all(zst_lines.as_bytes(), 3).unwrap();
    fs::write(
        codex_dir.join(format!(
            "rollout-2026-02-01T09-00-00-{codex_main}.jsonl.zst"
        )),
        compressed,
    )
    .unwrap();

    write_lines(
        &codex_dir.join(format!("rollout-2026-02-01T09-10-00-{codex_fork}.jsonl")),
        &[
            json!({"type": "session_meta", "timestamp": "2026-02-01T09:10:00Z", "payload": {"id": codex_fork, "cwd": wd, "forked_from_id": codex_main}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Fork branch experiment"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Tested fork branch."}]}}),
        ],
    );
    write_lines(
        &codex_dir.join(format!("rollout-2026-02-01T09-15-00-{codex_sub}.jsonl")),
        &[
            json!({"type": "session_meta", "timestamp": "2026-02-01T09:15:00Z", "payload": {"id": codex_sub, "cwd": wd, "source": {"subagent": {"thread_spawn": {"parent_thread_id": codex_main}}}}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Subagent worker"}]}}),
        ],
    );

    // 3. kimi: active + archived
    let kimi_home = home.join(".kimi-code");
    let kimi_active = "kimi-active-0001";
    let kimi_arch = "kimi-arch-0002";
    let kimi_sdir1 = kimi_home.join("sessions").join("ws").join(kimi_active);
    let kimi_sdir2 = kimi_home.join("sessions").join("ws").join(kimi_arch);
    fs::create_dir_all(&kimi_sdir1).unwrap();
    fs::create_dir_all(&kimi_sdir2).unwrap();
    write_lines(
        &kimi_home.join("session_index.jsonl"),
        &[
            json!({"sessionId": kimi_active, "sessionDir": kimi_sdir1, "workDir": wd}),
            json!({"sessionId": kimi_arch, "sessionDir": kimi_sdir2, "workDir": wd}),
        ],
    );
    fs::write(
        kimi_sdir1.join("state.json"),
        json!({"cwd": wd, "updatedAt": 1770000100000i64, "createdAt": 1770000050000i64, "title": "Kimi Cache Rewrite", "titleKind": "generated"}).to_string(),
    )
    .unwrap();
    write_lines(
        &kimi_sdir1.join("wire.jsonl"),
        &[
            json!({"type": "turn.prompt", "input": [{"type": "text", "text": "Implement kimi reader"}]}),
            json!({"type": "context.append_loop_event", "event": {"type": "content.part", "part": {"type": "text", "text": "Done kimi reader."}}}),
        ],
    );
    fs::write(
        kimi_sdir2.join("state.json"),
        json!({"cwd": wd, "updatedAt": 1770000090000i64, "archived": true, "title": "Archived Kimi"}).to_string(),
    )
    .unwrap();

    // 4. kiro: sess_* dir + messages.jsonl + placeholder title fallback
    let kiro_sdir = home
        .join(".kiro")
        .join("sessions")
        .join("ws1")
        .join("sess_kiro1234");
    fs::create_dir_all(&kiro_sdir).unwrap();
    fs::write(
        kiro_sdir.join("session.json"),
        json!({
            "id": "sess_kiro1234",
            "title": "new kiro session",
            "workspacePaths": [wd],
            "createdAt": "2026-02-01T08:00:00Z",
            "lastModifiedAt": "2026-02-01T08:30:00Z"
        })
        .to_string(),
    )
    .unwrap();
    write_lines(
        &kiro_sdir.join("messages.jsonl"),
        &[
            json!({"payload": {"type": "user", "content": "Check kiro store parity"}}),
            json!({"payload": {"type": "assistant", "content": "Kiro turns parsed."}}),
        ],
    );

    // 5. step & 6. pi
    let step_dir = home
        .join(".stepcode")
        .join("agent")
        .join("sessions")
        .join(&wd_slug);
    write_lines(
        &step_dir.join("2026-02-01T07-00-00_step-sess-0001.jsonl"),
        &[
            json!({"type": "session", "id": "step-sess-0001", "cwd": wd, "timestamp": "2026-02-01T07:00:00Z"}),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "Optimize step prompt scanner"}]}}),
            json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "text", "text": "Optimized."}]}}),
        ],
    );
    write_lines(
        &step_dir.join("2026-02-01T07-05-00_subagent-hidden.jsonl"),
        &[json!({"type": "session", "id": "subagent-hidden", "cwd": wd})],
    );

    let pi_dir = home
        .join(".pi")
        .join("agent")
        .join("sessions")
        .join(&wd_slug);
    write_lines(
        &pi_dir.join("2026-02-01T06-00-00_pi-sess-0001.jsonl"),
        &[
            json!({"type": "session", "id": "pi-sess-0001", "cwd": wd, "timestamp": "2026-02-01T06:00:00Z", "name": "Pi Named Session"}),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "Hello pi"}]}}),
        ],
    );

    // 7. opencode SQLite (v2: session_v2 + session_message)
    let oc_db = home
        .join(".local")
        .join("share")
        .join("opencode")
        .join("opencode.db");
    fs::create_dir_all(oc_db.parent().unwrap()).unwrap();
    let con = Connection::open(&oc_db).unwrap();
    con.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, time_archived INTEGER);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, seq INTEGER, type TEXT, data TEXT);",
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_v2 VALUES (?1, 'p1', NULL, ?2, 'Opencode Session Title', 1770000000000, 1770000020000, NULL)",
        rusqlite::params!["ses_oc0001", wd],
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_message VALUES ('sm1', 'ses_oc0001', 1, 'user', ?1)",
        rusqlite::params![json!({"text": "Run opencode test"}).to_string()],
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_message VALUES ('sm2', 'ses_oc0001', 2, 'assistant', ?1)",
        rusqlite::params![
            json!({"content": [{"type": "text", "text": "Opencode response."}]}).to_string()
        ],
    )
    .unwrap();
    drop(con);

    // 8. zcode SQLite
    let zc_db = home.join(".zcode").join("cli").join("db").join("db.sqlite");
    fs::create_dir_all(zc_db.parent().unwrap()).unwrap();
    let con = Connection::open(&zc_db).unwrap();
    con.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, parent_id TEXT);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, sequence INTEGER, data TEXT);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, sequence INTEGER, data TEXT);",
    )
    .unwrap();
    con.execute(
        "INSERT INTO session VALUES ('zc-sess-0001', ?1, 'Zcode Custom Title', 1769999000000, 1769999500000, NULL)",
        rusqlite::params![wd],
    )
    .unwrap();
    con.execute(
        "INSERT INTO session VALUES ('zc-sub-0002', ?1, 'Zcode Child', 1769999000000, 1769999600000, 'zc-sess-0001')",
        rusqlite::params![wd],
    )
    .unwrap();
    con.execute(
        "INSERT INTO message VALUES ('zm1', 'zc-sess-0001', 1, '{\"role\":\"user\"}')",
        [],
    )
    .unwrap();
    con.execute(
        "INSERT INTO part VALUES ('zp1', 'zm1', 1, '{\"type\":\"text\",\"text\":\"Investigate zcode tui\"}')",
        [],
    )
    .unwrap();
    con.execute(
        "INSERT INTO message VALUES ('zm2', 'zc-sess-0001', 2, '{\"role\":\"assistant\"}')",
        [],
    )
    .unwrap();
    con.execute(
        "INSERT INTO part VALUES ('zp2', 'zm2', 1, '{\"type\":\"text\",\"text\":\"Checked zcode state.\"}')",
        [],
    )
    .unwrap();
    drop(con);

    // 9. agy: conversation_summaries.db + ACP transcript + deleted manifest + agy_titles.json
    let agy_dir = home.join(".gemini").join("antigravity");
    let agy_acp = home.join(".gemini").join("antigravity-acp");
    fs::create_dir_all(&agy_dir).unwrap();
    let agy_db = agy_dir.join("conversation_summaries.db");
    let con = Connection::open(&agy_db).unwrap();
    con.execute_batch(
        "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT, preview TEXT, last_modified_time TEXT, workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER);",
    )
    .unwrap();
    con.execute(
        "INSERT INTO conversation_summaries VALUES ('agy-live-0001', 'Agy Stored Title', 'Preview', '2026-02-01T05:00:00Z', ?1, NULL, 0)",
        rusqlite::params![format!("file://{wd}")],
    )
    .unwrap();
    con.execute(
        "INSERT INTO conversation_summaries VALUES ('agy-deleted-0002', 'Deleted Agy', 'Preview', '2026-02-01T05:10:00Z', ?1, NULL, 0)",
        rusqlite::params![format!("file://{wd}")],
    )
    .unwrap();
    drop(con);

    let del_manifest = home
        .join(".cache")
        .join("crossweave")
        .join("deleted")
        .join("agy-agy-deleted-0002")
        .join("manifest.json");
    fs::create_dir_all(del_manifest.parent().unwrap()).unwrap();
    fs::write(
        &del_manifest,
        json!({"tool": "agy", "id": "agy-deleted-0002"}).to_string(),
    )
    .unwrap();

    let titles_file = home
        .join(".config")
        .join("crossweave")
        .join("agy_titles.json");
    fs::create_dir_all(titles_file.parent().unwrap()).unwrap();
    fs::write(
        &titles_file,
        json!({"agy-live-0001": "Custom Renamed Agy"}).to_string(),
    )
    .unwrap();

    write_lines(
        &agy_acp
            .join("brain")
            .join("agy-acp-0003")
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl"),
        &[
            json!({"type": "USER_INPUT", "created_at": "2026-02-01T05:30:00Z", "content": "<USER_REQUEST>\nFix ACP transcript\n</USER_REQUEST>"}),
            json!({"type": "PLANNER_RESPONSE", "created_at": "2026-02-01T05:31:00Z", "content": "Fixed ACP parser."}),
        ],
    );
    fs::create_dir_all(agy_acp.join("conversations")).unwrap();
    fs::write(
        agy_acp.join("conversations").join("agy-acp-0003.meta"),
        json!({"cwd": wd}).to_string(),
    )
    .unwrap();

    // Extra home session
    let extra_step = extra_home
        .join(".stepcode")
        .join("agent")
        .join("sessions")
        .join(&wd_slug);
    write_lines(
        &extra_step.join("2026-02-01T04-00-00_extra-step-0001.jsonl"),
        &[
            json!({"type": "session", "id": "extra-step-0001", "cwd": wd, "timestamp": "2026-02-01T04:00:00Z"}),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "Remote workspace step task"}]}}),
        ],
    );

    base_ts + 4000.0
}

#[test]
fn scans_all_nine_stores_and_respects_filters() {
    let tmp = TempHome::new("nine_stores");
    let workdir = tmp.root.join("proj");
    let extra_home = tmp.root.join("backup-home");
    fs::create_dir_all(&workdir).unwrap();
    let now = seed_all_nine_stores(&tmp.root, &workdir, &extra_home);

    let mut paths = StorePaths::for_home(&tmp.root);
    paths.extra_homes = vec![extra_home];
    let recs = gather_light_records(&paths, None, false);

    let has = |tool: &str, id: &str| recs.iter().any(|r| r.tool == tool && r.id == id);
    assert!(has("claude", "11111111-1111-4111-8111-111111111111"));
    assert!(has("claude", "22222222-2222-4222-8222-222222222222"));
    assert!(has("codex", "019c0000-0000-7000-8000-000000000001"));
    assert!(has("codex", "019c0000-0000-7000-8000-000000000002"));
    assert!(has("kimi", "kimi-active-0001"));
    assert!(
        !has("kimi", "kimi-arch-0002"),
        "archived kimi hidden by default"
    );
    assert!(has("kiro", "sess_kiro1234"));
    assert!(has("step", "step-sess-0001"));
    assert!(!has("step", "subagent-hidden"));
    assert!(has("pi", "pi-sess-0001"));
    assert!(has("opencode", "ses_oc0001"));
    assert!(has("zcode", "zc-sess-0001"));
    assert!(
        !has("zcode", "zc-sub-0002"),
        "zcode child hidden by default"
    );
    assert!(has("agy", "agy-live-0001"));
    assert!(!has("agy", "agy-deleted-0002"), "deleted agy excluded");
    assert!(has("agy", "agy-acp-0003"));
    assert!(has("step", "extra-step-0001"));

    // Codex subagent is filtered out by `is_tool_started_row` in default listing
    let codex_sub_rec = recs
        .iter()
        .find(|r| r.id == "019c0000-0000-7000-8000-000000000003")
        .unwrap();
    let sub_row = resolve_row_at(&paths, codex_sub_rec, now);
    assert!(is_tool_started_row(&paths, &sub_row, Some(codex_sub_rec)));

    // show_all = true reveals archived/child rows
    let all_recs = gather_light_records(&paths, None, true);
    assert!(all_recs
        .iter()
        .any(|r| r.tool == "kimi" && r.id == "kimi-arch-0002"));
    assert!(all_recs
        .iter()
        .any(|r| r.tool == "zcode" && r.id == "zc-sub-0002"));

    // Prefix resolution works across tools (including sess_ shorthand on kiro / ses_ on opencode)
    assert_eq!(
        resolve_tool(&paths, "kiro", "kiro1234"),
        vec!["sess_kiro1234"]
    );
    assert_eq!(
        resolve_tool(&paths, "opencode", "oc0001"),
        vec!["ses_oc0001"]
    );
    assert_eq!(resolve_any_id(&paths, "zc-sess-").len(), 1);

    // Turns + last message + handoff details
    let claude_child = recs
        .iter()
        .find(|r| r.id == "22222222-2222-4222-8222-222222222222")
        .unwrap();
    assert_eq!(session_turns(&paths, claude_child), Some(1));
    assert_eq!(
        session_last_message(&paths, claude_child).as_deref(),
        Some("Finished integration tests.")
    );
    let (_title, md) = session_handoff_details(&paths, "claude", &claude_child.id).unwrap();
    assert!(md.contains("Finished integration tests."));

    let agy_rec = recs.iter().find(|r| r.id == "agy-live-0001").unwrap();
    assert_eq!(agy_rec.title.as_deref(), Some("Custom Renamed Agy"));

    // Listing renders folded topic + table + writes compatible last_list.json
    let mut buf = Vec::new();
    let parsed = parse_list_args(&["--limit".into(), "20".into()]).unwrap();
    run_list(
        &mut buf,
        &paths,
        &parsed,
        ColorConfig {
            enabled: false,
            has_256: false,
        },
        now,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("SQLite Store Parity"));
    assert!(
        output.contains("⧉ 2"),
        "expected folded topic marker in:\n{output}"
    );
    assert!(output.contains("Custom Renamed Agy"));
    assert!(output.contains("Fix ACP transcript"));
    assert!(
        !output.contains("Subagent worker"),
        "codex subagent row must be omitted from default listing"
    );
    assert!(
        !output.contains("Deleted Agy"),
        "deleted agy must stay omitted"
    );

    let cached = read_list_cache(&paths.list_cache_file);
    assert!(!cached.is_empty());
    let claude_cache_entry = cached
        .iter()
        .find(|e| e.id == "22222222-2222-4222-8222-222222222222")
        .expect("claude child should be in cache");
    assert_eq!(
        claude_cache_entry.topic_members.as_ref().map(|m| m.len()),
        Some(2),
        "folded row cache entry must preserve topic members"
    );
}

#[test]
fn vault_badges_and_topic_summary_render() {
    let tmp = TempHome::new("vault_badges");
    let workdir = tmp.root.join("proj");
    let extra_home = tmp.root.join("extra");
    let vault = tmp.root.join("vault");
    fs::create_dir_all(&workdir).unwrap();
    let now = seed_all_nine_stores(&tmp.root, &workdir, &extra_home);

    // Vault notes live in <project_dir>/*.md with `session: "..."` and `noted: ...`
    let proj_notes = vault.join("proj");
    fs::create_dir_all(&proj_notes).unwrap();
    fs::write(
        proj_notes.join("2026-02-01-kimi.md"),
        "---\nsession: \"kimi-active-0001\"\nnoted: 2020-01-01T00:00\n---\n\nStale note body\n",
    )
    .unwrap();
    fs::write(
        proj_notes.join("2026-02-01-claude.md"),
        "---\nsession: \"22222222-2222-4222-8222-222222222222\"\nnoted: 2030-01-01T00:00\n---\n\nFresh note\n",
    )
    .unwrap();
    let wiki_dir = vault.join("_wiki");
    fs::create_dir_all(&wiki_dir).unwrap();
    fs::write(
        wiki_dir.join("Architecture.md"),
        "---\nkind: cw-wiki\nsources: [\"agy agy-live-0001\"]\n---\n\nWiki\n",
    )
    .unwrap();

    let mut paths = StorePaths::for_home(&tmp.root);
    paths.vault_dir = Some(vault);

    let parsed = parse_list_args(&["--limit".into(), "all".into()]).unwrap();
    let mut buf = Vec::new();
    run_list(
        &mut buf,
        &paths,
        &parsed,
        ColorConfig {
            enabled: false,
            has_256: false,
        },
        now,
    )
    .unwrap();
    let output = String::from_utf8(buf).unwrap();

    assert!(
        output.contains("sessions continue"),
        "expected topic summary:\n{output}"
    );
    assert!(output.contains("✎"), "expected fresh note badge:\n{output}");
    assert!(
        output.contains("✎+"),
        "expected stale note badge:\n{output}"
    );
    assert!(output.contains("⌗"), "expected wiki badge:\n{output}");
}

#[test]
fn show_and_resume_actions_match_spec() {
    let tmp = TempHome::new("show_resume");
    let workdir = tmp.root.join("proj");
    let extra_home = tmp.root.join("extra");
    fs::create_dir_all(&workdir).unwrap();
    let _now = seed_all_nine_stores(&tmp.root, &workdir, &extra_home);
    let paths = tmp.paths();

    let codex_main = "019c0000-0000-7000-8000-000000000001".to_string();
    let codex_sub = "019c0000-0000-7000-8000-000000000003".to_string();
    write_list_cache(
        &paths.list_cache_file,
        &[
            ListCacheEntry {
                tool: "claude".into(),
                id: "22222222-2222-4222-8222-222222222222".into(),
                cwd: Some(workdir.to_string_lossy().into_owned()),
                title: Some("SQLite Store Parity".into()),
                when: None,
                extra_home: None,
                topic_members: None,
                machine: None,
                ssh: None,
            },
            ListCacheEntry {
                tool: "codex".into(),
                id: codex_sub,
                cwd: Some(workdir.to_string_lossy().into_owned()),
                title: Some("Subagent".into()),
                when: None,
                extra_home: None,
                topic_members: None,
                machine: None,
                ssh: None,
            },
        ],
    );

    assert_eq!(cmd_show(&paths, &["99".into()]), 1);
    assert_eq!(
        cmd_show(&paths, &["claude".into(), "nonexistent".into()]),
        1
    );
    assert_eq!(cmd_show(&paths, &["1".into()]), 0);
    assert_eq!(
        cmd_show(
            &paths,
            &[
                "codex".into(),
                "019c0000-0000-7000-8000-000000000001".into()
            ]
        ),
        0
    );

    assert_eq!(
        cmd_resume(&paths, &["1".into()]),
        ResumeAction::Exec(vec![
            "claude".into(),
            "--resume".into(),
            "22222222-2222-4222-8222-222222222222".into(),
        ])
    );

    let orig_cwd = std::env::current_dir().unwrap();
    match cmd_resume(&paths, &["1".into(), "codex".into()]) {
        ResumeAction::Exec(cmd) => {
            assert_eq!(cmd.len(), 2);
            assert_eq!(cmd[0], "codex");
            assert!(cmd[1].contains("Continue the work from this claude session"));
            assert!(cmd[1].contains("22222222-2222-4222-8222-222222222222"));
            let export = paths
                .handoff_dir
                .join("claude-22222222-2222-4222-8222-222222222222.md");
            assert!(export.is_file());
            let exported = fs::read_to_string(&export).unwrap();
            assert!(exported.contains("# Crossweave handoff from claude"));
        }
        other => panic!("expected native handoff Exec, got {other:?}"),
    }

    let other_dir = tmp.root.join("other");
    fs::create_dir_all(&other_dir).unwrap();
    match cmd_resume(
        &paths,
        &[
            "1".into(),
            "--cwd".into(),
            other_dir.to_string_lossy().into_owned(),
        ],
    ) {
        ResumeAction::Exec(cmd) => {
            assert_eq!(cmd.len(), 2);
            assert_eq!(cmd[0], "claude");
            assert!(cmd[1].contains("Continue the work from this claude session"));
            assert!(cmd[1].contains("claude-22222222-2222-4222-8222-222222222222.md"));
        }
        other => panic!("expected native --cwd relocation Exec, got {other:?}"),
    }
    let _ = std::env::set_current_dir(&orig_cwd);

    assert_eq!(cmd_resume(&paths, &["2".into()]), ResumeAction::Done(1));

    assert_eq!(
        cmd_resume(&paths, &["codex".into(), codex_main.clone()]),
        ResumeAction::Exec(vec!["codex".into(), "resume".into(), codex_main])
    );

    assert_eq!(
        cmd_resume(&paths, &["codex".into(), "019c0000".into()]),
        ResumeAction::Done(1)
    );

    assert_eq!(
        cmd_resume(&paths, &["kiro".into()]),
        ResumeAction::Exec(vec![
            "kiro-cli".into(),
            "chat".into(),
            "--resume-picker".into()
        ])
    );
    assert_eq!(
        cmd_resume(&paths, &["step".into()]),
        ResumeAction::Exec(vec!["step".into(), "--resume".into()])
    );
}

#[test]
fn light_record_sanity() {
    let r = LightRecord::new("claude", "abc", 100.0);
    assert_eq!(r.tool, "claude");
    assert_eq!(r.id, "abc");
}

#[test]
fn json_listing_emits_cache_shaped_entries() {
    let tmp = TempHome::new("json_listing");
    let workdir = tmp.root.join("proj");
    let extra_home = tmp.root.join("extra");
    fs::create_dir_all(&workdir).unwrap();
    let now = seed_all_nine_stores(&tmp.root, &workdir, &extra_home);

    let mut paths = StorePaths::for_home(&tmp.root);
    paths.extra_homes = vec![extra_home];

    let parsed = parse_list_args(&["--limit".into(), "20".into(), "--json".into()]).unwrap();
    let mut buf = Vec::new();
    run_list(
        &mut buf,
        &paths,
        &parsed,
        ColorConfig {
            enabled: false,
            has_256: false,
        },
        now,
    )
    .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&buf).unwrap();
    let arr = rows.as_array().expect("json listing is an array");
    assert!(!arr.is_empty());
    let claude = arr
        .iter()
        .find(|r| {
            r.get("id").and_then(|v| v.as_str())
                == Some("22222222-2222-4222-8222-222222222222")
        })
        .expect("claude child row in json listing");
    assert_eq!(claude["tool"], "claude");
    assert_eq!(claude["title"], "SQLite Store Parity");
    assert!(claude["cwd"].as_str().is_some());
    assert!(claude["when"].as_str().is_some());
    assert_eq!(claude["topic_members"].as_array().map(Vec::len), Some(2));
    assert!(
        read_list_cache(&paths.list_cache_file).is_empty(),
        "machine-readable listing must not disturb the last_list row cache"
    );
}
