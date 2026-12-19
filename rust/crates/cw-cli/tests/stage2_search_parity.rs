//! Replays golden outputs recorded on Linux (see tests/fixtures/README.md) and drives
//! POSIX sh fake tools, so it runs on Unix only.
#![cfg(unix)]

use std::collections::HashSet;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{json, Value};

mod common;
use common::{remove_stable_root, stable_root, Golden};

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}


struct SearchEnv {
    root: PathBuf,
    home: PathBuf,
    workdir: PathBuf,
    vault: PathBuf,
    mock_bin: PathBuf,
    prompt_log: PathBuf,
}

impl SearchEnv {
    fn new(tag: &str) -> Self {
        let root = stable_root(&format!("cw_search_parity_{tag}"));
        let home = root.join("home");
        let workdir = root.join("workdir");
        let vault = root.join("vault");
        let mock_bin = root.join("mock_bin");
        let prompt_log = root.join("prompts.log");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(&vault).unwrap();
        fs::create_dir_all(&mock_bin).unwrap();
        Self {
            root,
            home,
            workdir,
            vault,
            mock_bin,
            prompt_log,
        }
    }
}

impl Drop for SearchEnv {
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

fn install_mock_judge(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    let script = format!("#!/bin/sh\n{body}");
    fs::write(&path, script).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
}

/// POSIX sh judge used for every judge name. See the comments in the script.
const MOCK_JUDGE: &str = r#"# Stand-in for the judge CLIs (step, claude, pi, agy) that `cw search` asks
# to rank candidates.
judge_name=$(basename "$0")
if [ "$judge_name" = agy ]; then
    prompt=
    for arg in "$@"; do
        case $arg in --print=*) prompt=${arg#--print=}; break ;; esac
    done
else
    prompt=$(cat; printf x)
    prompt=${prompt%x}
fi

if [ -n "$CW_MOCK_LOG" ]; then
    printf '=== JUDGE=%s ===\n%s\n=== END ===\n' "$judge_name" "$prompt" >>"$CW_MOCK_LOG"
fi

if [ "$CW_MOCK_FAIL_JUDGE" = "$judge_name" ]; then
    case $prompt in
        *"$CW_MOCK_FAIL_SUBSTR"*)
            printf '%s\n' "${CW_MOCK_FAIL_MSG:-Failed to authenticate: token expired}" >&2
            exit "${CW_MOCK_FAIL_CODE:-1}"
            ;;
    esac
fi

mode=${CW_MOCK_MODE:-none}
if [ "$mode" = none ]; then
    echo none
    exit 0
fi

prev=0
if [ "$mode" = all_once ]; then
    if [ -f "$CW_MOCK_COUNT_FILE" ]; then
        prev=$(cat "$CW_MOCK_COUNT_FILE")
    fi
    prev=${prev:-0}
    printf '%s' "$((prev + 1))" >"$CW_MOCK_COUNT_FILE"
fi

# Candidate lines look like "12. [tool] ...". "bare" lists the sem_hit numbers, "all_once" picks
# everything on even calls and only the last candidate on odd ones, and the default "smart" mode
# ranks the lines containing CW_MOCK_MARKER in reverse order (proving the judge rank is kept).
want=sem_hit
if [ "$mode" != bare ]; then
    want=${CW_MOCK_MARKER:-sem_hit}
