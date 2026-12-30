//! Replays golden outputs recorded on Linux (see tests/fixtures/README.md) and drives
//! POSIX sh fake tools, so it runs on Unix only.
#![cfg(unix)]

use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use serde_json::{json, Value};

mod common;
use common::{iso_utc, Golden};

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}


struct TestEnv {
    root: PathBuf,
    home: PathBuf,
    mock_bin: PathBuf,
    bin_dir: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cw_stage3_{tag}_{nanos}"));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let mock_bin = root.join("mock_bin");
        let bin_dir = root.join("user_bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&mock_bin).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        Self {
            root,
            home,
            mock_bin,
            bin_dir,
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn path_with_mock(mock_bin: &Path) -> String {
    let orig = std::env::var("PATH").unwrap_or_default();
    format!("{}:{orig}", mock_bin.display())
}

fn run_rust(env: &TestEnv, args: &[&str], extra_envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(cw_bin());
    cmd.args(args)
        .env("HOME", &env.home)
        .env("CROSSWEAVE_BIN_DIR", &env.bin_dir)
        .env("PATH", path_with_mock(&env.mock_bin))
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("CW_AUTO", "off")
        .env("CW_CONTEXT", "off")
        .env("TZ", "UTC")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("CROSSWEAVE_EXTRA_HOMES")
        .env_remove("CW_VAULT");
    for &(k, v) in extra_envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

/// The reference output, recorded from the Python implementation before it was removed.
/// `CW_BLESS=1` re-records it from the Rust binary.
fn reference(
    g: &mut Golden,
    env: &TestEnv,
    args: &[&str],
    extra_envs: &[(&str, &str)],
) -> Output {
    g.sub("$ROOT", &env.root);
    g.output(&format!("{args:?} {extra_envs:?}"), || run_reference(env, args, extra_envs))
}

fn run_reference(env: &TestEnv, args: &[&str], extra_envs: &[(&str, &str)]) -> Output {
    run_rust(env, args, extra_envs)
}

fn assert_exact_parity(label: &str, r: &Output, p: &Output) {
    assert_eq!(
        r.status.code(),
        p.status.code(),
        "[{label}] exit code mismatch:\nrust stderr={}\npy stderr={}",
        String::from_utf8_lossy(&r.stderr),
        String::from_utf8_lossy(&p.stderr),
    );
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&p.stdout),
        "[{label}] stdout mismatch"
    );
    assert_eq!(
        String::from_utf8_lossy(&r.stderr),
        String::from_utf8_lossy(&p.stderr),
        "[{label}] stderr mismatch"
    );
}

fn write_lines_at(path: &Path, lines: &[Value], mtime: SystemTime) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let mut body = String::new();
    for l in lines {
        body.push_str(&serde_json::to_string(l).unwrap());
        body.push('\n');
    }
    fs::write(path, body).unwrap();
    let f = OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(mtime).unwrap();
}

