//! Replays golden outputs recorded on Linux (see tests/fixtures/README.md) and drives
//! POSIX sh fake tools, so it runs on Unix only.
#![cfg(unix)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{json, Value};

mod common;
use common::{iso_utc, remove_stable_root, stable_root, Golden};

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}


struct TestEnv {
    root: PathBuf,
    home: PathBuf,
    workdir: PathBuf,
    extra_home: PathBuf,
    vault: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let root = stable_root(&format!("cw_parity_{tag}"));
        let home = root.join("home");
        let workdir = root.join("workdir");
        let extra_home = root.join("extra_home");
        let vault = root.join("vault");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(&extra_home).unwrap();
        fs::create_dir_all(&vault).unwrap();
        seed_home(&home, &workdir, &extra_home, &vault);
        Self {
            root,
            home,
            workdir,
            extra_home,
            vault,
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        remove_stable_root(&self.root);
    }
}

fn write_lines_at(path: &Path, lines: &[Value], mtime: SystemTime) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let mut body = String::new();
    for line in lines {
        body.push_str(&serde_json::to_string(line).unwrap());
        body.push('\n');
    }
    fs::write(path, body).unwrap();
    let f = File::options().write(true).open(path).unwrap();
    f.set_modified(mtime).unwrap();
}

fn seed_home(home: &Path, workdir: &Path, extra_home: &Path, vault: &Path) {
    // Fixed timestamps far from relative_time bucket boundaries so Python and Rust agree identically.
    let now = SystemTime::now();
    let t_hours_ago = |h: u64| now - Duration::from_secs(h * 3600 + 1800);
    // An old date, relative to now so the recorded "10mo ago" stays true.
    let old = |minutes: u64| iso_utc(now - Duration::from_secs(315 * 86_400 - minutes * 60));
    let wd = workdir.to_string_lossy().into_owned();
    let wd_slug = wd.replace('/', "-");

    // 1. claude: parent (4h ago) + /clear handoff child (1h ago)
    let claude_proj = home.join(".claude").join("projects").join(&wd_slug);
    let claude_parent = "11111111-1111-4111-8111-111111111111";
    let claude_child = "22222222-2222-4222-8222-222222222222";
    write_lines_at(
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
        t_hours_ago(4),
    );
    write_lines_at(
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
        t_hours_ago(1),
    );

    // 2. codex: main .jsonl (2h ago) + fork (3h ago) + subagent (5h ago)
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

    write_lines_at(
        &codex_dir.join(format!("rollout-2026-02-01T09-00-00-{codex_main}.jsonl")),
        &[
            json!({"type": "session_meta", "timestamp": "2026-02-01T09:00:00Z", "payload": {"id": codex_main, "cwd": wd}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Build codex rollout reader"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Added codex decoder."}]}}),
        ],
        t_hours_ago(2),
    );
    write_lines_at(
        &codex_dir.join(format!("rollout-2026-02-01T09-10-00-{codex_fork}.jsonl")),
        &[
            json!({"type": "session_meta", "timestamp": "2026-02-01T09:10:00Z", "payload": {"id": codex_fork, "cwd": wd, "forked_from_id": codex_main}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Fork branch experiment"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Tested fork branch."}]}}),
        ],
        t_hours_ago(3),
    );
    write_lines_at(
        &codex_dir.join(format!("rollout-2026-02-01T09-15-00-{codex_sub}.jsonl")),
        &[
            json!({"type": "session_meta", "timestamp": "2026-02-01T09:15:00Z", "payload": {"id": codex_sub, "cwd": wd, "source": {"subagent": {"thread_spawn": {"parent_thread_id": codex_main}}}}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Subagent worker"}]}}),
        ],
        t_hours_ago(5),
    );

    // 3. kimi (6h ago)
    let now_ms = now.duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
    let ms_hours_ago = |h: i64| now_ms - (h * 3600 + 1800) * 1000;
    let kimi_home = home.join(".kimi-code");
    let kimi_id = "kimi-active-0001";
    let kimi_sdir = kimi_home.join("sessions").join("ws").join(kimi_id);
    fs::create_dir_all(&kimi_sdir).unwrap();
    write_lines_at(
        &kimi_home.join("session_index.jsonl"),
        &[json!({"sessionId": kimi_id, "sessionDir": kimi_sdir, "workDir": wd})],
        t_hours_ago(6),
    );
    fs::write(
        kimi_sdir.join("state.json"),
        json!({"cwd": wd, "updatedAt": ms_hours_ago(6), "createdAt": ms_hours_ago(7), "title": "Kimi Cache Rewrite", "titleKind": "generated"}).to_string(),
    )
    .unwrap();
    write_lines_at(
        &kimi_sdir.join("wire.jsonl"),
        &[
            json!({"type": "turn.prompt", "input": [{"type": "text", "text": "Implement kimi reader"}]}),
            json!({"type": "context.append_loop_event", "event": {"type": "content.part", "part": {"type": "text", "text": "Done kimi reader."}}}),
        ],
        t_hours_ago(6),
    );

    // 4. kiro (old date, 315 days ago)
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
            "createdAt": old(180),
            "lastModifiedAt": old(210)
        })
        .to_string(),
    )
    .unwrap();
    write_lines_at(
        &kiro_sdir.join("messages.jsonl"),
        &[
            json!({"payload": {"type": "user", "content": "Check kiro store parity"}}),
            json!({"payload": {"type": "assistant", "content": "Kiro turns parsed."}}),
        ],
        t_hours_ago(8),
    );

    // 5. step (7h ago) & 6. pi (8h ago)
    let step_dir = home
        .join(".stepcode")
        .join("agent")
        .join("sessions")
        .join(&wd_slug);
    write_lines_at(
        &step_dir.join("2026-02-01T07-00-00_step-sess-0001.jsonl"),
        &[
            json!({"type": "session", "id": "step-sess-0001", "cwd": wd, "timestamp": "2026-02-01T07:00:00Z"}),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "Optimize step prompt scanner"}]}}),
            json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "text", "text": "Optimized."}]}}),
        ],
        t_hours_ago(7),
    );
    let pi_dir = home
        .join(".pi")
        .join("agent")
        .join("sessions")
        .join(&wd_slug);
    write_lines_at(
        &pi_dir.join("2026-02-01T06-00-00_pi-sess-0001.jsonl"),
        &[
            json!({"type": "session", "id": "pi-sess-0001", "cwd": wd, "timestamp": "2026-02-01T06:00:00Z", "name": "Pi Named Session"}),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "Hello pi"}]}}),
        ],
        t_hours_ago(8),
    );

    // 7. opencode SQLite (9h ago)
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
        "INSERT INTO session_v2 VALUES (?1, 'p1', NULL, ?2, 'Opencode Session Title', ?3, ?4, NULL)",
        rusqlite::params!["ses_oc0001", wd, ms_hours_ago(10), ms_hours_ago(9)],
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

    // 8. zcode SQLite (10h ago)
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
        "INSERT INTO session VALUES ('zc-sess-0001', ?1, 'Zcode Custom Title', ?2, ?3, NULL)",
        rusqlite::params![wd, ms_hours_ago(11), ms_hours_ago(10)],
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

    // 9. agy (old date + deleted manifest)
    let agy_dir = home.join(".gemini").join("antigravity");
    fs::create_dir_all(&agy_dir).unwrap();
    let con = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
    con.execute_batch(
        "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT, preview TEXT, last_modified_time TEXT, workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER);",
    )
    .unwrap();
    con.execute(
        "INSERT INTO conversation_summaries VALUES ('agy-live-0001', 'Agy Stored Title', 'Preview', ?2, ?1, NULL, 0)",
        rusqlite::params![format!("file://{wd}"), old(0)],
    )
    .unwrap();
    con.execute(
        "INSERT INTO conversation_summaries VALUES ('agy-deleted-0002', 'Deleted Agy', 'Preview', ?2, ?1, NULL, 0)",
        rusqlite::params![format!("file://{wd}"), old(10)],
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

    // Extra home step session
    let extra_step = extra_home
        .join(".stepcode")
        .join("agent")
        .join("sessions")
        .join(&wd_slug);
    write_lines_at(
        &extra_step.join("2026-02-01T04-00-00_extra-step-0001.jsonl"),
        &[
            json!({"type": "session", "id": "extra-step-0001", "cwd": wd, "timestamp": "2026-02-01T04:00:00Z"}),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "Remote workspace step task"}]}}),
        ],
        t_hours_ago(12),
    );
    let homes_cfg = home.join(".config").join("crossweave").join("homes");
    fs::create_dir_all(homes_cfg.parent().unwrap()).unwrap();
    fs::write(&homes_cfg, format!("{}\n", extra_home.display())).unwrap();

    // Vault notes + wiki
    let proj_notes = vault.join("workdir");
    fs::create_dir_all(&proj_notes).unwrap();
    fs::write(
        proj_notes.join("2026-02-01-claude.md"),
        "---\nsession: \"22222222-2222-4222-8222-222222222222\"\nnoted: 2030-01-01T00:00\n---\n\nNote\n",
    )
    .unwrap();
    let wiki_dir = vault.join("_wiki");
    fs::create_dir_all(&wiki_dir).unwrap();
    fs::write(
        wiki_dir.join("Parity.md"),
        "---\nkind: cw-wiki\nsources: [\"agy agy-live-0001\"]\n---\n\nWiki\n",
    )
    .unwrap();
}