fi
printf '%s\n' "$prompt" | awk -v mode="$mode" -v want="$want" -v prev="$prev" '
match($0, /^[0-9]+\.[[:space:]]+\[/) {
    n = substr($0, 1, index($0, ".") - 1)
    idx[++count] = n
    if (index($0, want)) hit[++hits] = n
}
END {
    if (mode == "bare") {
        if (!hits) { print "none"; exit }
        s = hit[1]
        for (i = 2; i <= hits; i++) s = s ", " hit[i]
        print s
    } else if (mode == "all_once") {
        if (prev % 2 == 0) {
            for (i = 1; i <= count; i++) print idx[i] ": picked everything"
        } else {
            print idx[count] ": focused hit"
        }
    } else {
        if (!hits) { print "none"; exit }
        for (i = hits; i >= 1; i--) print (hit[i] + 0) ": reason for hit rank " (hits - i + 1)
    }
}'
"#;

fn install_standard_mocks(env: &SearchEnv) {
    for name in ["step", "claude", "pi", "agy"] {
        install_mock_judge(&env.mock_bin, name, MOCK_JUDGE);
    }
}

fn system_path() -> String {
    // Isolate PATH to mock_bin + system dirs so real `step`/`claude`/`pi`/`agy` binaries never leak in.
    "/usr/bin:/bin".to_string()
}

fn run_bin(
    env: &SearchEnv,
    args: &[&str],
    extra_env: &[(&str, &str)],
    include_step: bool,
) -> Output {
    let bin_dir = if include_step {
        env.mock_bin.clone()
    } else {
        let alt = env.root.join("mock_bin_no_step");
        if !alt.exists() {
            fs::create_dir_all(&alt).unwrap();
            for name in ["claude", "pi", "agy"] {
                let src = env.mock_bin.join(name);
                if src.exists() {
                    fs::copy(&src, alt.join(name)).unwrap();
                }
            }
        }
        alt
    };
    let path_env = format!("{}:{}", bin_dir.display(), system_path());

    let mut cmd = Command::new(cw_bin());
    cmd.args(args)
        .current_dir(&env.workdir)
        .env("HOME", &env.home)
        .env("PATH", path_env)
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

fn read_cache(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    Some(serde_json::from_slice(&bytes).expect("last_list.json should be valid JSON"))
}

fn golden(name: &str, env: &SearchEnv) -> Golden {
    let mut g = Golden::new(&format!("stage2/{name}"));
    g.sub("$ROOT", &env.root);
    g
}

/// The reference output, recorded from the Python implementation before it was removed.
/// `CW_BLESS=1` re-records it from the Rust binary.
fn reference(
    g: &mut Golden,
    env: &SearchEnv,
    args: &[&str],
    extra_env: &[(&str, &str)],
    include_step: bool,
) -> Output {
    let label = format!("{args:?} {extra_env:?} step={include_step}");
    g.output(&label, || run_bin(env, args, extra_env, include_step))
}

fn assert_search_parity(
    g: &mut Golden,
    env: &SearchEnv,
    args: &[&str],
    extra_env: &[(&str, &str)],
    include_step: bool,
) -> (Output, Output) {
    let cache_path = env.home.join(".cache/crossweave/last_list.json");
    let _ = fs::remove_file(&cache_path);
    let py = reference(g, env, args, extra_env, include_step);
    let py_cache = g.value("last_list.json", || {
        serde_json::to_value(read_cache(&cache_path)).unwrap()
    });
    let py_cache = Some(py_cache).filter(|v| !v.is_null());

    let _ = fs::remove_file(&cache_path);
    let rs = run_bin(env, args, extra_env, include_step);
    let rs_cache = read_cache(&cache_path);

    let py_out = String::from_utf8_lossy(&py.stdout);
    let rs_out = String::from_utf8_lossy(&rs.stdout);
    let py_err = String::from_utf8_lossy(&py.stderr);
    let rs_err = String::from_utf8_lossy(&rs.stderr);

    assert_eq!(
        rs.status.code(),
        py.status.code(),
        "exit code mismatch for args {:?}\nPY stderr:\n{py_err}\nRS stderr:\n{rs_err}",
        args
    );
    assert_eq!(
        rs_out, py_out,
        "stdout mismatch for args {:?}\n--- PY ---\n{py_out}\n--- RS ---\n{rs_out}",
        args
    );
    // Single-chunk stderr ordering is identical line-for-line; multi-chunk stderr completes in parallel so compare sets when parallel.
    let py_err_lines: Vec<&str> = py_err.lines().collect();
    let rs_err_lines: Vec<&str> = rs_err.lines().collect();
    if py_err_lines.iter().any(|l| l.starts_with("Finished batch")) {
        let py_set: HashSet<&str> = py_err_lines.into_iter().collect();
        let rs_set: HashSet<&str> = rs_err_lines.into_iter().collect();
        assert_eq!(
            rs_set, py_set,
            "stderr set mismatch for args {:?}\n--- PY ---\n{py_err}\n--- RS ---\n{rs_err}",
            args
        );
    } else {
        assert_eq!(
            rs_err, py_err,
            "stderr mismatch for args {:?}\n--- PY ---\n{py_err}\n--- RS ---\n{rs_err}",
            args
        );
    }
    assert_eq!(rs_cache, py_cache, "last_list.json mismatch for {:?}", args);
    (py, rs)
}

#[test]
fn parity_search_cli_errors_and_empty_store() {
    let env = SearchEnv::new("cli_errors");
    let mut g = golden("parity_search_cli_errors_and_empty_store", &env);
    install_standard_mocks(&env);

    assert_search_parity(&mut g, &env, &["search"], &[], true);
    assert_search_parity(&mut g, &env, &["search", "--tool"], &[], true);
    assert_search_parity(&mut g, &env, &["search", "--tool", "bogus", "foo"], &[], true);
    assert_search_parity(&mut g, &env, &["search", "--judge"], &[], true);
    assert_search_parity(&mut g, &env, &["search", "--judge", "codex", "foo"], &[], true);
    assert_search_parity(&mut g, &env, &["search", "foo"], &[], true);
}

fn seed_all_store_literal_fixtures(env: &SearchEnv) {
    let now = SystemTime::now();
    let t = |h: u64| now - Duration::from_secs(h * 3600 + 1800);
    let now_ms = now.duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
    let ms = |h: i64| now_ms - (h * 3600 + 1800) * 1000;
    let wd = env.workdir.to_string_lossy().into_owned();
    let wd_slug = wd.replace('/', "-");

    // 1. claude: literal in tool_use & tool_result
    let claude_dir = env.home.join(".claude/projects").join(&wd_slug);
    write_lines_at(
        &claude_dir.join("11111111-1111-4111-8111-111111111111.jsonl"),
        &[
            json!({"type": "user", "message": {"role": "user", "content": "Download image"}}),
            json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "name": "Bash", "input": {"command": "aria2c -x 4 https://example.com"}},
                {"type": "tool_result", "content": [{"type": "text", "text": "cra token only"}]}
            ]}}),
        ],
        t(1),
    );
    // Another claude with "craftsmanship" (must NOT match short whole-word "cra")
    write_lines_at(
        &claude_dir.join("11111111-1111-4111-8111-222222222222.jsonl"),
        &[
            json!({"type": "user", "message": {"role": "user", "content": "Software craftsmanship only"}}),
        ],
        t(2),
    );

    // 2. codex: literal in function_call_output + kelvin case folding
    let codex_dir = env.home.join(".codex/sessions/2026/02/01");
    let cid = "019c0000-0000-7000-8000-000000000001";
    write_lines_at(
        &codex_dir.join(format!("rollout-2026-02-01T09-00-00-{cid}.jsonl")),
        &[
            json!({"type": "session_meta", "timestamp": "2026-02-01T09:00:00Z", "payload": {"id": cid, "cwd": wd}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Measure temp 300 \u{212a} today"}]}}),
            json!({"type": "response_item", "payload": {"type": "function_call_output", "output": "ok aria2c output"}}),
        ],
        t(3),
    );

    // 3. kimi: literal only in output.log (outside wire.jsonl)
    let kimi_home = env.home.join(".kimi-code");
    let ksdir = kimi_home.join("sessions/ws/kimi-0001");
    fs::create_dir_all(ksdir.join("agents/main/tasks/t1")).unwrap();
    write_lines_at(
        &kimi_home.join("session_index.jsonl"),
        &[json!({"sessionId": "kimi-0001", "sessionDir": ksdir, "workDir": wd})],
        t(4),
    );
    fs::write(
        ksdir.join("state.json"),
        json!({"cwd": wd, "updatedAt": ms(4), "title": "Kimi Log Search"}).to_string(),
    )
    .unwrap();
    write_lines_at(
        &ksdir.join("agents/main/wire.jsonl"),
        &[
            json!({"type": "turn.prompt", "input": [{"type": "text", "text": "Start background job"}]}),
        ],
        t(4),
    );
    fs::write(
        ksdir.join("agents/main/tasks/t1/output.log"),
        "fetching with aria2c succeeded\n",
    )
    .unwrap();

    // 4. step: literal in thinking block & CJK escaped
    let step_dir = env.home.join(".stepcode/agent/sessions").join(&wd_slug);
    write_lines_at(
        &step_dir.join("2026-02-01T07-00-00_step-0001.jsonl"),
        &[
            json!({"type": "session", "id": "step-0001", "cwd": wd, "timestamp": "2026-02-01T07:00:00Z"}),
            json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "thinking", "thinking": "考虑编译器优化方案"}]}}),
        ],
        t(5),
    );

    // 5. opencode SQLite tool output
    let oc_db = env.home.join(".local/share/opencode/opencode.db");
    fs::create_dir_all(oc_db.parent().unwrap()).unwrap();
    let con = Connection::open(&oc_db).unwrap();
    con.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, time_archived INTEGER);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, seq INTEGER, type TEXT, data TEXT);",
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_v2 VALUES ('oc-0001', 'p1', NULL, ?1, 'OC Task', ?2, ?3, NULL)",
        rusqlite::params![wd, ms(6), ms(6)],
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_message VALUES ('m1', 'oc-0001', 1, 'user', ?1)",
        rusqlite::params![json!({"text": "run tool"}).to_string()],
    )
    .unwrap();
    con.execute(
        "INSERT INTO session_message VALUES ('m2', 'oc-0001', 2, 'assistant', ?1)",
        rusqlite::params![json!({"content": [{"type": "tool", "name": "bash", "state": {"input": {"command": "echo hi"}, "output": "aria2c in oc"}}]}).to_string()],
    )
    .unwrap();
    drop(con);

    // 6. zcode SQLite tool output
    let zc_db = env.home.join(".zcode/cli/db/db.sqlite");
    fs::create_dir_all(zc_db.parent().unwrap()).unwrap();
    let con = Connection::open(&zc_db).unwrap();
    con.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, parent_id TEXT);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, sequence INTEGER, data TEXT);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, sequence INTEGER, data TEXT);",
    )
    .unwrap();
    con.execute(
        "INSERT INTO session VALUES ('zc-0001', ?1, 'ZC Task', ?2, ?3, NULL)",
        rusqlite::params![wd, ms(7), ms(7)],
    )
    .unwrap();
    con.execute(
        "INSERT INTO message VALUES ('zm1', 'zc-0001', 1, '{\"role\":\"user\"}')",
        [],
    )
    .unwrap();
    con.execute(
        "INSERT INTO part VALUES ('zp1', 'zm1', 1, '{\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"input\":{\"command\":\"check\"},\"output\":\"zcode aria2c output\"}}')",
        [],
    )
    .unwrap();
    drop(con);
}

