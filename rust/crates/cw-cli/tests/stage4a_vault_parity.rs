//! Replays golden outputs recorded on Linux (see tests/fixtures/README.md) and drives
//! POSIX sh fake tools, so it runs on Unix only.
#![cfg(unix)]

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};

mod common;
use common::{iso_utc, remove_stable_root, stable_root, Golden};

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}


struct TestEnv {
    root: PathBuf,
    home: PathBuf,
    vault: PathBuf,
    mock_bin: PathBuf,
    work: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let root = stable_root(&format!("cw_stage4a_{tag}"));
        let home = root.join("home");
        let vault = root.join("vault");
        let mock_bin = root.join("mock_bin");
        let work = root.join("board");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&vault).unwrap();
        fs::create_dir_all(&mock_bin).unwrap();
        fs::create_dir_all(&work).unwrap();
        Self {
            root,
            home,
            vault,
            mock_bin,
            work,
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        remove_stable_root(&self.root);
    }
}

fn path_with_mock(mock_bin: &Path) -> String {
    let orig = std::env::var("PATH").unwrap_or_default();
    format!("{}:{orig}", mock_bin.display())
}

fn run_rust(
    env: &TestEnv,
    cwd: Option<&Path>,
    args: &[&str],
    extra_envs: &[(&str, &str)],
) -> Output {
    let mut cmd = Command::new(cw_bin());
    cmd.args(args)
        .current_dir(cwd.unwrap_or(&env.work))
        .env("HOME", &env.home)
        .env("CW_VAULT", &env.vault)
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
        .env_remove("CW_EMBEDDING_URL")
        .env_remove("CW_EMBEDDING_MODEL")
        .env_remove("CW_EMBEDDING_API_KEY")
        .env_remove("CW_LLM_WIKI")
        .env_remove("CW_LLM_WIKI_API")
        .env_remove("LLM_WIKI_API_TOKEN");
    for &(k, v) in extra_envs {
        if v == "__UNSET__" {
            cmd.env_remove(k);
        } else {
            cmd.env(k, v);
        }
    }
    cmd.output().unwrap()
}

/// The reference output, recorded from the Python implementation before it was removed.
/// `CW_BLESS=1` re-records it from the Rust binary.
fn reference(
    g: &mut Golden,
    env: &TestEnv,
    cwd: Option<&Path>,
    args: &[&str],
    extra_envs: &[(&str, &str)],
) -> Output {
    g.sub("$ROOT", &env.root);
    let label = format!("{args:?} cwd={cwd:?} {extra_envs:?}");
    g.output(&label, || run_reference(env, cwd, args, extra_envs))
}

/// The environments a step runs in: the reference env is only used while blessing.
fn envs<'a>(r_env: &'a TestEnv, p_env: &'a TestEnv) -> Vec<&'a TestEnv> {
    if common::blessing() {
        vec![r_env, p_env]
    } else {
        vec![r_env]
    }
}

