use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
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
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cw_stage4a_{tag}_{nanos}"));
        let _ = fs::remove_dir_all(&root);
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
        let _ = fs::remove_dir_all(&self.root);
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
        .env("CW_PY_BIN", "/nonexistent/python")
        .env("TZ", "UTC")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("CROSSWEAVE_EXTRA_HOMES")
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

fn run_python(
    env: &TestEnv,
    cwd: Option<&Path>,
    args: &[&str],
    extra_envs: &[(&str, &str)],
) -> Output {
    let bin_cw = repo_root().join("bin").join("cw");
    let src_dir = repo_root().join("src");
    let mut cmd = Command::new("python3");
    cmd.arg(bin_cw)
        .args(args)
        .current_dir(cwd.unwrap_or(&env.work))
        .env("HOME", &env.home)
        .env("CW_VAULT", &env.vault)
        .env("PYTHONPATH", src_dir)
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

fn install_mock_judge(dir: &Path, name: &str, py_body: &str) {
    let path = dir.join(name);
    let script = format!("#!/usr/bin/env python3\n{py_body}\n");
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
        let p = run_python(&env, None, args, &[]);
        assert_exact_parity(label, &r, &p);
    }
}

#[test]
fn stage4a_note_one_and_row_syntax_and_own_notes_parity() {
    let r_env = TestEnv::new("note_rust");
    let p_env = TestEnv::new("note_py");

    let judge_script = r###"
import sys
_ = sys.stdin.read()
print("## 做了什么\n- 修好了 USB 枚举\n\n## 为什么\n- 握手超时\n\n## 还剩什么\n- 回归测试")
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
        run_python(&p_env, None, &["sessions"], &[]).status.code(),
        Some(0)
    );

    let r_out = run_rust(&r_env, None, &["1", "note"], &[]);
    let p_out = run_python(&p_env, None, &["1", "note"], &[]);
    assert_exact_parity("1 note", &r_out, &p_out);

    let r_notes: Vec<_> = fs::read_dir(r_env.vault.join("board"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let p_notes: Vec<_> = fs::read_dir(p_env.vault.join("board"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut r_sorted = r_notes.clone();
    let mut p_sorted = p_notes.clone();
    r_sorted.sort();
    p_sorted.sort();
    assert_eq!(r_sorted, p_sorted);

    // Append handwritten notes under OWN_MARKER, then re-note and verify preservation
    let note_name = r_sorted.iter().find(|n| *n != "_index.md").unwrap();
    for env in [&r_env, &p_env] {
        let p = env.vault.join("board").join(note_name);
        let mut s = fs::read_to_string(&p).unwrap();
        s.push_str("- 手工补充条目\n");
        fs::write(&p, s).unwrap();
    }
    let r2 = run_rust(&r_env, None, &["note", "1"], &[]);
    let p2 = run_python(&p_env, None, &["note", "1"], &[]);
    assert_exact_parity("re-note 1", &r2, &p2);

    let r_root_s = r_env.root.to_string_lossy().into_owned();
    let p_root_s = p_env.root.to_string_lossy().into_owned();
    let r_note_txt = normalize_timestamps(
        &fs::read_to_string(r_env.vault.join("board").join(note_name)).unwrap(),
    )
    .replace(&r_root_s, "<ROOT>");
    let p_note_txt = normalize_timestamps(
        &fs::read_to_string(p_env.vault.join("board").join(note_name)).unwrap(),
    )
    .replace(&p_root_s, "<ROOT>");
    assert_eq!(r_note_txt, p_note_txt);
    assert!(r_note_txt.contains("- 手工补充条目"));

    let r_idx = normalize_timestamps(
        &fs::read_to_string(r_env.vault.join("board").join("_index.md")).unwrap(),
    );
    let p_idx = normalize_timestamps(
        &fs::read_to_string(p_env.vault.join("board").join("_index.md")).unwrap(),
    );
    assert_eq!(r_idx, p_idx);

    assert_eq!(
        fs::read_to_string(r_env.vault.join("_schema.md")).unwrap(),
        fs::read_to_string(p_env.vault.join("_schema.md")).unwrap()
    );
    let r_log = normalize_timestamps(&fs::read_to_string(r_env.vault.join("_log.md")).unwrap());
    let p_log = normalize_timestamps(&fs::read_to_string(p_env.vault.join("_log.md")).unwrap());
    assert_eq!(r_log, p_log);

    // cw note --index parity
    let r_idx_cmd = run_rust(&r_env, None, &["note", "--index"], &[]);
    let p_idx_cmd = run_python(&p_env, None, &["note", "--index"], &[]);
    assert_exact_parity("note --index", &r_idx_cmd, &p_idx_cmd);
}

#[test]
fn stage4a_sort_home_and_note_all_parity() {
    let r_env = TestEnv::new("sort_rust");
    let p_env = TestEnv::new("sort_py");

    let judge_script = r###"
import sys
prompt = sys.stdin.read()
if "Sort each into the project" in prompt:
    print("H1 -> tessmartupdater\nH2 -> new: Rock 5B\nH3 -> keep")
else:
    print("## Done\n- auto noted\n\n## Why\n- clean\n\n## Open\n- none")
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
    let p_dry = run_python(&p_env, None, &["note", "--sort-home", "--dry-run"], &[]);
    assert_exact_parity("sort-home dry-run", &r_dry, &p_dry);

    let r_run = run_rust(&r_env, None, &["note", "--sort-home", "-y"], &[]);
    let p_run = run_python(&p_env, None, &["note", "--sort-home", "-y"], &[]);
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
    let p_kept = fs::read_to_string(p_env.vault.join("_home").join("2026-11-03 n3.md")).unwrap();
    assert_eq!(r_kept, p_kept);

    let r_all = run_rust(
        &r_env,
        None,
        &["note", "--all", "--since", "30d", "-y"],
        &[],
    );
    let p_all = run_python(
        &p_env,
        None,
        &["note", "--all", "--since", "30d", "-y"],
        &[],
    );
    assert_exact_parity("note --all -y", &r_all, &p_all);
}

#[test]
fn stage4a_context_and_llm_wiki_mock_http_parity() {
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
    let p_plain = run_python(&env, None, &["context"], &[]);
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
    let p_fb = run_python(
        &env,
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
    let r_api = run_rust(
        &env,
        None,
        &["context"],
        &[("CW_LLM_WIKI", &llm_str), ("CW_LLM_WIKI_API", &api_url)],
    );
    let p_api = run_python(
        &env,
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
    let r_env = TestEnv::new("wiki_rust");
    let p_env = TestEnv::new("wiki_py");

    let judge_script = r###"
import sys
prompt = sys.stdin.read()
if "Propose the distinct topics" in prompt:
    print("1. SCA -- 软件组成")
elif "Write the knowledge-base page about this topic" in prompt:
    if "Topic: SCA" in prompt:
        print("## 概要\n- 见 SBOM 与 `grype sbom:<SBOM>` [S1]")
    else:
        print("## 概要\n- 用 Dependency-Track 做 SBOM [S1]")
elif "Write the project's overview page" in prompt:
    print("## 概要\n- board 是 USB 灯条固件。[N1]\n\n## 现状\n- 枚举已修好。[N1][N2]")
elif "Update the page so it reflects them" in prompt:
    print("## 概要\n- board 是 USB 灯条固件。[N2]\n\n## 现状\n- 回归已通过。[N1][N3]")
elif "check" in prompt.lower() and "## 矛盾" in prompt:
    print("## 矛盾\n- 无\n\n## 可能已过时\n- 旧问题已关闭。[N1]\n\n## 缺口\n- 无")
elif "Pick the pages most likely to answer" in prompt:
    print("E1")
elif "Answer the question from these pages" in prompt:
    print("用 Dependency-Track 做 SBOM。[E1]")
else:
    print("## Done\n- ok")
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
        &run_python(&p_env, None, &["wiki"], &[]),
    );

    // cw wiki SBOM -> SCA (crosslink + related) -> discover
    assert_exact_parity(
        "wiki SBOM",
        &run_rust(&r_env, None, &["wiki", "SBOM"], &[]),
        &run_python(&p_env, None, &["wiki", "SBOM"], &[]),
    );
    assert_exact_parity(
        "wiki SCA",
        &run_rust(&r_env, None, &["wiki", "SCA"], &[]),
        &run_python(&p_env, None, &["wiki", "SCA"], &[]),
    );
    let r_sca = normalize_timestamps(
        &fs::read_to_string(r_env.vault.join("_wiki").join("SCA.md")).unwrap(),
    );
    let p_sca = normalize_timestamps(
        &fs::read_to_string(p_env.vault.join("_wiki").join("SCA.md")).unwrap(),
    );
    assert_eq!(r_sca, p_sca);
    assert!(r_sca.contains("[[SBOM]]"));
    assert!(r_sca.contains("`grype sbom:<SBOM>`"));

    assert_exact_parity(
        "wiki list",
        &run_rust(&r_env, None, &["wiki"], &[]),
        &run_python(&p_env, None, &["wiki"], &[]),
    );

    assert_exact_parity(
        "wiki --discover --dry-run",
        &run_rust(&r_env, None, &["wiki", "--discover", "--dry-run"], &[]),
        &run_python(&p_env, None, &["wiki", "--discover", "--dry-run"], &[]),
    );

    // Age SBOM.md built time so --stale & --rebuild detect it
    for env in [&r_env, &p_env] {
        let sbom = env.vault.join("_wiki").join("SBOM.md");
        let txt = fs::read_to_string(&sbom).unwrap();
        let line = txt.lines().find(|l| l.starts_with("built: ")).unwrap();
        let aged = txt.replacen(line, "built: 2020-01-01T00:00", 1);
        fs::write(&sbom, aged).unwrap();
    }
    assert_exact_parity(
        "wiki --stale",
        &run_rust(&r_env, None, &["wiki", "--stale"], &[]),
        &run_python(&p_env, None, &["wiki", "--stale"], &[]),
    );
    assert_exact_parity(
        "wiki --rebuild -y",
        &run_rust(&r_env, None, &["wiki", "--rebuild", "-y"], &[]),
        &run_python(&p_env, None, &["wiki", "--rebuild", "-y"], &[]),
    );

    // cw wiki --project, --projects, --lint
    assert_exact_parity(
        "wiki --project",
        &run_rust(&r_env, None, &["wiki", "--project"], &[]),
        &run_python(&p_env, None, &["wiki", "--project"], &[]),
    );
    assert_exact_parity(
        "wiki --projects -y (current)",
        &run_rust(&r_env, None, &["wiki", "--projects", "-y"], &[]),
        &run_python(&p_env, None, &["wiki", "--projects", "-y"], &[]),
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
        &run_python(&p_env, None, &["wiki", "--project", "board"], &[]),
    );
    let r_proj = normalize_timestamps(
        &fs::read_to_string(r_env.vault.join("board").join("_project.md")).unwrap(),
    );
    let p_proj = normalize_timestamps(
        &fs::read_to_string(p_env.vault.join("board").join("_project.md")).unwrap(),
    );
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
    let p_lint = run_python(
        &p_env,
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
    let p_lint_txt =
        normalize_timestamps(&fs::read_to_string(p_env.vault.join("_lint.md")).unwrap())
            .replace(&p_llm, "<LLM_WIKI>");
    assert_eq!(r_lint_txt, p_lint_txt);

    // cw ask --save
    let r_ask = run_rust(&r_env, None, &["ask", "SBOM 怎么做？", "--save"], &[]);
    let p_ask = run_python(&p_env, None, &["ask", "SBOM 怎么做？", "--save"], &[]);
    assert_exact_parity("ask --save", &r_ask, &p_ask);
}