#[test]
fn parity_literal_scan_across_stores_tools_and_cjk() {
    let env = SearchEnv::new("literal");
    let mut g = golden("parity_literal_scan_across_stores_tools_and_cjk", &env);
    install_standard_mocks(&env);
    seed_all_store_literal_fixtures(&env);

    // 1. aria2c hits claude (tool_use), codex (output), kimi (output.log), opencode (SQLite output), zcode (SQLite output)
    assert_search_parity(
        &mut g, &env,
        &["search", "aria2c"],
        &[("CW_MOCK_MODE", "none")],
        true,
    );

    // 2. Short <=3 ASCII word boundary: "cra" matches "cra token only", excludes "craftsmanship"
    assert_search_parity(&mut g, &env, &["search", "cra"], &[("CW_MOCK_MODE", "none")], true);

    // 3. Case-folding "k" matches U+212A Kelvin sign
    assert_search_parity(&mut g, &env, &["search", "k"], &[("CW_MOCK_MODE", "none")], true);

    // 4. CJK match in thinking block
    assert_search_parity(
        &mut g, &env,
        &["search", "编译器"],
        &[("CW_MOCK_MODE", "none")],
        true,
    );

    // 5. Filtered by --tool
    assert_search_parity(
        &mut g, &env,
        &["search", "aria2c", "--tool", "kimi"],
        &[("CW_MOCK_MODE", "none")],
        true,
    );
}