fn run_reference(
    env: &TestEnv,
    cwd: Option<&Path>,
    args: &[&str],
    extra_envs: &[(&str, &str)],
) -> Output {
    run_rust(env, cwd, args, extra_envs)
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

/// Installs a POSIX sh judge; `body` reads the prompt from stdin.
fn install_mock_judge(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    let script = format!("#!/bin/sh\n{body}\n");
    fs::write(&path, script).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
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

fn seed_codex_session(
    home: &Path,
    sid: &str,
    cwd: &str,
    turns: &[(&str, &str)],
    age_secs: u64,
) -> PathBuf {
    let mtime = SystemTime::now() - Duration::from_secs(age_secs);
    let path = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("11")
        .join("01")
        .join(format!("rollout-2026-11-01T10-00-00-{sid}.jsonl"));
    let mut lines = vec![json!({
        "type": "session_meta",
        "timestamp": "2026-11-01T10:00:00Z",
        "payload": {"id": sid, "cwd": cwd, "timestamp": "2026-11-01T10:00:00Z"}
    })];
    for (u, a) in turns {
        lines.push(json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": u}]}}));
        lines.push(json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": a}]}}));
    }
    write_lines_at(&path, &lines, mtime);
    path
}

fn normalize_timestamps(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        // Match YYYY-MM-DDTHH:MM
        if i + 16 <= b.len()
            && b[i..i + 4].iter().all(u8::is_ascii_digit)
            && b[i + 4] == b'-'
            && b[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && b[i + 7] == b'-'
            && b[i + 8..i + 10].iter().all(u8::is_ascii_digit)
            && b[i + 10] == b'T'
            && b[i + 11..i + 13].iter().all(u8::is_ascii_digit)
            && b[i + 13] == b':'
            && b[i + 14..i + 16].iter().all(u8::is_ascii_digit)
        {
            out.push_str("<TS_ISO>");
            i += 16;
            continue;
        }
        // Match YYYY-MM-DD HH:MM
        if i + 16 <= b.len()
            && b[i..i + 4].iter().all(u8::is_ascii_digit)
            && b[i + 4] == b'-'
            && b[i + 5..i + 7].iter().all(u8::is_ascii_digit)
            && b[i + 7] == b'-'
            && b[i + 8..i + 10].iter().all(u8::is_ascii_digit)
            && b[i + 10] == b' '
            && b[i + 11..i + 13].iter().all(u8::is_ascii_digit)
            && b[i + 13] == b':'
            && b[i + 14..i + 16].iter().all(u8::is_ascii_digit)
        {
            out.push_str("<TS_SPACE>");
            i += 16;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[test]
fn stage4a_note_and_context_and_wiki_and_ask_error_parity() {
    let mut g = Golden::new("stage4a/stage4a_note_and_context_and_wiki_and_ask_error_parity");
    let env = TestEnv::new("errors");

    let cases: &[(&str, &[&str])] = &[
        ("note empty", &["note"]),
        ("note bad flag", &["note", "--nope"]),
        ("note bad judge", &["note", "1", "--judge", "nope"]),
        ("note bad since", &["note", "--since", "bad"]),
        ("note dry-run alone", &["note", "--dry-run"]),
        ("note missing value", &["note", "--vault"]),
        ("note missing cache", &["note", "1"]),
        (
            "note missing vault",
            &["note", "1", "--vault", "/nonexistent/vault"],
        ),
        ("context bad limit", &["context", "--limit", "0"]),
        ("context extra arg", &["context", "dir1", "dir2"]),
        (
            "context bad llm-wiki",
            &["context", "--llm-wiki", "/nonexistent"],
        ),
        ("context no notes", &["context"]),
        ("wiki bad flag", &["wiki", "--nope"]),
        ("wiki bad judge", &["wiki", "x", "--judge", "nope"]),
        ("wiki bad tool", &["wiki", "x", "--tool", "nope"]),
        ("wiki bad max", &["wiki", "x", "--max", "0"]),
        ("wiki conflicting modes", &["wiki", "--stale", "--discover"]),
        ("wiki stale words", &["wiki", "--stale", "foo"]),
        ("wiki project _home", &["wiki", "--project", "_home"]),
        ("ask empty", &["ask"]),
        ("ask bad flag", &["ask", "--nope"]),
        ("ask bad judge", &["ask", "q", "--judge", "nope"]),
        ("ask empty vault", &["ask", "how"]),
    ];

    for (label, args) in cases {
        let r = run_rust(&env, None, args, &[]);
        let p = reference(&mut g, &env, None, args, &[]);
        assert_exact_parity(label, &r, &p);
    }
}

#[test]
fn stage4a_note_one_and_row_syntax_and_own_notes_parity() {
    let mut g = Golden::new("stage4a/stage4a_note_one_and_row_syntax_and_own_notes_parity");
    // `cw N` resolves a codex row with no timestamp, so the note is named after today
    // (as in Python); $TODAY is replayed as the day of the run.
    let r_env = TestEnv::new("note_rust");
    let p_env = TestEnv::new("note_py");

    let judge_script = r###"
cat >/dev/null
printf '## 做了什么\n- 修好了 USB 枚举\n\n## 为什么\n- 握手超时\n\n## 还剩什么\n- 回归测试\n'
"###;
    for env in [&r_env, &p_env] {
        install_mock_judge(&env.mock_bin, "step", judge_script);
        let work_str = env.work.to_string_lossy().into_owned();
        seed_codex_session(
            &env.home,
            "11111111-1111-1111-1111-111111111111",
            &work_str,
            &[
                ("修 USB 枚举", "已修复"),
                ("再检查一下", "超时已解决"),
                ("最后验证", "还需要回归测试"),
            ],
            3600,
        );
    }

    assert_eq!(
        run_rust(&r_env, None, &["sessions"], &[]).status.code(),
        Some(0)
    );
    assert_eq!(
        reference(&mut g, &p_env, None, &["sessions"], &[]).status.code(),
        Some(0)
    );

    let r_out = run_rust(&r_env, None, &["1", "note"], &[]);
    let p_out = reference(&mut g, &p_env, None, &["1", "note"], &[]);
    assert_exact_parity("1 note", &r_out, &p_out);

    let r_notes: Vec<_> = fs::read_dir(r_env.vault.join("board"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut r_sorted = r_notes.clone();
    r_sorted.sort();
    let p_sorted = g.value("notes in board", || {
        let mut names: Vec<String> = fs::read_dir(p_env.vault.join("board"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        json!(names)
    });
    let p_sorted: Vec<String> = serde_json::from_value(p_sorted).unwrap();
    assert_eq!(r_sorted, p_sorted);

    // Append handwritten notes under OWN_MARKER, then re-note and verify preservation
    let note_name = r_sorted.iter().find(|n| *n != "_index.md").unwrap();
    for env in envs(&r_env, &p_env) {
        let p = env.vault.join("board").join(note_name);
        let mut s = fs::read_to_string(&p).unwrap();
        s.push_str("- 手工补充条目\n");
        fs::write(&p, s).unwrap();
    }
    let r2 = run_rust(&r_env, None, &["note", "1"], &[]);
    let p2 = reference(&mut g, &p_env, None, &["note", "1"], &[]);
    assert_exact_parity("re-note 1", &r2, &p2);

    let r_root_s = r_env.root.to_string_lossy().into_owned();
    let p_root_s = p_env.root.to_string_lossy().into_owned();
    let r_note_txt = normalize_timestamps(
        &fs::read_to_string(r_env.vault.join("board").join(note_name)).unwrap(),
    )
    .replace(&r_root_s, "<ROOT>");
    let p_note_txt = g.text("re-noted note", || {
        normalize_timestamps(
            &fs::read_to_string(p_env.vault.join("board").join(note_name)).unwrap(),
        )
        .replace(&p_root_s, "<ROOT>")
    });
    assert_eq!(r_note_txt, p_note_txt);
    assert!(r_note_txt.contains("- 手工补充条目"));

    let r_idx = normalize_timestamps(
        &fs::read_to_string(r_env.vault.join("board").join("_index.md")).unwrap(),
    );
    let p_idx = g.text("board/_index.md", || {
        normalize_timestamps(
            &fs::read_to_string(p_env.vault.join("board").join("_index.md")).unwrap(),
        )
    });
    assert_eq!(r_idx, p_idx);

    assert_eq!(
        fs::read_to_string(r_env.vault.join("_schema.md")).unwrap(),
        g.text("_schema.md", || fs::read_to_string(p_env.vault.join("_schema.md")).unwrap())
    );
    let r_log = normalize_timestamps(&fs::read_to_string(r_env.vault.join("_log.md")).unwrap());
    let p_log = g.text("_log.md", || {
        normalize_timestamps(&fs::read_to_string(p_env.vault.join("_log.md")).unwrap())
    });
    assert_eq!(r_log, p_log);

    // cw note --index parity
    let r_idx_cmd = run_rust(&r_env, None, &["note", "--index"], &[]);
    let p_idx_cmd = reference(&mut g, &p_env, None, &["note", "--index"], &[]);
    assert_exact_parity("note --index", &r_idx_cmd, &p_idx_cmd);
}

#[test]
fn stage4a_sort_home_and_note_all_parity() {
    let mut g = Golden::new("stage4a/stage4a_sort_home_and_note_all_parity");
    // `note --all` names each note after its session's day; the session is seeded an hour
    // ago, which is yesterday during the first hour of a UTC day.
    let session_day = iso_utc(SystemTime::now() - Duration::from_secs(3600));
    g.sub("$SESSION_DAY", &session_day[..10]);
    let r_env = TestEnv::new("sort_rust");
    let p_env = TestEnv::new("sort_py");

    let judge_script = r###"
prompt=$(cat)
case $prompt in
    *"Sort each into the project"*) printf 'H1 -> tessmartupdater\nH2 -> new: Rock 5B\nH3 -> keep\n' ;;
    *) printf '## Done\n- auto noted\n\n## Why\n- clean\n\n## Open\n- none\n' ;;
esac
"###;

    for env in [&r_env, &p_env] {
        install_mock_judge(&env.mock_bin, "step", judge_script);
        fs::create_dir_all(env.vault.join("TesSmartUpdater")).unwrap();
        let home_vault = env.vault.join("_home");
        fs::create_dir_all(&home_vault).unwrap();
        fs::write(
            home_vault.join("2026-11-01 n1.md"),
            "---\ntitle: \"Update tool\"\nsession: \"s1\"\nupdated: 2026-11-01T10:00\nnoted: 2026-11-01T11:00\n---\n# Update tool\n\n## Done\n- TesSmartUpdater OTA\n",
        )
        .unwrap();
        fs::write(
            home_vault.join("2026-11-02 n2.md"),
            "---\ntitle: \"PCIe bringup\"\nsession: \"s2\"\nupdated: 2026-11-02T10:00\nnoted: 2026-11-02T11:00\n---\n# PCIe bringup\n\n## Done\n- Rock 5B DTS\n",
        )
        .unwrap();
        fs::write(
            home_vault.join("2026-11-03 n3.md"),
            "---\ntitle: \"Check disk\"\nsession: \"s3\"\nupdated: 2026-11-03T10:00\nnoted: 2026-11-03T11:00\n---\n# Check disk\n\n## Done\n- df -h\n",
        )
        .unwrap();
        let work_str = env.work.to_string_lossy().into_owned();
        seed_codex_session(
            &env.home,
            "22222222-2222-2222-2222-222222222222",
            &work_str,
            &[("u1", "a1"), ("u2", "a2"), ("u3", "a3")],
            3600,
        );
    }

    let r_dry = run_rust(&r_env, None, &["note", "--sort-home", "--dry-run"], &[]);
    let p_dry = reference(&mut g, &p_env, None, &["note", "--sort-home", "--dry-run"], &[]);
    assert_exact_parity("sort-home dry-run", &r_dry, &p_dry);

    let r_run = run_rust(&r_env, None, &["note", "--sort-home", "-y"], &[]);
    let p_run = reference(&mut g, &p_env, None, &["note", "--sort-home", "-y"], &[]);
    assert_exact_parity("sort-home -y", &r_run, &p_run);

    assert!(r_env
        .vault
        .join("TesSmartUpdater")
        .join("2026-11-01 n1.md")
        .is_file());
    assert!(r_env
        .vault
        .join("Rock 5B")
        .join("2026-11-02 n2.md")
        .is_file());
    assert!(r_env.vault.join("_home").join("2026-11-03 n3.md").is_file());
    let r_kept = fs::read_to_string(r_env.vault.join("_home").join("2026-11-03 n3.md")).unwrap();
    let p_kept = g.text("kept _home note", || {
        fs::read_to_string(p_env.vault.join("_home").join("2026-11-03 n3.md")).unwrap()
    });
    assert_eq!(r_kept, p_kept);

    let r_all = run_rust(
        &r_env,
        None,
        &["note", "--all", "--since", "30d", "-y"],
        &[],
    );
    let p_all = reference(&mut g, &p_env,
        None,
        &["note", "--all", "--since", "30d", "-y"],
        &[],
    );
    assert_exact_parity("note --all -y", &r_all, &p_all);
}

#[test]
fn stage4a_context_and_llm_wiki_mock_http_parity() {
    let mut g = Golden::new("stage4a/stage4a_context_and_llm_wiki_mock_http_parity");
    let env = TestEnv::new("context_http");
    let board = env.vault.join("board");
    fs::create_dir_all(&board).unwrap();
    fs::write(
        board.join("2026-11-01 USB 枚举.md"),
        "---\ntitle: \"USB 枚举\"\ntool: \"claude\"\nsession: \"s1\"\nupdated: 2026-11-01T10:00\nnoted: 2026-11-01T11:00\nresume: \"cw resume claude s1\"\n---\n# USB 枚举\n\n## 做了什么\n- 修好枚举\n",
    )
    .unwrap();
    fs::write(
        board.join("_project.md"),
        "---\nkind: cw-project\nproject: \"board\"\nbuilt: 2026-11-02T12:00\nsources: [\"2026-11-01 USB 枚举\"]\n---\n# board\n\nBuilt by `cw wiki --project` from 1 note.\n\n## 现状\n- 一切正常 [[2026-11-01 USB 枚举|N1]]\n",
    )
    .unwrap();

    // Without CW_LLM_WIKI
    let r_plain = run_rust(&env, None, &["context"], &[]);
    let p_plain = reference(&mut g, &env, None, &["context"], &[]);
    assert_exact_parity("context plain", &r_plain, &p_plain);

    // With CW_LLM_WIKI + unreachable API (name fallback)
    let llm_root = env.root.join("llm-wiki");
    fs::create_dir_all(llm_root.join("wiki").join("entities")).unwrap();
    fs::create_dir_all(llm_root.join("wiki").join("concepts")).unwrap();
    fs::write(
        llm_root.join("wiki").join("entities").join("board.md"),
        "---\ntype: entity\ntitle: \"Board\"\n---\n# Board\n\nThe board boots from SPI.\n",
    )
    .unwrap();
    let llm_str = llm_root.to_string_lossy().into_owned();
    let r_fb = run_rust(
        &env,
        None,
        &["context"],
        &[
            ("CW_LLM_WIKI", &llm_str),
            ("CW_LLM_WIKI_API", "http://127.0.0.1:9"),
        ],
    );
    let p_fb = reference(&mut g, &env,
        None,
        &["context"],
        &[
            ("CW_LLM_WIKI", &llm_str),
            ("CW_LLM_WIKI_API", "http://127.0.0.1:9"),
        ],
    );
    assert_exact_parity("context llm-wiki fallback", &r_fb, &p_fb);

    // With loopback mock HTTP server
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let llm_root_srv = llm_root.clone();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp_json = if req.starts_with("GET ") {
                    json!({"ok": true, "projects": [{"id": "p1", "path": llm_root_srv}]})
                } else {
                    json!({"ok": true, "results": [{"path": "wiki/concepts/net.md", "title": "Net", "content": "---\ntitle: \"Net\"\n---\n# Net\n\nFound via HTTP API.\n"}]})
                };
                let body = resp_json.to_string();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(http.as_bytes());
            } else {
                thread::sleep(Duration::from_millis(10));
            }
        }
    });

    let api_url = format!("http://127.0.0.1:{port}");
    g.sub("$API_URL", &api_url);
    let r_api = run_rust(
        &env,
        None,
        &["context"],
        &[("CW_LLM_WIKI", &llm_str), ("CW_LLM_WIKI_API", &api_url)],
    );
    let p_api = reference(&mut g, &env,
        None,
        &["context"],
        &[("CW_LLM_WIKI", &llm_str), ("CW_LLM_WIKI_API", &api_url)],
    );
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
    assert_exact_parity("context llm-wiki api", &r_api, &p_api);
}

#[test]
fn stage4a_wiki_project_lint_and_ask_parity() {
    let mut g = Golden::new("stage4a/stage4a_wiki_project_lint_and_ask_parity");
    // `cw wiki` lists pages with the minute they were built.
    g.sub_now();
    let r_env = TestEnv::new("wiki_rust");
    let p_env = TestEnv::new("wiki_py");

    let judge_script = r###"
prompt=$(cat)
lower=$(printf '%s' "$prompt" | LC_ALL=C tr 'A-Z' 'a-z')
case $prompt in
    *"Propose the distinct topics"*) printf '1. SCA -- 软件组成\n' ;;
    *"Write the knowledge-base page about this topic"*)
        case $prompt in
            *"Topic: SCA"*) printf '## 概要\n- 见 SBOM 与 `grype sbom:<SBOM>` [S1]\n' ;;
            *) printf '## 概要\n- 用 Dependency-Track 做 SBOM [S1]\n' ;;
        esac
        ;;
    *"Write the project's overview page"*)
        printf '## 概要\n- board 是 USB 灯条固件。[N1]\n\n## 现状\n- 枚举已修好。[N1][N2]\n' ;;
    *"Update the page so it reflects them"*)
        printf '## 概要\n- board 是 USB 灯条固件。[N2]\n\n## 现状\n- 回归已通过。[N1][N3]\n' ;;
    *)
        case $lower in
            *check*)
                case $prompt in
                    *"## 矛盾"*)
                        printf '## 矛盾\n- 无\n\n## 可能已过时\n- 旧问题已关闭。[N1]\n\n## 缺口\n- 无\n'
                        exit 0
                        ;;
                esac
                ;;
        esac
        case $prompt in
            *"Pick the pages most likely to answer"*) printf 'E1\n' ;;
            *"Answer the question from these pages"*) printf '用 Dependency-Track 做 SBOM。[E1]\n' ;;
            *) printf '## Done\n- ok\n' ;;
        esac
        ;;