fn seed_rich_stores(home: &Path) {
    // Relative to now, so the recorded ages ("3y ago") stay true.
    let old = SystemTime::now() - Duration::from_secs(1130 * 86_400);
    let older = old - Duration::from_secs(1_000_000);
    let old_ms = old.duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
    // The SQL below writes 1700000000000 for "old"; at_old swaps in the real value.
    let at_old = |sql: &str| sql.replace("1700000000000", &old_ms.to_string());

    // 1. claude: 1 file on disk, 2 in history.jsonl, cleanupPeriodDays=30 warning
    let claude_dir = home.join(".claude");
    let claude_proj = claude_dir.join("projects").join("-w");
    write_lines_at(
        &claude_proj.join("cs-1.jsonl"),
        &[
            json!({"type":"user","sessionId":"cs-1","cwd":"/w","message":{"role":"user","content":"Debug SPI driver reset"}}),
            json!({"type":"assistant","sessionId":"cs-1","message":{"role":"assistant","content":[{"type":"text","text":"Checked SPI CS timing."}]}}),
        ],
        old,
    );
    write_lines_at(
        &claude_dir.join("history.jsonl"),
        &[
            json!({"sessionId":"cs-1"}),
            json!({"sessionId":"cs-deleted"}),
        ],
        old,
    );
    fs::write(
        claude_dir.join("settings.json"),
        serde_json::to_string(&json!({"cleanupPeriodDays": 30})).unwrap(),
    )
    .unwrap();

    // 2. codex: 1 rollout + 1 unrecognized file + state_5.sqlite + session_index.jsonl
    let codex_home = home.join(".codex");
    let codex_sess = codex_home
        .join("sessions")
        .join("2026")
        .join("01")
        .join("01");
    let codex_sid = "019c0000-0000-7000-8000-000000000011";
    write_lines_at(
        &codex_sess.join(format!("rollout-2026-01-01T00-00-00-{codex_sid}.jsonl")),
        &[
            json!({"type":"session_meta","payload":{"id":codex_sid,"cwd":"/w"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Discussing firmware calibration tables."}]}}),
        ],
        old,
    );
    fs::write(codex_sess.join("notes.tmp"), "junk\n").unwrap();
    fs::write(
        codex_home.join("session_index.jsonl"),
        format!(
            "{}\n",
            json!({"id": codex_sid, "thread_name": "hi", "updated_at": "2026-01-01T00:00:00Z"})
        ),
    )
    .unwrap();
    let s5 = Connection::open(codex_home.join("state_5.sqlite")).unwrap();
    s5.execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, name TEXT, updated_at INTEGER);
         INSERT INTO threads VALUES ('019c0000-0000-7000-8000-000000000011', 'hi', 100);",
    )
    .unwrap();

    // 3. step & pi
    let step_sid = "01a0e0e1-2965-79d4-aba9-3dd3bfc0f7cd";
    let step_file = home
        .join(".stepcode")
        .join("agent")
        .join("sessions")
        .join("--w--")
        .join(format!("f_{step_sid}.jsonl"));
    write_lines_at(
        &step_file,
        &[
            json!({"type":"session","version":3,"id":step_sid,"timestamp":"2026-01-01T00:00:00.000Z","cwd":"/w"}),
            json!({"type":"message","id":"m1","parentId":null,"timestamp":"2026-01-01T00:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"中文"}]}}),
            json!({"type":"message","id":"m2","parentId":"m1","timestamp":"2026-01-01T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"text","text":"修复 Bluetooth SCO 音频卡顿问题。"}]}}),
        ],
        old,
    );
    let pi_sid = "01a0e0e1-2965-79d4-aba9-3dd3bfc0f7ce";
    let pi_file = home
        .join(".pi")
        .join("agent")
        .join("sessions")
        .join("--w--")
        .join(format!("f_{pi_sid}.jsonl"));
    write_lines_at(
        &pi_file,
        &[
            json!({"type":"session","version":3,"id":pi_sid,"timestamp":"2026-01-01T00:00:00.000Z","cwd":"/w"}),
            json!({"type":"message","id":"p1","parentId":null,"timestamp":"2026-01-01T00:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"Investigate USB enumeration timeout"}]}}),
        ],
        older,
    );

    // 4. kimi
    let kimi_sid = "session_11111111-1111-1111-1111-111111111111";
    let kimi_dir = home.join(".kimi-code").join("wd_w").join(kimi_sid);
    fs::create_dir_all(kimi_dir.join("agents/main")).unwrap();
    fs::write(
        home.join(".kimi-code").join("session_index.jsonl"),
        format!(
            "{}\n",
            json!({"sessionId": kimi_sid, "cwd": "/w", "sessionDir": kimi_dir})
        ),
    )
    .unwrap();
    fs::write(
        kimi_dir.join("agents/main/wire.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"type":"turn.prompt","input":[{"type":"text","text":"中文"}]}),
            json!({"type":"context.append_loop_event","event":{"type":"content.part","part":{"type":"text","text":"检查 kernel lockup 日志。"}}})
        ),
    )
    .unwrap();
    fs::write(
        kimi_dir.join("state.json"),
        serde_json::to_string(&json!({
            "id": kimi_sid,
            "cwd": "/w",
            "title": "中文",
            "titleKind": "replaceable",
            "isCustomTitle": false,
            "createdAt": old_ms,
            "updatedAt": old_ms,
        }))
        .unwrap(),
    )
    .unwrap();

    // 5. kiro
    let kiro_sdir = home
        .join(".kiro")
        .join("sessions")
        .join("ws1")
        .join("sess_k1");
    fs::create_dir_all(&kiro_sdir).unwrap();
    fs::write(
        kiro_sdir.join("session.json"),
        serde_json::to_string(&json!({
            "id": "sess_k1",
            "title": "New session",
            "workspacePaths": ["/w"],
            "createdAt": iso_utc(old),
            "lastModifiedAt": iso_utc(old + Duration::from_secs(60)),
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        kiro_sdir.join("messages.jsonl"),
        format!(
            "{}\n",
            json!({"payload":{"type":"user","content":"Tune KataGo MCTS threads"}})
        ),
    )
    .unwrap();

    // 6. zcode
    let zcode_db = home.join(".zcode").join("cli").join("db").join("db.sqlite");
    fs::create_dir_all(zcode_db.parent().unwrap()).unwrap();
    let zcon = Connection::open(&zcode_db).unwrap();
    zcon.execute_batch(&at_old(
        "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, title_source TEXT, time_title_updated INTEGER, time_created INTEGER, time_updated INTEGER, parent_id TEXT);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, sequence INTEGER, data TEXT);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, sequence INTEGER, data TEXT);
         INSERT INTO session VALUES ('z1', '/w', 'Hello', 'first_input', 1700000000000, 1700000000000, 1700000000000, NULL);
         INSERT INTO message VALUES ('zm1', 'z1', 1, '{\"role\":\"user\"}');
         INSERT INTO part VALUES ('zp1', 'zm1', 'z1', 1, '{\"type\":\"text\",\"text\":\"Crossweave cache design\"}');",
    ))
    .unwrap();

    // 7. opencode v2
    let op_db = home.join(".local/share/opencode/opencode.db");
    fs::create_dir_all(op_db.parent().unwrap()).unwrap();
    let ocon = Connection::open(&op_db).unwrap();
    ocon.execute_batch(&at_old(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, parent_id TEXT, time_archived INTEGER);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, seq INTEGER, type TEXT, data TEXT, time_created INTEGER);
         INSERT INTO session_v2 VALUES ('op1', '/w', 'OpenCode task', 1700000000000, 1700000000000, NULL, NULL);
         INSERT INTO session_message VALUES ('om1', 'op1', 1, 'user', '{\"text\":\"Analyze NVMe latency\"}', 1700000000000);",
    ))
    .unwrap();

    // 8. agy v1 with protobuf raw_summary + annotations/<sid>.pbtxt + brain dir
    let agy_dir = home.join(".gemini/antigravity");
    fs::create_dir_all(agy_dir.join("annotations")).unwrap();
    fs::create_dir_all(agy_dir.join("brain/agy-1")).unwrap();
    fs::write(agy_dir.join("brain/agy-1/note.md"), "context\n").unwrap();
    fs::write(
        agy_dir.join("annotations/agy-1.pbtxt"),
        "title:\"Old Agy\"\n",
    )
    .unwrap();
    let mut raw_pb: Vec<u8> = vec![0x0a, 7];
    raw_pb.extend_from_slice(b"Old Agy");
    raw_pb.extend_from_slice(&[0x10, 42]);
    let acon = Connection::open(agy_dir.join("conversation_summaries.db")).unwrap();
    acon.execute_batch(
        "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT, preview TEXT, last_modified_time INTEGER, workspace_uris TEXT, parent_conversation_id TEXT, nesting_depth INTEGER, step_count INTEGER, raw_summary BLOB);",
    )
    .unwrap();
    acon.execute(
        "INSERT INTO conversation_summaries VALUES ('agy-1', 'Old Agy', 'preview text', ?, 'file:///w', NULL, 0, 2, ?)",
        params![old_ms, raw_pb],
    )
    .unwrap();
}

fn install_mock_judge(dir: &Path, response: &str) {
    // Reads the prompt and prints the canned answer, like a judge CLI would.
    assert!(response.ends_with('\n'));
    let script = format!("#!/bin/sh\ncat >/dev/null\ncat <<'CW_EOF'\n{response}CW_EOF\n");
    let path = dir.join("step");
    fs::write(&path, script).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
}

#[test]
fn parity_help_and_alias_invocation() {
    let mut g = Golden::new("stage3/parity_help_and_alias_invocation");
    let env = TestEnv::new("help");

    let r_help = run_rust(&env, &["--help"], &[]);
    let p_help = reference(&mut g, &env, &["--help"], &[]);
    assert_exact_parity("cw --help", &r_help, &p_help);
    assert!(r_help.status.success());

    // Invoked via alias symlink named `xx`
    let xx = env.bin_dir.join("xx");
    std::os::unix::fs::symlink(cw_bin(), &xx).unwrap();
    let out = Command::new(&xx)
        .arg("--help")
        .env("HOME", &env.home)
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("Usage: xx <"));
    assert!(stdout.contains("`xx`"));
    assert!(stdout.contains("crossweave"));
}

#[test]
fn parity_stats_and_doctor() {
    let mut g = Golden::new("stage3/parity_stats_and_doctor");
    // Empty home
    let r_empty = TestEnv::new("stats_doc_r_empty");
    let p_empty = TestEnv::new("stats_doc_p_empty");
    assert_exact_parity(
        "stats empty",
        &run_rust(&r_empty, &["stats"], &[]),
        &reference(&mut g, &p_empty, &["stats"], &[]),
    );
    assert_exact_parity(
        "doctor empty",
        &run_rust(&r_empty, &["doctor"], &[]),
        &reference(&mut g, &p_empty, &["doctor"], &[]),
    );

    // Rich populated stores
    let r_env = TestEnv::new("stats_doc_r");
    let p_env = TestEnv::new("stats_doc_p");
    seed_rich_stores(&r_env.home);
    seed_rich_stores(&p_env.home);

    for args in [
        &["stats"][..],
        &["stats", "--tool", "claude"][..],
        &["stats", "--tool", "bogus"][..],
        &["stats", "--tool"][..],
        &["stats", "--wat"][..],
        &["doctor"][..],
        &["doctor", "--tool", "zcode"][..],
        &["doctor", "--tool", "opencode"][..],
        &["doctor", "--tool", "kiro"][..],
        &["doctor", "--wat"][..],
    ] {
        assert_exact_parity(
            &format!("args={args:?}"),
            &run_rust(&r_env, args, &[]),
            &reference(&mut g, &p_env, args, &[]),
        );
    }

    // Legacy opencode + broken zcode -> exit 1 + exact diagnostics
    for env in [&r_env, &p_env] {
        let op_db = env.home.join(".local/share/opencode/opencode.db");
        fs::remove_file(&op_db).unwrap();
        let con = Connection::open(&op_db).unwrap();
        con.execute_batch("CREATE TABLE session (id TEXT); CREATE TABLE message (id TEXT);")
            .unwrap();

        let zdb = env.home.join(".zcode/cli/db/db.sqlite");
        fs::remove_file(&zdb).unwrap();
        let zcon = Connection::open(&zdb).unwrap();
        zcon.execute("CREATE TABLE bogus (id TEXT)", []).unwrap();
    }
    assert_exact_parity(
        "doctor legacy+broken",
        &run_rust(&r_env, &["doctor"], &[]),
        &reference(&mut g, &p_env, &["doctor"], &[]),
    );
}

#[test]
fn parity_delete_all_stores_and_errors() {
    let mut g = Golden::new("stage3/parity_delete_all_stores_and_errors");
    let r_env = TestEnv::new("del_r");
    let p_env = TestEnv::new("del_p");
    seed_rich_stores(&r_env.home);
    seed_rich_stores(&p_env.home);

    // Populate list cache via `cw full`
    let r_list = run_rust(&r_env, &["full"], &[]);
    let p_list = reference(&mut g, &p_env, &["full"], &[]);
    assert_exact_parity("full before delete", &r_list, &p_list);

    // Non-TTY without -y refused cleanly (exit 1)
    assert_exact_parity(
        "delete non-tty",
        &run_rust(&r_env, &["delete", "1"], &[]),
        &reference(&mut g, &p_env, &["delete", "1"], &[]),
    );
    // Out of range & usage errors
    for args in [
        &["delete", "99", "-y"][..],
        &["delete", "0", "-y"][..],
        &["delete", "oops"][..],
        &["delete"][..],
    ] {
        assert_exact_parity(
            &format!("delete err {args:?}"),
            &run_rust(&r_env, args, &[]),
            &reference(&mut g, &p_env, args, &[]),
        );
    }

    // Read cache size (all 9 seeded stores) and delete rows 1..=cache.len(),
    // alternating row-first and verb-first.
    let cache_text =
        fs::read_to_string(r_env.home.join(".cache/crossweave/last_list.json")).unwrap();
    let cache: Vec<Value> = serde_json::from_str(&cache_text).unwrap();
    assert_eq!(cache.len(), 9);

    for i in 1..=cache.len() {
        let idx = i.to_string();
        let r_out = if i % 2 == 1 {
            run_rust(&r_env, &[&idx, "delete", "-y"], &[])
        } else {
            run_rust(&r_env, &["delete", &idx, "-y"], &[])
        };
        let p_out = if i % 2 == 1 {
            reference(&mut g, &p_env, &[&idx, "delete", "-y"], &[])
        } else {
            reference(&mut g, &p_env, &["delete", &idx, "-y"], &[])
        };
        assert_eq!(r_out.status.code(), Some(0));
        assert_eq!(p_out.status.code(), Some(0));
        assert!(
            String::from_utf8_lossy(&r_out.stdout).contains("Deleted session files. Backup:")
        );
    }

    // Now both homes should report "No sessions found." on `cw stats`
    assert_exact_parity(
        "stats after deleting all",
        &run_rust(&r_env, &["stats"], &[]),
        &reference(&mut g, &p_env, &["stats"], &[]),
    );

    // Verify zcode and agy backup manifests on Rust side
    let del_dir = r_env.home.join(".cache/crossweave/deleted");
    let mut found_zcode = false;
    let mut found_agy = false;
    for entry in fs::read_dir(&del_dir).unwrap().flatten() {
        let mpath = entry.path().join("manifest.json");
        let val: Value = serde_json::from_str(&fs::read_to_string(mpath).unwrap()).unwrap();
        if val["tool"] == "zcode" {
            found_zcode = true;
            assert_eq!(val["db_rows"]["session"]["id"], "z1");
            assert_eq!(val["db_rows"]["messages"].as_array().unwrap().len(), 1);
            assert_eq!(val["db_rows"]["parts"].as_array().unwrap().len(), 1);
        }
        if val["tool"] == "agy" {
            found_agy = true;
            assert_eq!(val["db_row"]["conversation_id"], "agy-1");
            assert!(val["db_row"]["raw_summary"].is_string());
        }
    }
    assert!(found_zcode);
    assert!(found_agy);
}

#[test]
fn parity_rename_manual_suggested_and_auto() {
    let mut g = Golden::new("stage3/parity_rename_manual_suggested_and_auto");
    let r_env = TestEnv::new("ren_r");
    let p_env = TestEnv::new("ren_p");
    seed_rich_stores(&r_env.home);
    seed_rich_stores(&p_env.home);

    // Populate list cache via `cw full`
    assert_exact_parity(
        "full before rename",
        &run_rust(&r_env, &["full"], &[]),
        &reference(&mut g, &p_env, &["full"], &[]),
    );

    // Usage / validation error parity
    for args in [
        &["rename"][..],
        &["rename", "99", "Nope"][..],
        &["rename", "--wat"][..],
    ] {
        assert_exact_parity(
            &format!("rename err {args:?}"),
            &run_rust(&r_env, args, &[]),
            &reference(&mut g, &p_env, args, &[]),
        );
    }

    let cache: Vec<Value> = serde_json::from_str(
        &fs::read_to_string(r_env.home.join(".cache/crossweave/last_list.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(cache.len(), 9);

    // Find row indices per tool
    let row_of = |tool: &str| -> String {
        cache
            .iter()
            .position(|e| e["tool"] == tool)
            .map(|i| (i + 1).to_string())
            .unwrap()
    };

    // Capture mtimes before manual rename for claude, step, pi
    let claude_file_r = r_env.home.join(".claude/projects/-w/cs-1.jsonl");
    let step_file_r = r_env
        .home
        .join(".stepcode/agent/sessions/--w--/f_01a0e0e1-2965-79d4-aba9-3dd3bfc0f7cd.jsonl");
    let pi_file_r = r_env
        .home
        .join(".pi/agent/sessions/--w--/f_01a0e0e1-2965-79d4-aba9-3dd3bfc0f7ce.jsonl");
    let mtime_claude_before = fs::metadata(&claude_file_r).unwrap().modified().unwrap();
    let mtime_step_before = fs::metadata(&step_file_r).unwrap().modified().unwrap();
    let mtime_pi_before = fs::metadata(&pi_file_r).unwrap().modified().unwrap();

    // Test manual rename across kiro, claude, pi, agy + opencode refusal
    let kiro_row = row_of("kiro");
    assert_exact_parity(
        "manual kiro",
        &run_rust(&r_env, &[&kiro_row, "rename", "Kiro KataGo tuning"], &[]),
        &reference(&mut g, &p_env, &[&kiro_row, "rename", "Kiro KataGo tuning"], &[]),
    );

    let claude_row = row_of("claude");
    assert_exact_parity(
        "manual claude",
        &run_rust(&r_env, &["rename", &claude_row, "SPI driver fix"], &[]),
        &reference(&mut g, &p_env, &["rename", &claude_row, "SPI driver fix"], &[]),
    );
    assert_eq!(
        fs::metadata(&claude_file_r).unwrap().modified().unwrap(),
        mtime_claude_before
    );

    let pi_row = row_of("pi");
    assert_exact_parity(
        "manual pi",
        &run_rust(&r_env, &["rename", &pi_row, "USB enum timeout debug"], &[]),
        &reference(&mut g, &p_env, &["rename", &pi_row, "USB enum timeout debug"], &[]),
    );
    assert_eq!(
        fs::metadata(&pi_file_r).unwrap().modified().unwrap(),
        mtime_pi_before
    );

    let agy_row = row_of("agy");
    assert_exact_parity(
        "manual agy",
        &run_rust(&r_env, &[&agy_row, "rename", "Agy 重命名测试"], &[]),
        &reference(&mut g, &p_env, &[&agy_row, "rename", "Agy 重命名测试"], &[]),
    );

    let op_row = row_of("opencode");
    assert_exact_parity(
        "opencode refused",
        &run_rust(&r_env, &[&op_row, "rename", "Nope"], &[]),
        &reference(&mut g, &p_env, &[&op_row, "rename", "Nope"], &[]),
    );

    // Single-row judge suggestion: `cw <N> rename` for step
    install_mock_judge(&r_env.mock_bin, "1. 蓝牙音频卡顿修复\n");
    install_mock_judge(&p_env.mock_bin, "1. 蓝牙音频卡顿修复\n");
    let step_row = row_of("step");
    assert_exact_parity(
        "suggested step",
        &run_rust(&r_env, &[&step_row, "rename"], &[]),
        &reference(&mut g, &p_env, &[&step_row, "rename"], &[]),
    );
    assert_eq!(
        fs::metadata(&step_file_r).unwrap().modified().unwrap(),
        mtime_step_before
    );

    // --auto --trivial: first verify non-TTY refusal without -y, then apply with -y
    // Notice codex ("hi"), kimi ("中文"), zcode ("Hello") are trivial and >5m old!
    install_mock_judge(
        &r_env.mock_bin,
        "1. Fixed title A\n2. 标题 B\n3. Fixed title C\n",
    );
    install_mock_judge(
        &p_env.mock_bin,
        "1. Fixed title A\n2. 标题 B\n3. Fixed title C\n",
    );

    assert_exact_parity(
        "rename --trivial non-tty",
        &run_rust(&r_env, &["rename", "--trivial"], &[]),
        &reference(&mut g, &p_env, &["rename", "--trivial"], &[]),
    );
    assert_exact_parity(
        "rename --trivial -y",
        &run_rust(&r_env, &["rename", "--trivial", "-y"], &[]),
        &reference(&mut g, &p_env, &["rename", "--trivial", "-y"], &[]),
    );

    // Verify `cw full` output parity after all renames!
    assert_exact_parity(
        "full after renames",
        &run_rust(&r_env, &["full"], &[]),
        &reference(&mut g, &p_env, &["full"], &[]),
    );

    // Re-running `--trivial -y` should now find nothing trivial to propose
    assert_exact_parity(
        "rename --trivial idempotent",
        &run_rust(&r_env, &["rename", "--trivial", "-y"], &[]),
        &reference(&mut g, &p_env, &["rename", "--trivial", "-y"], &[]),
    );
}

#[test]
fn parity_alias_lifecycle_and_validation() {
    let mut g = Golden::new("stage3/parity_alias_lifecycle_and_validation");
    let r_env = TestEnv::new("alias_r");
    let p_env = TestEnv::new("alias_p");

    // Usage & empty list & validation errors match byte-for-byte
    for args in [
        &["alias"][..],
        &["alias", "bogus"][..],
        &["alias", "list"][..],
        &["alias", "add", "cw"][..],
        &["alias", "add", "CON"][..],
        &["alias", "add", "x#"][..],
        &["alias", "add", "xx", "x#"][..],
        &["alias", "remove"][..],
    ] {
        assert_exact_parity(
            &format!("alias {args:?}"),
            &run_rust(&r_env, args, &[]),
            &reference(&mut g, &p_env, args, &[]),
        );
    }

    // Add aliases in Rust, invoke launcher, list, restore with retired `cx`, remove
    let add_out = run_rust(&r_env, &["alias", "add", "xx", "zz"], &[]);
    assert_eq!(add_out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&add_out.stdout).contains("linked "));

    let list_out = run_rust(&r_env, &["alias", "list"], &[]);
    let list_str = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_str.contains("xx  ok  "));
    assert!(list_str.contains("zz  ok  "));

    let xx_ver = Command::new(r_env.bin_dir.join("xx"))
        .arg("--version")
        .env("HOME", &r_env.home)
        .output()
        .unwrap();
    assert!(xx_ver.status.success());
    assert_eq!(
        String::from_utf8_lossy(&xx_ver.stdout).trim(),
        format!("crossweave {}", env!("CARGO_PKG_VERSION"))
    );

    // Put retired `cx` in manifest and run restore (`cw alias add` with no args)
    let manifest_path = r_env.home.join(".config/crossweave/aliases.json");
    fs::write(
        &manifest_path,
        serde_json::to_string(&json!({"names": ["cx", "xx", "zz"]})).unwrap(),
    )
    .unwrap();
    let restore_out = run_rust(&r_env, &["alias", "add"], &[]);
    assert_eq!(restore_out.status.code(), Some(0));
    let restore_err = String::from_utf8_lossy(&restore_out.stderr);
    assert!(restore_err.contains("skipping cx: now crossweave's own command"));
    assert!(restore_err.contains("restoring: xx, zz"));

    let rm_out = run_rust(&r_env, &["alias", "remove", "xx", "zz"], &[]);
    assert_eq!(rm_out.status.code(), Some(0));
    assert!(!r_env.bin_dir.join("xx").exists());
    assert!(!r_env.bin_dir.join("zz").exists());
}