#[test]
fn parity_semantic_ranking_dedup_why_bare_and_all_truncation() {
    let env = SearchEnv::new("semantic");
    let mut g = golden("parity_semantic_ranking_dedup_why_bare_and_all_truncation", &env);
    install_standard_mocks(&env);

    let now = SystemTime::now();
    let t = |h: u64| now - Duration::from_secs(h * 3600 + 1800);
    let wd = env.workdir.to_string_lossy().into_owned();
    let wd_slug = wd.replace('/', "-");
    let step_dir = env.home.join(".stepcode/agent/sessions").join(&wd_slug);

    // 14 sessions: 2 exact "sem_hit" + 12 semantic "sem_hit" triggers where exact topic "target_exact" only in first 2,
    // plus 1 archived subagent session skipped unless --all.
    for i in 1..=14 {
        let sid = format!("step-s-{i:04}");
        let body = if i <= 2 {
            format!("Discuss target_exact and sem_hit topic #{i}")
        } else {
            format!("Paraphrase work sem_hit module #{i}")
        };
        write_lines_at(
            &step_dir.join(format!("2026-02-01T{:02}-00-00_{sid}.jsonl", 20 - i)),
            &[
                json!({"type": "session", "id": sid, "cwd": wd, "timestamp": "2026-02-01T00:00:00Z"}),
                json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": body}]}}),
            ],
            t(i as u64),
        );
    }
    write_lines_at(
        &step_dir.join("2026-02-01T01-00-00_subagent-secret.jsonl"),
        &[
            json!({"type": "session", "id": "subagent-secret", "cwd": wd, "timestamp": "2026-02-01T00:00:00Z"}),
            json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": "target_exact archived subagent sem_hit"}]}}),
        ],
        t(20),
    );

    // Default: exact (2) + top 10 semantic + "... and 2 weaker matches not shown ..."
    assert_search_parity(
        &mut g, &env,
        &["search", "target_exact"],
        &[("CW_MOCK_MODE", "smart"), ("CW_MOCK_MARKER", "sem_hit")],
        true,
    );

    // --all: includes archived subagent + all 12 semantic hits
    assert_search_parity(
        &mut g, &env,
        &["search", "target_exact", "--all"],
        &[("CW_MOCK_MODE", "smart"), ("CW_MOCK_MARKER", "sem_hit")],
        true,
    );

    // --why: prints full indented why lines
    assert_search_parity(
        &mut g, &env,
        &["search", "target_exact", "--why"],
        &[("CW_MOCK_MODE", "smart"), ("CW_MOCK_MARKER", "sem_hit")],
        true,
    );

    // Bare number reply -> inline WHY disabled
    assert_search_parity(
        &mut g, &env,
        &["search", "target_exact"],
        &[("CW_MOCK_MODE", "bare")],
        true,
    );
}