esac
"###;

    for env in [&r_env, &p_env] {
        install_mock_judge(&env.mock_bin, "step", judge_script);
        let work_str = env.work.to_string_lossy().into_owned();
        seed_codex_session(
            &env.home,
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa",
            &work_str,
            &[
                ("SBOM and SCA workflow", "Use Dependency-Track for SBOM and SCA"),
                ("detail", "done"),
                ("end", "ok"),
            ],
            3600,
        );
        let board = env.vault.join("board");
        fs::create_dir_all(&board).unwrap();
        fs::write(
            board.join("2026-11-01 USB 枚举.md"),
            "---\ntitle: \"USB 枚举\"\ntool: \"claude\"\nsession: \"s1\"\nupdated: 2026-11-01T10:00\nnoted: 2026-11-01T11:00\n---\n# USB 枚举\n\n## 做了什么\n- 修好枚举\n",
        )
        .unwrap();
        fs::write(
            board.join("2026-11-05 回归.md"),
            "---\ntitle: \"回归\"\ntool: \"claude\"\nsession: \"s2\"\nupdated: 2026-11-05T10:00\nnoted: 2026-11-05T11:00\n---\n# 回归\n\n## 还剩什么\n- 跑回归\n",
        )
        .unwrap();

        // LLM wiki duplicates + review.json
        let llm_root = env.root.join("work-wiki");
        for rel in [
            "entities/devgetter",
            "entities/dev-getter",
            "concepts/DevGetter",
        ] {
            let p = llm_root.join("wiki").join(format!("{rel}.md"));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "---\ntype: x\n---\n# x\n").unwrap();
        }
        fs::create_dir_all(llm_root.join(".llm-wiki")).unwrap();
        fs::write(
            llm_root.join(".llm-wiki").join("review.json"),
            json!([
                {"type": "suggestion", "title": "Write a guide", "resolved": false},
                {"type": "contradiction", "title": "LPO register", "resolved": false, "affectedPages": ["wiki/concepts/lpo.md"]},
            ])
            .to_string(),
        )
        .unwrap();
    }

    // Empty wiki list
    assert_exact_parity(
        "wiki empty",
        &run_rust(&r_env, None, &["wiki"], &[]),
        &reference(&mut g, &p_env, None, &["wiki"], &[]),
    );

    // cw wiki SBOM -> SCA (crosslink + related) -> discover
    assert_exact_parity(
        "wiki SBOM",
        &run_rust(&r_env, None, &["wiki", "SBOM"], &[]),
        &reference(&mut g, &p_env, None, &["wiki", "SBOM"], &[]),
    );
    assert_exact_parity(
        "wiki SCA",
        &run_rust(&r_env, None, &["wiki", "SCA"], &[]),
        &reference(&mut g, &p_env, None, &["wiki", "SCA"], &[]),
    );
    let r_sca = normalize_timestamps(
        &fs::read_to_string(r_env.vault.join("_wiki").join("SCA.md")).unwrap(),
    );
    let p_sca = g.text("_wiki/SCA.md", || {
        normalize_timestamps(&fs::read_to_string(p_env.vault.join("_wiki").join("SCA.md")).unwrap())
    });
    assert_eq!(r_sca, p_sca);
    assert!(r_sca.contains("[[SBOM]]"));
    assert!(r_sca.contains("`grype sbom:<SBOM>`"));

    assert_exact_parity(
        "wiki list",
        &run_rust(&r_env, None, &["wiki"], &[]),
        &reference(&mut g, &p_env, None, &["wiki"], &[]),
    );

    assert_exact_parity(
        "wiki --discover --dry-run",
        &run_rust(&r_env, None, &["wiki", "--discover", "--dry-run"], &[]),
        &reference(&mut g, &p_env, None, &["wiki", "--discover", "--dry-run"], &[]),
    );

    // Age SBOM.md built time so --stale & --rebuild detect it
    for env in envs(&r_env, &p_env) {
        let sbom = env.vault.join("_wiki").join("SBOM.md");
        let txt = fs::read_to_string(&sbom).unwrap();
        let line = txt.lines().find(|l| l.starts_with("built: ")).unwrap();
        let aged = txt.replacen(line, "built: 2020-01-01T00:00", 1);
        fs::write(&sbom, aged).unwrap();
    }
    assert_exact_parity(
        "wiki --stale",
        &run_rust(&r_env, None, &["wiki", "--stale"], &[]),
        &reference(&mut g, &p_env, None, &["wiki", "--stale"], &[]),
    );
    assert_exact_parity(
        "wiki --rebuild -y",
        &run_rust(&r_env, None, &["wiki", "--rebuild", "-y"], &[]),
        &reference(&mut g, &p_env, None, &["wiki", "--rebuild", "-y"], &[]),
    );

    // cw wiki --project, --projects, --lint
    assert_exact_parity(
        "wiki --project",
        &run_rust(&r_env, None, &["wiki", "--project"], &[]),
        &reference(&mut g, &p_env, None, &["wiki", "--project"], &[]),
    );
    assert_exact_parity(
        "wiki --projects -y (current)",
        &run_rust(&r_env, None, &["wiki", "--projects", "-y"], &[]),
        &reference(&mut g, &p_env, None, &["wiki", "--projects", "-y"], &[]),
    );

    // Add a third note to trigger incremental update + broken link for lint
    for env in [&r_env, &p_env] {
        let board = env.vault.join("board");
        fs::write(
            board.join("2099-01-01 回归通过.md"),
            "---\ntitle: \"回归通过\"\ntool: \"claude\"\nsession: \"s9\"\nupdated: 2099-01-01T10:00\nnoted: 2099-01-01T11:00\n---\n# 回归通过\n\n## 做了什么\n- 全部通过\n",
        )
        .unwrap();
    }
    assert_exact_parity(
        "wiki --project (update)",
        &run_rust(&r_env, None, &["wiki", "--project", "board"], &[]),
        &reference(&mut g, &p_env, None, &["wiki", "--project", "board"], &[]),
    );
    let r_proj = normalize_timestamps(
        &fs::read_to_string(r_env.vault.join("board").join("_project.md")).unwrap(),
    );
    let p_proj = g.text("board/_project.md", || {
        normalize_timestamps(
            &fs::read_to_string(p_env.vault.join("board").join("_project.md")).unwrap(),
        )
    });
    assert_eq!(r_proj, p_proj);

    // Lint with mock LLM wiki
    let r_llm = r_env.root.join("work-wiki").to_string_lossy().into_owned();
    let p_llm = p_env.root.join("work-wiki").to_string_lossy().into_owned();
    let r_lint = run_rust(
        &r_env,
        None,
        &["wiki", "--lint", "-y"],
        &[
            ("CW_LLM_WIKI", &r_llm),
            ("CW_LLM_WIKI_API", "http://127.0.0.1:9"),
        ],
    );
    let p_lint = reference(&mut g, &p_env,
        None,
        &["wiki", "--lint", "-y"],
        &[
            ("CW_LLM_WIKI", &p_llm),
            ("CW_LLM_WIKI_API", "http://127.0.0.1:9"),
        ],
    );
    assert_exact_parity("wiki --lint -y", &r_lint, &p_lint);
    let r_lint_txt =
        normalize_timestamps(&fs::read_to_string(r_env.vault.join("_lint.md")).unwrap())
            .replace(&r_llm, "<LLM_WIKI>");
    let p_lint_txt = g.text("_lint.md", || {
        normalize_timestamps(&fs::read_to_string(p_env.vault.join("_lint.md")).unwrap())
            .replace(&p_llm, "<LLM_WIKI>")
    });
    assert_eq!(r_lint_txt, p_lint_txt);

    // cw ask --save
    let r_ask = run_rust(&r_env, None, &["ask", "SBOM 怎么做？", "--save"], &[]);
    let p_ask = reference(&mut g, &p_env, None, &["ask", "SBOM 怎么做？", "--save"], &[]);
    assert_exact_parity("ask --save", &r_ask, &p_ask);
}