fn run_bin(
    env: &TestEnv,
    args: &[&str],
    cwd: &Path,
    extra_env: &[(&str, &str)],
) -> Output {
    let mut cmd = Command::new(cw_bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("HOME", &env.home)
        .env("NO_COLOR", "1")
        .env("COLUMNS", "120")
        .env("CW_AUTO", "off")
        .env("TZ", "UTC")
        .env("CW_VAULT", &env.vault)
        .env_remove("CW_LIMIT")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("CROSSWEAVE_EXTRA_HOMES")
        .env_remove("OBSIDIAN_VAULT");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn golden(name: &str, env: &TestEnv) -> Golden {
    let mut g = Golden::new(&format!("stage1/{name}"));
    g.sub("$ROOT", &env.root);
    g
}

/// The reference output, recorded from the Python implementation before it was removed.
/// `CW_BLESS=1` re-records it from the Rust binary.
fn reference(
    g: &mut Golden,
    env: &TestEnv,
    args: &[&str],
    cwd: &Path,
    extra_env: &[(&str, &str)],
) -> Output {
    let label = format!("{args:?} cwd={} env={extra_env:?}", cwd.display());
    g.output(&label, || run_bin(env, args, cwd, extra_env))
}

fn assert_parity(
    g: &mut Golden,
    env: &TestEnv,
    args: &[&str],
    cwd: &Path,
    extra_env: &[(&str, &str)],
) {
    let py = reference(g, env, args, cwd, extra_env);
    let rs = run_bin(env, args, cwd, extra_env);
    let py_out = String::from_utf8_lossy(&py.stdout);
    let rs_out = String::from_utf8_lossy(&rs.stdout);
    let py_err = String::from_utf8_lossy(&py.stderr);
    let rs_err = String::from_utf8_lossy(&rs.stderr);
    assert_eq!(
        rs.status.code(),
        py.status.code(),
        "exit code mismatch for args {:?}\nPY stderr: {py_err}\nRS stderr: {rs_err}",
        args
    );
    assert_eq!(
        rs_out, py_out,
        "stdout mismatch for args {:?}\n--- PY ---\n{py_out}\n--- RS ---\n{rs_out}",
        args
    );
    assert_eq!(
        rs_err, py_err,
        "stderr mismatch for args {:?}\n--- PY ---\n{py_err}\n--- RS ---\n{rs_err}",
        args
    );
}

#[test]
fn differential_parity_listing_show_and_errors() {
    let env = TestEnv::new("diff_all");
    let mut g = golden("differential_parity_listing_show_and_errors", &env);

    // 1. Bare `cw` + `last_list.json` compatibility
    let py = reference(&mut g, &env, &[], &env.workdir, &[]);
    let py_cache: Value = g.value("last_list.json", || {
        let cache = fs::read(env.home.join(".cache/crossweave/last_list.json")).unwrap();
        serde_json::from_slice(&cache).unwrap()
    });
    let rs = run_bin(&env, &[], &env.workdir, &[]);
    let rs_cache: Value = serde_json::from_slice(
        &fs::read(env.home.join(".cache/crossweave/last_list.json")).unwrap(),
    )
    .unwrap();

    assert_eq!(rs.status.code(), py.status.code());
    assert_eq!(
        String::from_utf8_lossy(&rs.stdout),
        String::from_utf8_lossy(&py.stdout),
        "bare `cw` stdout mismatch"
    );
    assert_eq!(
        String::from_utf8_lossy(&rs.stderr),
        String::from_utf8_lossy(&py.stderr)
    );
    assert_eq!(rs_cache, py_cache, "last_list.json schema/content mismatch");

    // 2. Listing subcommands & flags
    assert_parity(&mut g, &env, &["sessions"], &env.workdir, &[]);
    assert_parity(&mut g, &env, &["full"], &env.workdir, &[]);
    assert_parity(&mut g, &env, &["sessions", "--cwd"], &env.workdir, &[]);
    assert_parity(&mut g, &env, &["sessions", "--cwd"], &env.root, &[]);
    assert_parity(
        &mut g, &env,
        &["--home", &env.extra_home.to_string_lossy()],
        &env.workdir,
        &[],
    );
    for tool in [
        "claude", "codex", "kimi", "step", "pi", "opencode", "zcode", "agy", "kiro",
    ] {
        assert_parity(&mut g, &env, &["sessions", "--tool", tool], &env.workdir, &[]);
    }

    // 3. CW_LIMIT handling (valid + invalid warning)
    assert_parity(&mut g, &env, &[], &env.workdir, &[("CW_LIMIT", "2")]);
    assert_parity(&mut g, &env, &[], &env.workdir, &[("CW_LIMIT", "0")]);

    // 4. `cw show` (requires fresh cache from bare `cw`)
    assert_parity(&mut g, &env, &[], &env.workdir, &[]);
    assert_parity(&mut g, &env, &["show", "1"], &env.workdir, &[]);
    assert_parity(
        &mut g, &env,
        &["show", "codex", "019c0000-0000-7000-8000-000000000001"],
        &env.workdir,
        &[],
    );
    assert_parity(&mut g, &env, &["show", "999"], &env.workdir, &[]);
    assert_parity(&mut g, &env, &["show", "codex", "019c0000"], &env.workdir, &[]);

    // 5. Ambiguous bare id-prefix & forwarding `cw 1 delete --help`
    assert_parity(&mut g, &env, &["019c0000"], &env.workdir, &[]);
    assert_parity(&mut g, &env, &["1", "delete", "--help"], &env.workdir, &[]);
}

#[test]
fn differential_parity_codex_zst_show() {
    let env = TestEnv::new("diff_zst");
    let mut g = golden("differential_parity_codex_zst_show", &env);
    let codex_dir = env.home.join(".codex/sessions/2026/02/02");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_zst_id = "019c0000-0000-7000-8000-000000000099";
    let wd = env.workdir.to_string_lossy().into_owned();
    let zst_lines = format!(
        "{}\n{}\n{}\n",
        json!({"type": "session_meta", "timestamp": "2026-02-02T09:00:00Z", "payload": {"id": codex_zst_id, "cwd": wd}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Zst transcript test"}]}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Zst response ok."}]}}),
    );
    let compressed = zstd::encode_all(zst_lines.as_bytes(), 3).unwrap();
    fs::write(
        codex_dir.join(format!(
            "rollout-2026-02-02T09-00-00-{codex_zst_id}.jsonl.zst"
        )),
        compressed,
    )
    .unwrap();
    assert_parity(&mut g, &env, &["show", "codex", codex_zst_id], &env.workdir, &[]);
}