#[test]
fn parity_vault_notes_fresh_stale_and_raw_fallback() {
    let env = SearchEnv::new("vault");
    let mut g = golden("parity_vault_notes_fresh_stale_and_raw_fallback", &env);
    install_standard_mocks(&env);

    let now = SystemTime::now();
    let t = |h: u64| now - Duration::from_secs(h * 3600 + 1800);
    let wd = env.workdir.to_string_lossy().into_owned();
    let wd_slug = wd.replace('/', "-");
    let claude_dir = env.home.join(".claude/projects").join(&wd_slug);

    let id_fresh_match = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1";
    let id_fresh_raw_fb = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2";
    let id_stale = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3";

    write_lines_at(
        &claude_dir.join(format!("{id_fresh_match}.jsonl")),
        &[json!({"type": "user", "message": {"role": "user", "content": "Unrelated prompt"}})],
        t(1),
    );
    write_lines_at(
        &claude_dir.join(format!("{id_fresh_raw_fb}.jsonl")),
        &[
            json!({"type": "user", "message": {"role": "user", "content": "Mentions nfc_token deep in transcript"}}),
        ],
        t(2),
    );
    write_lines_at(
        &claude_dir.join(format!("{id_stale}.jsonl")),
        &[
            json!({"type": "user", "message": {"role": "user", "content": "Raw stale nfc_token transcript"}}),
        ],
        t(3),
    );

    let notes_proj = env.vault.join("workdir");
    fs::create_dir_all(&notes_proj).unwrap();
    // Fresh note containing nfc_token
    fs::write(
        notes_proj.join("note1.md"),
        format!(
            "---\nsession: \"{id_fresh_match}\"\nnoted: 2035-01-01T00:00\n---\n\n## Summary\n- Fixed nfc_token bug in reader\n"
        ),
    )
    .unwrap();
    // Fresh note WITHOUT nfc_token -> falls back to raw transcript, so NOT counted as fresh note batch
    fs::write(
        notes_proj.join("note2.md"),
        format!(
            "---\nsession: \"{id_fresh_raw_fb}\"\nnoted: 2035-01-01T00:00\n---\n\n## Summary\n- General cleanup\n"
        ),
    )
    .unwrap();
    // Stale note -> ignored in favor of raw transcript
    fs::write(
        notes_proj.join("note3.md"),
        format!(
            "---\nsession: \"{id_stale}\"\nnoted: 2020-01-01T00:00\n---\n\n## Summary\n- Old stale summary\n"
        ),
    )
    .unwrap();

    assert_search_parity(
        &mut g, &env,
        &["search", "nfc_token"],
        &[
            ("CW_MOCK_MODE", "smart"),
            ("CW_MOCK_MARKER", "nfc_token"),
            ("CW_MOCK_LOG", &env.prompt_log.to_string_lossy()),
        ],
        true,
    );

    let logged = fs::read_to_string(&env.prompt_log).unwrap();
    assert!(logged.contains("Each entry below is a written summary of the conversation"));
}