#[test]
fn approved_review_applies_the_proposal_without_a_full_rebuild() {
    let env = TestEnv::new("project_approve");
    let folder = env.vault.join("board");
    fs::create_dir_all(&folder).unwrap();
    let add = |id, date| {
        fs::write(
            folder.join(format!("{id}.md")),
            format!("---\ntitle: \"{id}\"\ntool: \"claude\"\nsession: \"{id}\"\nnoted: {date}T11:00\n---\n# {id}\n\n## Done\n- {id}\n"),
        )
        .unwrap();
    };
    let generate = |bullet| {
        install_mock_judge(
            &env.mock_bin,
            "step",
            &format!("cat >/dev/null\nprintf '## Key decisions\\n- {bullet}\\n'"),
        );
        run_rust(
            &env,
            None,
            &["wiki", "--project", "board", "--judge", "step"],
            &[],
        )
    };
    add("first", "2026-01-01");
    assert!(generate("Use Rust [N1]").status.success());
    let path = folder.join("_project.md");
    let original = fs::read_to_string(&path).unwrap() + "manual note\n";
    fs::write(&path, &original).unwrap();
    add("second", "2026-02-01");
    let refused = generate("Use Go [N1]");
    assert!(!refused.status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(folder.join("_project.review.json").exists());

    // A proposal needs a project to approve.
    let no_project = run_rust(&env, None, &["memory", "review", "--approve"], &[]);
    assert_eq!(no_project.status.code(), Some(2));

    // Approving applies the recorded proposal and keeps the manual section.
    let approved = run_rust(
        &env,
        None,
        &["memory", "review", "board", "--approve", "-y"],
        &[],
    );
    assert!(approved.status.success(), "{approved:?}");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("Use Go [[second|N1]]"), "{text}");
    assert!(text.contains("manual note"), "{text}");
    assert!(!folder.join("_project.review.json").exists());
    let history = run_rust(&env, None, &["memory", "history", "board"], &[]);
    assert!(history.status.success());
    assert!(
        String::from_utf8_lossy(&history.stdout).contains("board #2"),
        "{}",
        String::from_utf8_lossy(&history.stdout)
    );

    // With no proposal left, approving says so and changes nothing.
    let again = run_rust(
        &env,
        None,
        &["memory", "review", "board", "--approve", "-y"],
        &[],
    );
    assert!(!again.status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn approving_drops_the_facts_whose_note_is_gone() {
    let env = TestEnv::new("project_approve_delete");
    let folder = env.vault.join("board");
    fs::create_dir_all(&folder).unwrap();
    let add = |id, date| {
        fs::write(
            folder.join(format!("{id}.md")),
            format!("---\ntitle: \"{id}\"\ntool: \"claude\"\nsession: \"{id}\"\nnoted: {date}T11:00\n---\n# {id}\n\n## Done\n- {id}\n"),
        )
        .unwrap();
    };
    let generate = |body| {
        install_mock_judge(
            &env.mock_bin,
            "step",
            &format!("cat >/dev/null\nprintf '%s\\n' '{}'", body),
        );
        run_rust(
            &env,
            None,
            &["wiki", "--project", "board", "--judge", "step"],
            &[],
        )
    };
    add("first", "2026-01-01");
    assert!(generate("## Key decisions\n- Use Rust [N1]").status.success());
    let path = folder.join("_project.md");
    let original = fs::read_to_string(&path).unwrap() + "manual note\n";
    fs::write(&path, &original).unwrap();
    add("second", "2026-02-01");
    // The note behind the old fact is deleted; the page cannot keep that fact.
    fs::remove_file(folder.join("first.md")).unwrap();
    let refused = generate("## Key decisions\n- Use Go [[first|N2]]\n- Still here [N1]");
    assert!(!refused.status.success());
    assert!(folder.join("_project.review.json").exists());

    // Approving keeps what still has its notes and drops what lost them.
    let approved = run_rust(
        &env,
        None,
        &["memory", "review", "board", "--approve", "-y"],
        &[],
    );
    assert!(approved.status.success(), "{approved:?}");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("Still here"), "{text}");
    assert!(!text.contains("Use Go"), "{text}");
    assert!(text.contains("manual note"), "{text}");
    assert!(!folder.join("_project.review.json").exists());
}

#[test]
fn project_review_preserves_page_and_renumbers_evidence() {
    let env = TestEnv::new("project_review");
    let folder = env.vault.join("board");
    fs::create_dir_all(&folder).unwrap();
    let add = |id, date| {
        fs::write(
            folder.join(format!("{id}.md")),
            format!("---\ntitle: \"{id}\"\ntool: \"claude\"\nsession: \"{id}\"\nnoted: {date}T11:00\n---\n# {id}\n\n## Done\n- {id}\n"),
        ).unwrap();
    };
    add("first", "2026-01-01");
    let generate = |bullet| {
        install_mock_judge(
            &env.mock_bin,
            "step",
            &format!("cat >/dev/null\nprintf '## Key decisions\\n- {bullet}\\n'"),
        );
        run_rust(
            &env,
            None,
            &["wiki", "--project", "board", "--judge", "step"],
            &[],
        )
    };
    assert!(generate("Use Rust [N1]").status.success());
    let path = folder.join("_project.md");
    let original = fs::read_to_string(&path).unwrap() + "manual note\n";
    fs::write(&path, &original).unwrap();
    add("second", "2026-02-01");
    let rejected = generate("Use Go [N1]");
    assert!(!rejected.status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let review: Value =
        serde_json::from_slice(&fs::read(folder.join("_project.review.json")).unwrap()).unwrap();
    assert_eq!(review["notes"]["first"], 2);
    assert!(review["previous"]
        .as_str()
        .unwrap()
        .contains("Use Rust [N2]"));
    assert!(review["candidate"]
        .as_str()
        .unwrap()
        .contains("Use Go [N1]"));
    let list = run_rust(&env, None, &["memory", "review"], &[]);
    assert!(list.status.success());
    assert!(String::from_utf8_lossy(&list.stdout).contains("board — lost or changed fact"));
    let detail = run_rust(&env, None, &["memory", "review", "board"], &[]);
    assert!(detail.status.success());
    let output = String::from_utf8_lossy(&detail.stdout);
    for expected in ["Use Rust [N2]", "Use Go [N1]", "[N1] second", "[N2] first"] {
        assert!(output.contains(expected), "{output}");
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let invalid = run_rust(&env, None, &["memory", "review", "../board"], &[]);
    assert_eq!(invalid.status.code(), Some(2));
    let diff = |args: &[&str]| {
        let result = run_rust(&env, None, args, &[]);
        assert!(result.status.success(), "{result:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    assert!(diff(&["memory", "diff"]).contains("No comparable"));
    let rebuilt = run_rust(
        &env,
        None,
        &["wiki", "--project", "board", "--full", "--judge", "step"],
        &[],
    );
    assert!(rebuilt.status.success());
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("Use Go [[second|N1]]"));
    assert!(text.contains("manual note"));

    install_mock_judge(
        &env.mock_bin,
        "step",
        r#"cat >/dev/null
echo 'concurrent edit' >> "$CW_VAULT/board/_project.md"
printf '## Summary\n- Another version [N1]\n'"#,
    );
    let raced = run_rust(
        &env,
        None,
        &["wiki", "--project", "board", "--full", "--judge", "step"],
        &[],
    );
    assert!(!raced.status.success());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        text + "concurrent edit\n"
    );
    let changes = diff(&["memory", "diff", "board"]);
    assert!(changes.contains("board (#1 → #2)"));
    assert!(changes.contains("- [Key decisions] Use Rust [[first]]"));
    assert!(changes.contains("+ [Key decisions] Use Go [[second]]"));
    assert!(!changes.contains("manual note"));
    assert_eq!(changes, diff(&["memory", "diff", "--since", "7d"]));
    let bad = run_rust(&env, None, &["memory", "diff", "--since", "七天"], &[]);
    assert_eq!(bad.status.code(), Some(2));

    install_mock_judge(
        &env.mock_bin,
        "step",
        r#"cat >/dev/null; echo '[{"id":1,"entities":["Go"],"concepts":[]}]'"#,
    );
    diff(&["memory", "ingest", "board", "--judge", "step"]);
    assert!(diff(&["memory", "entities"]).contains("entity · Go"));
    let history = diff(&["memory", "history", "board", "--since", "7d"]);
    assert!(history.starts_with("board #2 "));
    assert!(history.contains("board #1 "));
    fs::create_dir_all(env.vault.join("other")).unwrap();
    let wrong_project = run_rust(&env, None, &["memory", "rollback", "other", "1", "-y"], &[]);
    assert!(!wrong_project.status.success());
    assert!(String::from_utf8_lossy(&wrong_project.stderr).contains("not found for other"));
    let before = fs::read_to_string(&path).unwrap();
    let preview = diff(&["memory", "rollback", "board", "1", "--dry-run"]);
    assert!(preview.contains("+ [Key decisions] Use Rust [[first]]"));
    for args in [
        &["memory", "rollback", "board", "1"][..],
        &["memory", "rollback", "board", "99", "-y"],
        &["memory", "rollback", "board", "1", "-y", "--dry-run"],
    ] {
        assert!(!run_rust(&env, None, args, &[]).status.success());
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    assert_eq!(diff(&["memory", "history", "board"]), history);
    diff(&["memory", "rollback", "board", "1", "-y"]);
    assert!(!diff(&["memory", "entities"]).contains("entity · Go"));
    let restored = fs::read_to_string(&path).unwrap();
    assert!(restored.contains(r#"read: ["second", "first"]"#));
    assert!(restored.contains("Use Rust [[first|N1]]"));
    assert!(restored.contains("manual note\nconcurrent edit"));
    assert!(diff(&["memory", "history"]).starts_with("board #3 "));
    diff(&["memory", "rollback", "board", "1", "-y"]);
    assert!(diff(&["memory", "history"]).starts_with("board #3 "));
    diff(&["memory", "rollback", "board", "2", "-y"]);
    assert!(diff(&["memory", "entities"]).contains("entity · Go"));
    assert!(fs::read_to_string(&path)
        .unwrap()
        .contains("Use Go [[second|N1]]"));
    fs::rename(folder.join("first.md"), folder.join("first.bak")).unwrap();
    let missing = run_rust(&env, None, &["memory", "rollback", "board", "1", "-y"], &[]);
    assert!(!missing.status.success());
    assert!(diff(&["memory", "history"]).starts_with("board #4 "));
}

#[test]
fn knowledge_ingest_merges_projects_and_keeps_evidence() {
    let env = TestEnv::new("knowledge");
    let seed = |project: &str, fact: &str, n: usize| {
        let folder = env.vault.join(project);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("source.md"), "original").unwrap();
        fs::write(folder.join("_project.md"), format!(
            "---\nkind: cw-project\nbuilt: 2026-01-01T12:00\n---\n# {project}\n\n## 现状\n- {fact} [[source|N{n}]]\n\n## 来源 / Notes\n\n{}\nprivate remark\n",
            cw_vault::wiki::OWN_MARKER
        )).unwrap();
    };
    seed("board", "PN7220 已支持 NFC", 1);
    seed("reader", "PN7220 测试通过", 2);
    install_mock_judge(
        &env.mock_bin,
        "step",
        r#"
prompt=$(cat)
case "$prompt" in *"private remark"*) exit 1;; esac
echo '[{"id":1,"entities":["PN7220","PN7220"],"concepts":["NFC"]},{"id":2,"entities":["pn7220"],"concepts":[]}]'
"#,
    );
    let memory = |args: &[&str]| {
        let out = run_rust(&env, None, &[&["memory"][..], args].concat(), &[]);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(memory(&["ingest", "--judge", "step"]).contains("2 classified"));
    assert_eq!(memory(&["entities"]).lines().count(), 1);
    assert!(memory(&["concepts"]).contains("concept · NFC"));
    let result = memory(&["search", "pn7220"]);
    assert!(result.contains("[[board/source|source]]"));
    assert!(result.contains("[[reader/source|source]]"));
    assert!(!result.contains("private remark"));
    let entries = cw_vault::ask::catalog(&env.vault);
    let path = &entries.iter().find(|e| e.kind == "entity").unwrap().path;
    assert!(entries.iter().any(|e| e.kind == "concept"));
    let original = fs::read_to_string(path).unwrap() + "manual annotation\n";
    assert_eq!(original.matches("[[board/source|source]]").count(), 1);
    fs::write(path, &original).unwrap();
    seed("reader", "PN7220 测试通过", 7);
    install_mock_judge(&env.mock_bin, "step", "cat >/dev/null; echo '[]'");
    assert!(memory(&["ingest", "--judge", "step"]).contains("0 classified"));
    let bad = run_rust(
        &env,
        None,
        &["memory", "ingest", "--full", "--judge", "step"],
        &[],
    );
    assert!(!bad.status.success());
    assert_eq!(fs::read_to_string(path).unwrap(), original);
    seed("reader", "USB 调试完成", 3);
    install_mock_judge(
        &env.mock_bin,
        "step",
        r#"cat >/dev/null; echo '[{"id":1,"entities":[],"concepts":["USB"]}]'"#,
    );
    assert!(memory(&["ingest", "reader", "--judge", "step"]).contains("1 classified"));
    let updated = fs::read_to_string(path).unwrap();
    assert!(updated.contains("manual annotation"));
    assert!(!updated.contains("reader/source"));
    assert!(memory(&["search", "USB"]).contains("调试完成"));
    fs::rename(
        env.vault.join("board/source.md"),
        env.vault.join("board/source.bak"),
    )
    .unwrap();
    memory(&["ingest"]);
    assert!(!memory(&["entities"]).contains("PN7220"));
    assert!(fs::read_to_string(path)
        .unwrap()
        .contains("manual annotation"));
}

#[test]
fn graph_expands_shared_evidence_and_bounds_ask() {
    let env = TestEnv::new("memory_graph");
    let seed = |name: &str, body: &str, active: bool| {
        let dir = env.vault.join("_memory/entities");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{name}.md")), format!(
            "---\nkind: cw-entity\ntitle: {name}\nactive: {active}\n---\n# {name}\n{body}\n{}\n- **Manual** · private-{name} [[other/a|a]]\n",
            cw_vault::wiki::OWN_MARKER
        )).unwrap();
    };
    let shared = "- **State** · chip ready [[board/a|a]]";
    seed("PN7220", shared, true);
    seed("Adapter", "- **State** · adapter ready [[board/a|a]]", true);
    seed(
        "NFC",
        &format!("{shared}\n- **Plan** · test [[board/b|b]]"),
        true,
    );
    seed("HAL", "- **State** · HAL ready [[board/b|b]]", true);
    seed("Unrelated", "- **State** · other [[other/a|a]]", true);
    seed("Retired", shared, false);
    let run = |args: &[&str]| {
        let o = run_rust(&env, None, args, &[]);
        assert!(o.status.success(), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    };
    let graph = run(&["memory", "graph", "pn7220", "--depth", "2"]);
    assert_eq!(graph.lines().count(), 4, "{graph}");
    assert!(graph
        .lines()
        .nth(1)
        .unwrap()
        .contains("+1 PN7220 → entity · NFC"));
    assert!(graph.contains("shared facts: 1, notes: 1, via [[board/a]]"));
    assert!(graph.contains("+2 NFC → entity · HAL"));
    assert!(!graph.contains("Unrelated") && !graph.contains("Retired"));
    let limited = run(&["memory", "graph", "PN7220", "--limit", "1"]);
    assert_eq!(limited.lines().count(), 2);
    assert!(limited.contains("NFC"));
    let simple = run(&["memory", "search", "PN7220", "--depth", "0"]);
    assert!(!simple.contains("Adapter"));
    let expanded = run(&["memory", "search", "PN7220"]);
    assert!(expanded.contains("adapter ready"));
    assert!(!expanded.contains("HAL ready"));
    assert!(!expanded.contains("private-"));
    let bad = run_rust(
        &env,
        None,
        &["memory", "graph", "PN7220", "--depth", "3"],
        &[],
    );
    assert_eq!(bad.status.code(), Some(2));

    let entries = cw_vault::ask::catalog(&env.vault);
    let id = |name: &str| entries.iter().position(|e| e.title == name).unwrap() + 1;
    install_mock_judge(
        &env.mock_bin,
        "step",
        &format!(
            r#"
prompt=$(cat)
case "$prompt" in
    *"Pick the pages most likely"*) echo E{} ;;
    *"private-NFC"*|*"private-Adapter"*|*"HAL ready"*) echo 'unexpected evidence' ;;
    *"adapter ready"*) echo 'expanded [E{}]' ;;
    *) echo 'direct only [E{}]' ;;
esac"#,
            id("PN7220"),
            id("Adapter"),
            id("PN7220")
        ),
    );
    let ask = run(&["ask", "PN7220", "--no-save", "--judge", "step"]);
    assert!(
        ask.contains("expanded [E") && ask.contains("Adapter.md"),
        "{ask}"
    );
    let direct = run(&[
        "ask",
        "PN7220",
        "--no-save",
        "--judge",
        "step",
        "--no-graph",
    ]);
    assert!(direct.contains("direct only") && !direct.contains("Adapter.md"));
}