#[test]
fn parity_judge_fallback_errors_and_all_picked_reask() {
    let env = SearchEnv::new("fallback");
    let mut g = golden("parity_judge_fallback_errors_and_all_picked_reask", &env);
    install_standard_mocks(&env);

    let now = SystemTime::now();
    let t = |h: u64| now - Duration::from_secs(h * 3600 + 1800);
    let wd = env.workdir.to_string_lossy().into_owned();
    let wd_slug = wd.replace('/', "-");
    let step_dir = env.home.join(".stepcode/agent/sessions").join(&wd_slug);

    for i in 1..=6 {
        let sid = format!("fb-{i:04}");
        let body = if i == 1 {
            "has exact_only_hit inside"
        } else {
            "other sem_hit candidate"
        };
        write_lines_at(
            &step_dir.join(format!("2026-02-01T0{i}-00-00_{sid}.jsonl")),
            &[
                json!({"type": "session", "id": sid, "cwd": wd, "timestamp": "2026-02-01T00:00:00Z"}),
                json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": body}]}}),
            ],
            t(i as u64),
        );
    }

    // 1. Missing `step` on PATH -> falls back cleanly to `claude`
    assert_search_parity(
        &mut g, &env,
        &["search", "exact_only_hit"],
        &[("CW_MOCK_MODE", "smart"), ("CW_MOCK_MARKER", "sem_hit")],
        false,
    );

    // 2. Auth failure on `step` -> falls back to `claude`
    assert_search_parity(
        &mut g, &env,
        &["search", "exact_only_hit"],
        &[
            ("CW_MOCK_MODE", "smart"),
            ("CW_MOCK_MARKER", "sem_hit"),
            ("CW_MOCK_FAIL_JUDGE", "step"),
        ],
        true,
    );

    // 3. Pinned --judge step failing WITH exact matches -> degrades cleanly with exit 0
    assert_search_parity(
        &mut g, &env,
        &["search", "--judge", "step", "exact_only_hit"],
        &[("CW_MOCK_FAIL_JUDGE", "step")],
        true,
    );

    // 4. Pinned --judge step failing WITHOUT exact matches -> exits 1 with hint
    assert_search_parity(
        &mut g, &env,
        &["search", "--judge", "step", "no_literal_anywhere"],
        &[("CW_MOCK_FAIL_JUDGE", "step")],
        true,
    );

    // 5. ALL_PICKED_MIN (>=5 candidates, judge picks all of them -> re-ask once)
    let py_cnt = env.root.join("py_cnt.txt");
    let rs_cnt = env.root.join("rs_cnt.txt");
    let py = reference(
        &mut g,
        &env,
        &["search", "exact_only_hit"],
        &[
            ("CW_MOCK_MODE", "all_once"),
            ("CW_MOCK_COUNT_FILE", &py_cnt.to_string_lossy()),
        ],
        true,
    );
    let rs = run_bin(
        &env,
        &["search", "exact_only_hit"],
        &[
            ("CW_MOCK_MODE", "all_once"),
            ("CW_MOCK_COUNT_FILE", &rs_cnt.to_string_lossy()),
        ],
        true,
    );
    assert_eq!(rs.status.code(), py.status.code());
    assert_eq!(
        String::from_utf8_lossy(&rs.stdout),
        String::from_utf8_lossy(&py.stdout)
    );
    assert_eq!(
        String::from_utf8_lossy(&rs.stderr),
        String::from_utf8_lossy(&py.stderr)
    );
}