#[test]
fn memory_queue_checkpoints_batches_and_recovers_abandoned_jobs() {
    let env = TestEnv::new("memory_queue");
    let folder = env.vault.join("board");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("source.md"), "evidence").unwrap();
    let bullets = (1..=33)
        .map(|i| format!("- fact {i} [[source|N1]]\n"))
        .collect::<String>();
    fs::write(
        folder.join("_project.md"),
        format!(
            "---\nkind: cw-project\n---\n# board\n## State\n{bullets}\n{}",
            cw_vault::wiki::OWN_MARKER
        ),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = run_rust(&env, None, args, &[]);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let status = || run(&["memory", "queue", "status"]);
    let submit = ["memory", "ingest", "board", "--enqueue", "--judge", "step"];
    assert!(status().contains("No memory jobs"));
    assert_eq!(run(&submit), run(&submit));
    assert_eq!(status().lines().count(), 1);
    assert!(status().contains("#1 queued board 0/2"));
    let labels = (1..=32)
        .map(|id| json!({"id":id,"entities":["Board"],"concepts":[]}))
        .collect::<Vec<_>>();
    install_mock_judge(
        &env.mock_bin,
        "step",
        &format!(
            r#"
prompt=$(cat)
echo call >> "$HOME/calls"
case "$prompt" in
    *"fact 33"*) echo '[]' ;;
    *) echo '{}' ;;
esac"#,
            serde_json::to_string(&labels).unwrap()
        ),
    );
    let failed = run_rust(&env, None, &["memory", "queue", "run"], &[]);
    assert!(!failed.status.success());
    assert!(status().contains("#1 failed board 1/2"));
    assert!(status().contains("batch 2"));
    assert!(!env.vault.join("_memory/labels.json").exists());
    let calls = || {
        fs::read_to_string(env.home.join("calls"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(calls(), 2);
    install_mock_judge(
        &env.mock_bin,
        "step",
        r#"
cat >/dev/null
echo call >> "$HOME/calls"
echo '[{"id":1,"entities":["Reader"],"concepts":[]}]'
"#,
    );
    run(&["memory", "queue", "retry", "1"]);
    assert_eq!(calls(), 3);
    assert!(status().contains("#1 done board 2/2 batches · attempts 2"));
    let entities = run(&["memory", "entities"]);
    assert!(entities.contains("Board") && entities.contains("Reader"));
    assert!(
        !run_rust(&env, None, &["memory", "queue", "retry", "1"], &[])
            .status
            .success()
    );
    // Simulate process death after claim. The worker lock must protect a live owner.
    run(&submit);
    let root = env.vault.join("_memory");
    let db = rusqlite::Connection::open(root.join("queue.sqlite3")).unwrap();
    db.execute("UPDATE jobs SET state='running', attempts=1 WHERE id=2", [])
        .unwrap();
    let lock = OpenOptions::new()
        .write(true)
        .open(root.join(".worker.lock"))
        .unwrap();
    lock.lock().unwrap();
    assert!(status().contains("#2 running"));
    assert!(!run_rust(&env, None, &["memory", "queue", "run"], &[])
        .status
        .success());
    drop(lock);
    assert!(status().contains("#2 interrupted"));
    run(&["memory", "queue", "run"]);
    assert!(status().contains("#2 done board 0/0 batches · attempts 2"));
    assert_eq!(calls(), 3);
}

#[test]
fn memory_queue_skips_obsolete_inputs_and_retries_transient_failures() {
    let env = TestEnv::new("memory_retry");
    let folder = env.vault.join("board");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("source.md"), "evidence").unwrap();
    let seed = |text: &str| {
        fs::write(
            folder.join("_project.md"),
            format!(
                "---\nkind: cw-project\n---\n# board\n## State\n- {text} [[source|N1]]\n{}",
                cw_vault::wiki::OWN_MARKER
            ),
        )
        .unwrap()
    };
    seed("old");
    let run = |args: &[&str]| {
        let out = run_rust(&env, None, args, &[]);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    run(&["memory", "ingest", "--enqueue", "--judge", "step"]);
    seed("new");
    install_mock_judge(
        &env.mock_bin,
        "step",
        r#"
cat >/dev/null
if test -f "$HOME/attempt"; then
  echo '[{"id":1,"entities":[],"concepts":["Recovery"]}]'
else
  echo first > "$HOME/attempt"
  echo '[]'
fi
"#,
    );
    run(&["memory", "queue", "run"]);
    assert!(!env.home.join("attempt").exists());
    run(&["memory", "ingest", "--judge", "step", "--retries", "1"]);
    assert!(run(&["memory", "concepts"]).contains("Recovery"));
    assert!(run(&["memory", "queue"]).contains("#2 done"));
    assert!(
        !run_rust(&env, None, &["memory", "ingest", "--retries", "4"], &[])
            .status
            .success()
    );
}

#[test]
fn hybrid_search_caches_vectors_and_falls_back_to_fts() {
    use std::io::{BufRead, BufReader};
    use std::sync::Mutex;
    let env = TestEnv::new("hybrid");
    let dir = env.vault.join("_memory/entities");
    fs::create_dir_all(&dir).unwrap();
    let page = |name: &str, text: &str| {
        fs::write(dir.join(format!("{name}.md")),format!(
            "---\nkind: cw-entity\ntitle: {name}\nactive: true\n---\n# {name}\n- **State** · {text} [[project/{name}|{name}]]\n{}\n- private text\n",cw_vault::wiki::OWN_MARKER)).unwrap();
    };
    page("Board", "无线设备支持刷卡");
    page("Other", "磁盘容量增加");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/embeddings", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let log = calls.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let quit = stop.clone();
    let server = thread::spawn(move || {
        while !quit.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut r = BufReader::new(&stream);
            let mut len = 0;
            let mut auth = false;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") {
                    len = n.trim().parse().unwrap();
                }
                if line.trim() == "Authorization: Bearer test-key" {
                    auth = true;
                }
            }
            assert!(auth);
            let mut raw = vec![0u8; len];
            r.read_exact(&mut raw).unwrap();
            let msg: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(msg["model"], "mock");
            let inputs = msg["input"].as_array().unwrap();
            assert!(!msg.to_string().contains("private text"));
            log.lock().unwrap().push(inputs.len());
            let rows = inputs
                .iter()
                .enumerate()
                .rev()
                .map(|(index, s)| {
                    let v = if s.as_str().unwrap().contains("Other") {
                        [0, 1]
                    } else {
                        [1, 0]
                    };
                    json!({"index":index,"embedding":v})
                })
                .collect::<Vec<_>>();
            let body = json!({"data":rows}).to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let invoke = |args: &[&str], model: &str| {
        let out = run_rust(
            &env,
            None,
            args,
            &[
                ("CW_EMBEDDING_URL", &url),
                ("CW_EMBEDDING_MODEL", model),
                ("CW_EMBEDDING_API_KEY", "test-key"),
            ],
        );
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let run = |args: &[&str]| invoke(args, "mock");
    let query = ["memory", "search", "contactless"];
    assert!(run(&query).contains("No matching"));
    assert!(run(&["memory", "embed"]).contains("2 embedded"));
    assert!(run(&["memory", "embed"]).contains("2 cached"));
    let semantic = run(&query);
    assert!(
        semantic.contains("Board")
            && semantic.contains("cosine 1.000")
            && !semantic.contains("Other"),
        "{semantic}"
    );
    assert!(invoke(&query, "different").contains("No matching"));
    assert!(run(&["memory", "search", "contactless", "--no-embedding"]).contains("No matching"));
    let lexical = run(&["memory", "search", "刷卡 无线", "--no-embedding"]);
    assert!(
        lexical.contains("Board") && lexical.contains("FTS"),
        "{lexical}"
    );
    assert!(!run(&["memory", "search", "private", "--no-embedding"]).contains("Board"));
    let both = run(&["memory", "search", "磁盘 刷卡"]);
    assert!(both.lines().next().unwrap().contains("Board") && both.contains("FTS, cosine"));
    install_mock_judge(
        &env.mock_bin,
        "step",
        r#"
prompt=$(cat)
case "$prompt" in
  *"Pick the pages most likely"*) printf '%s\n' "$prompt" | sed -n 's/^\[\(E[0-9]*\)\].*/\1/p' | head -1 ;;
  *"无线设备"*) echo 'selected Board' ;;
  *) echo 'selected Other' ;;
esac"#,
    );
    let answer = run(&["ask", "contactless", "--no-save", "--judge", "step"]);
    assert!(answer.contains("selected Board"), "{answer}");
    run(&[
        "ask",
        "contactless",
        "--no-save",
        "--judge",
        "step",
        "--no-embedding",
    ]);
    assert_eq!(calls.lock().unwrap().len(), 4);
    page("Board", "无线设备已更新");
    assert!(!run(&query).contains("Board"));
    assert!(run(&["memory", "embed"]).contains("1 embedded"));
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
    assert_eq!(*calls.lock().unwrap(), vec![2, 1, 1, 1, 1, 1]);
    assert!(run(&["memory", "search", "无线 更新"]).contains("Board"));
}