#[test]
fn parity_agy_judge_and_multi_batch_chunking() {
    let env = SearchEnv::new("multibatch");
    let mut g = golden("parity_agy_judge_and_multi_batch_chunking", &env);
    install_standard_mocks(&env);

    let now = SystemTime::now();
    let t = |i: u64| now - Duration::from_secs(i * 60 + 60);
    let wd = env.workdir.to_string_lossy().into_owned();
    let wd_slug = wd.replace('/', "-");
    let step_dir = env.home.join(".stepcode/agent/sessions").join(&wd_slug);

    // 55 sessions -> 2 raw chunks (50 in batch 1/2, 5 in batch 2/2).
    // Items 5 and 20 sit in chunk 1; items 52 and 54 sit in chunk 2; item 55 triggers partial failure when requested.
    for i in 1..=55u64 {
        let sid = format!("mb-{i:04}");
        let body = if i == 1 {
            "exact_mb_topic primary session".to_string()
        } else if matches!(i, 5 | 20 | 52 | 54) {
            format!("candidate sem_mb hit #{i}")
        } else if i == 55 {
            "candidate batch_fail_marker tail".to_string()
        } else {
            format!("ordinary background task #{i}")
        };
        write_lines_at(
            &step_dir.join(format!("2026-02-01T00-{:02}-00_{sid}.jsonl", 59 - i)),
            &[
                json!({"type": "session", "id": sid, "cwd": wd, "timestamp": "2026-02-01T00:00:00Z"}),
                json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": body}]}}),
            ],
            t(i),
        );
    }

    // 1. --judge agy exercises non-stdin `--print=<prompt>` arg + 2-batch ordering across chunks
    assert_search_parity(
        &mut g, &env,
        &["search", "--judge", "agy", "exact_mb_topic"],
        &[
            ("CW_MOCK_MODE", "smart"),
            ("CW_MOCK_MARKER", "sem_mb"),
            ("CW_MOCK_LOG", &env.prompt_log.to_string_lossy()),
        ],
        true,
    );
    let logged = fs::read_to_string(&env.prompt_log).unwrap();
    assert!(logged.contains("=== JUDGE=agy ==="));
    assert!(logged.contains("sem_mb"));

    // 2. Partial batch failure: batch 1/2 succeeds, batch 2/2 fails on `batch_fail_marker`
    assert_search_parity(
        &mut g, &env,
        &["search", "--judge", "step", "exact_mb_topic"],
        &[
            ("CW_MOCK_MODE", "smart"),
            ("CW_MOCK_MARKER", "sem_mb"),
            ("CW_MOCK_FAIL_JUDGE", "step"),
            ("CW_MOCK_FAIL_SUBSTR", "batch_fail_marker"),
            ("CW_MOCK_FAIL_MSG", "transient chunk error"),
        ],
        true,
    );
}
