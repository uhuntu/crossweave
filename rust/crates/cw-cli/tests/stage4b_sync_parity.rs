use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    wiki: PathBuf,
    machines: PathBuf,
    mock_bin: PathBuf,
    work: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cw_stage4b_{tag}_{nanos}"));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let vault = root.join("vault");
        let wiki = root.join("llm_wiki");
        let machines = root.join("machines");
        let mock_bin = root.join("mock_bin");
        let work = root.join("board");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&vault).unwrap();
        fs::create_dir_all(wiki.join("wiki")).unwrap();
        fs::create_dir_all(wiki.join("raw").join("sources")).unwrap();
        fs::create_dir_all(&mock_bin).unwrap();
        fs::create_dir_all(&work).unwrap();
        Self {
            root,
            home,
            vault,
            wiki,
            machines,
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
        .env_remove("CROSSWEAVE_MACHINES_DIR")
        .env_remove("CROSSWEAVE_MACHINE_NAME")
        .env_remove("CW_LLM_WIKI")
        .env_remove("CW_LLM_WIKI_API")
        .env_remove("CW_LLM_WIKI_EXPORT")
        .env_remove("CW_AUTO_CHILD")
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
    let mut cmd = Command::new("python3");
    cmd.args([repo_root().join("bin").join("cw").to_str().unwrap()])
        .args(args)
        .current_dir(cwd.unwrap_or(&env.work))
        .env("HOME", &env.home)
        .env("CW_VAULT", &env.vault)
        .env("PATH", path_with_mock(&env.mock_bin))
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("CW_AUTO", "off")
        .env("CW_CONTEXT", "off")
        .env("TZ", "UTC")
        .env("PYTHONPATH", repo_root().join("src"))
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("CROSSWEAVE_EXTRA_HOMES")
        .env_remove("CROSSWEAVE_MACHINES_DIR")
        .env_remove("CROSSWEAVE_MACHINE_NAME")
        .env_remove("CW_LLM_WIKI")
        .env_remove("CW_LLM_WIKI_API")
        .env_remove("CW_LLM_WIKI_EXPORT")
        .env_remove("CW_AUTO_CHILD")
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

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn install_executable(dir: &Path, name: &str, script: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, script).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

fn write_claude_session(
    home: &Path,
    proj_slug: &str,
    sid: &str,
    cwd: &Path,
    turns: &[(&str, &str)],
) {
    write_claude_session_aged(home, proj_slug, sid, cwd, turns, 7200);
}

fn write_claude_session_aged(
    home: &Path,
    proj_slug: &str,
    sid: &str,
    cwd: &Path,
    turns: &[(&str, &str)],
    age_secs: u64,
) {
    let dir = home.join(".claude").join("projects").join(proj_slug);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{sid}.jsonl"));
    let mut fh = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(file)
        .unwrap();
    let base_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .saturating_sub(7200);
    for (idx, (user_msg, asst_msg)) in turns.iter().enumerate() {
        let sec = base_secs + (idx as u64) * 30;
        let ts = format!("2026-09-27T10:{:02}:{:02}Z", (sec / 60) % 60, sec % 60);
        let u = json!({
            "type": "user",
            "sessionId": sid,
            "cwd": cwd.to_string_lossy(),
            "timestamp": ts,
            "message": {"role": "user", "content": user_msg},
        });
        let a = json!({
            "type": "assistant",
            "sessionId": sid,
            "cwd": cwd.to_string_lossy(),
            "timestamp": ts,
            "message": {"role": "assistant", "content": [{"type": "text", "text": asst_msg}]},
        });
        writeln!(fh, "{u}").unwrap();
        writeln!(fh, "{a}").unwrap();
    }
    fh.flush().unwrap();
    fh.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
        .unwrap();
}

type MockServer = (
    String,
    Arc<Mutex<Vec<String>>>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
);

fn start_mock_wiki_server(projects: Vec<(String, PathBuf)>) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let req_log = Arc::clone(&requests);

    let proj_list: Vec<Value> = projects
        .into_iter()
        .map(|(id, path)| json!({"id": id, "path": path.to_string_lossy()}))
        .collect();

    let handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let first_line = raw.lines().next().unwrap_or("").to_string();
                    req_log.lock().unwrap().push(first_line.clone());

                    let (status, body) = if first_line.starts_with("GET /api/v1/projects ") {
                        (
                            "200 OK",
                            json!({"ok": true, "projects": proj_list}).to_string(),
                        )
                    } else if first_line.starts_with("POST /api/v1/projects/")
                        && first_line.contains("/sources/rescan")
                    {
                        ("202 Accepted", r#"{"ok":true,"queued":true}"#.to_string())
                    } else if first_line.starts_with("POST /api/v1/projects/")
                        && first_line.contains("/search")
                    {
                        (
                            "200 OK",
                            json!({"ok": true, "results": [
                                {"path": "wiki/entities/board.md", "title": "Board", "content": "# Board\n\nHardware SPI flashing notes."}
                            ]}).to_string(),
                        )
                    } else {
                        ("404 Not Found", r#"{"ok":false}"#.to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{addr}"), requests, stop, handle)
}

#[test]
fn stage4b_export_single_all_history_rescan_and_errors_parity() {
    let py_env = TestEnv::new("exp_py");
    let rs_env = TestEnv::new("exp_rs");

    for e in [&py_env, &rs_env] {
        install_executable(
            &e.mock_bin,
            "claude",
            "#!/usr/bin/env python3\nimport sys\nprint('# Outcome\\nFixed SPI clock drift\\n\\n## Open\\n- Verify DMA timing\\n')\n",
        );
    }

    let sid1 = "11111111-1111-4111-8111-111111111111";
    let sid2 = "22222222-2222-4222-8222-222222222222";
    for e in [&py_env, &rs_env] {
        write_claude_session(
            &e.home,
            "-proj-board",
            sid1,
            &e.work,
            &[
                ("Inspect SPI clock drift", "Found divider mismatch."),
                ("Fix SPI clock", "Updated clock register."),
                ("Run bench test", "All SPI frames clean."),
            ],
        );
        write_claude_session(
            &e.home,
            "-proj-board",
            sid2,
            &e.work,
            &[(
                &format!("Continue the work from this claude session ({sid1})"),
                "Verified follow-up on SPI board.",
            )],
        );
    }

    // 1. Error parity when --llm-wiki is omitted or invalid
    let p_err = run_python(&py_env, None, &["export", "claude", sid1], &[]);
    let r_err = run_rust(&rs_env, None, &["export", "claude", sid1], &[]);
    assert_eq!(p_err.status.code(), r_err.status.code());
    assert_eq!(p_err.status.code(), Some(2));

    // 2. Dry-run export --all parity (with transcript content)
    let p_dry = run_python(
        &py_env,
        None,
        &[
            "export",
            "--all",
            "--content",
            "transcript",
            "--dry-run",
            "--llm-wiki",
            py_env.wiki.to_str().unwrap(),
        ],
        &[],
    );
    let r_dry = run_rust(
        &rs_env,
        None,
        &[
            "export",
            "--all",
            "--content",
            "transcript",
            "--dry-run",
            "--llm-wiki",
            rs_env.wiki.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(p_dry.status.code(), r_dry.status.code());
    assert_eq!(r_dry.status.code(), Some(0));
    let r_dry_out = stdout_str(&r_dry);
    let p_dry_out = stdout_str(&p_dry);
    assert_eq!(p_dry_out, r_dry_out);
    assert!(r_dry_out.contains("topic"));
    assert!(r_dry_out.contains("2 sessions"));

    // 3. Single topic export via `cw sessions` -> row 1 -> `cw export 1 --content transcript`
    assert!(run_python(&py_env, None, &["sessions"], &[])
        .status
        .success());
    assert!(run_rust(&rs_env, None, &["sessions"], &[]).status.success());

    let (wiki_url, reqs, stop, handle) = start_mock_wiki_server(vec![
        ("proj-py".to_string(), py_env.wiki.clone()),
        ("proj-rs".to_string(), rs_env.wiki.clone()),
    ]);
    let p_exp1 = run_python(
        &py_env,
        None,
        &[
            "export",
            "1",
            "--content",
            "transcript",
            "--llm-wiki",
            py_env.wiki.to_str().unwrap(),
            "--rescan",
            "--api-url",
            &wiki_url,
        ],
        &[],
    );
    let r_exp1 = run_rust(
        &rs_env,
        None,
        &[
            "export",
            "1",
            "--content",
            "transcript",
            "--llm-wiki",
            rs_env.wiki.to_str().unwrap(),
            "--rescan",
            "--api-url",
            &wiki_url,
        ],
        &[],
    );
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    assert_eq!(
        p_exp1.status.code(),
        r_exp1.status.code(),
        "p_err={} r_err={}",
        stderr_str(&p_exp1),
        stderr_str(&r_exp1)
    );
    assert_eq!(
        r_exp1.status.code(),
        Some(0),
        "p_out={} p_err={} r_out={} r_err={}",
        stdout_str(&p_exp1),
        stderr_str(&p_exp1),
        stdout_str(&r_exp1),
        stderr_str(&r_exp1)
    );
    let logged = reqs.lock().unwrap();
    assert!(
        logged
            .iter()
            .filter(|l| l.starts_with("POST /api/v1/projects/") && l.contains("/sources/rescan"))
            .count()
            >= 2,
        "expected both python and rust to hit POST /api/v1/projects/*/sources/rescan: {:?}",
        *logged
    );

    // Exported snapshot exists in both raw dirs
    let rs_topic_snap = rs_env.wiki.join("raw").join("sources").join("crossweave");
    assert!(rs_topic_snap.exists());

    // 4. Re-export unchanged -> skipped ("unchanged")
    let r_exp2 = run_rust(
        &rs_env,
        None,
        &[
            "export",
            "1",
            "--content",
            "transcript",
            "--llm-wiki",
            rs_env.wiki.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(r_exp2.status.code(), Some(0));
    assert!(stdout_str(&r_exp2).contains("unchanged"));

    // 5. Foreign file protection & symlink refusal
    let foreign_dir = rs_env
        .wiki
        .join("raw")
        .join("sources")
        .join("crossweave")
        .join("topic")
        .join(format!("claude-{sid1}"));
    fs::create_dir_all(&foreign_dir).unwrap();
    let foreign_file = foreign_dir.join("topic.md");
    fs::write(&foreign_file, "# user hand-written note\n").unwrap();
    let r_foreign = run_rust(
        &rs_env,
        None,
        &[
            "export",
            "claude",
            sid1,
            "--content",
            "transcript",
            "--llm-wiki",
            rs_env.wiki.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(r_foreign.status.code(), Some(1));
    assert!(stderr_str(&r_foreign).contains("is not a crossweave export"));
    let _ = fs::remove_file(&foreign_file);
    let outside = rs_env.root.join("outside.txt");
    fs::write(&outside, "secret\n").unwrap();
    symlink(&outside, &foreign_file).unwrap();
    let r_sym = run_rust(
        &rs_env,
        None,
        &[
            "export",
            "claude",
            sid1,
            "--content",
            "transcript",
            "--llm-wiki",
            rs_env.wiki.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(r_sym.status.code(), Some(1));
    assert!(stderr_str(&r_sym).contains("symlink"));
    let _ = fs::remove_file(&foreign_file);

    // 6. Notes content export with mock judge writes note snapshot & archives revision on change
    let r_notes_all = run_rust(
        &rs_env,
        None,
        &[
            "export",
            "--all",
            "--content",
            "notes",
            "--judge",
            "claude",
            "-y",
            "--llm-wiki",
            rs_env.wiki.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(r_notes_all.status.code(), Some(0));
    assert!(stdout_str(&r_notes_all).contains("exported:"));
}

#[test]
fn stage4b_autoexport_triggers_spawns_and_throttles() {
    let env = TestEnv::new("autoexp");
    let sid = "33333333-3333-4333-8333-333333333333";
    write_claude_session(
        &env.home,
        "-proj-auto",
        sid,
        &env.work,
        &[
            ("First turn", "Ans 1"),
            ("Second turn", "Ans 2"),
            ("Third turn", "Ans 3"),
        ],
    );

    // 1. Invalid CW_AUTO value reports diagnostic cleanly
    let bad = run_rust(&env, None, &["sessions"], &[("CW_AUTO", "bogus")]);
    assert_eq!(bad.status.code(), Some(0));
    assert!(stderr_str(&bad).contains("is not a span like 12h or 1d; the daily upkeep is off"));

    // 2. Unset CW_AUTO with CW_LLM_WIKI set triggers native `__autoexport` child
    // Make claude fail quickly or succeed cleanly in mock_bin
    install_executable(
        &env.mock_bin,
        "claude",
        "#!/usr/bin/env python3\nimport sys\nprint('# Outcome\\nAuto note done\\n')\n",
    );
    let trig = run_rust(
        &env,
        None,
        &["sessions"],
        &[
            ("CW_AUTO", "__UNSET__"),
            ("CW_LLM_WIKI", env.wiki.to_str().unwrap()),
        ],
    );
    assert_eq!(trig.status.code(), Some(0));
    assert!(
        stderr_str(&trig).contains("cw: daily upkeep in the background"),
        "stderr was: {}",
        stderr_str(&trig)
    );

    // Poll until background child finishes writing daily.json (`finished > 0`)
    let daily_json = env
        .home
        .join(".cache")
        .join("crossweave")
        .join("daily.json");
    let mut finished = false;
    for _ in 0..80 {
        if let Ok(raw) = fs::read_to_string(&daily_json) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if val
                    .get("daily")
                    .and_then(|d| d.get("finished"))
                    .and_then(|f| f.as_f64())
                    .is_some_and(|f| f > 0.0)
                {
                    finished = true;
                    break;
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        finished,
        "background __autoexport child never wrote finished timestamp"
    );
    let log_file = env.home.join(".cache").join("crossweave").join("daily.log");
    assert!(log_file.is_file());
    let log_text = fs::read_to_string(&log_file).unwrap();
    assert!(log_text.contains("cw daily upkeep"));

    // 3. Subsequent `cw sessions` does NOT re-trigger within interval
    let second = run_rust(
        &env,
        None,
        &["sessions"],
        &[
            ("CW_AUTO", "__UNSET__"),
            ("CW_LLM_WIKI", env.wiki.to_str().unwrap()),
        ],
    );
    assert_eq!(second.status.code(), Some(0));
    assert!(!stderr_str(&second).contains("cw: daily upkeep in the background"));
}

#[test]
fn stage4b_machines_publish_merge_ssh_and_remote_resume_parity() {
    let py_env = TestEnv::new("mach_py");
    let rs_env = TestEnv::new("mach_rs");

    let sid_local = "44444444-4444-4444-8444-444444444444";
    let sid_mirror = "55555555-5555-4555-8555-555555555555";
    let sid_remote = "66666666-6666-4666-8666-666666666666";

    for e in [&py_env, &rs_env] {
        fs::create_dir_all(&e.machines).unwrap();
        write_claude_session(
            &e.home,
            "-proj-local",
            sid_local,
            &e.work,
            &[("Local fix bug", "Fixed it")],
        );
        write_claude_session_aged(
            &e.home,
            "-proj-local",
            sid_mirror,
            &e.work,
            &[("Mirrored topic", "Done")],
            3600,
        );

        // Foreign sync-dir index with one mirrored row and one remote-only row
        let now_iso = "2026-12-06T03:00:00+00:00";
        // Use a very recent generated_at via current wall clock so it's never stale
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let _ = now_iso;
        // Write via foreign json using future-proof timestamp or exact python helper:
        // Wait — 2099 is in the future so age = now - generated < 0 <= STALE_MACHINE_SECONDS!
        // Even better, format exact current UTC epoch with Python-compatible timestamp or 2026-12-06 if near now.
        // Using exact current epoch formatted by python is trivial, or 2099-01-01T00:00:00Z!
        let _ = secs;
        let fresh_ts = "2099-01-01T00:00:00+00:00";
        let kestrel = json!({
            "schema": 1,
            "machine": "kestrel",
            "machine_id": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "generated_at": fresh_ts,
            "cw_version": "0.4.0",
            "sessions": [
                {"tool": "claude", "id": sid_mirror, "title": "Mirrored topic", "cwd": "/remote/w", "ts": 100},
                {"tool": "codex", "id": sid_remote, "title": "Remote kernel tweak", "cwd": "/remote/w", "ts": 200},
            ]
        });
        fs::write(
            e.machines.join("kestrel.json"),
            serde_json::to_string(&kestrel).unwrap(),
        )
        .unwrap();

        // Also write a stale index and bad-schema index to test filtering parity
        let stale = json!({
            "schema": 1,
            "machine": "ghost",
            "machine_id": "cccccccccccccccccccccccccccccccc",
            "generated_at": "2020-01-01T00:00:00+00:00",
            "cw_version": "0.1.0",
            "sessions": []
        });
        fs::write(
            e.machines.join("ghost.json"),
            serde_json::to_string(&stale).unwrap(),
        )
        .unwrap();
        fs::write(
            e.machines.join("badschema.json"),
            r#"{"schema": 99, "machine": "old"}"#,
        )
        .unwrap();
    }

    // 1. cw machines --json output schema matches Python
    let p_json = run_python(
        &py_env,
        None,
        &["machines", "--json"],
        &[("CROSSWEAVE_MACHINE_NAME", "workstation")],
    );
    let r_json = run_rust(
        &rs_env,
        None,
        &["machines", "--json"],
        &[("CROSSWEAVE_MACHINE_NAME", "workstation")],
    );
    assert_eq!(p_json.status.code(), Some(0));
    assert_eq!(r_json.status.code(), Some(0));
    let pv: Value = serde_json::from_str(&stdout_str(&p_json)).unwrap();
    let rv: Value = serde_json::from_str(&stdout_str(&r_json)).unwrap();
    assert_eq!(pv["schema"], json!(1));
    assert_eq!(rv["schema"], json!(1));
    assert_eq!(pv["machine"], rv["machine"]);
    let norm = |arr: &Value, root: &Path| -> Vec<Value> {
        arr.as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let mut obj = row.as_object().unwrap().clone();
                if let Some(Value::String(cwd)) = obj.get("cwd") {
                    obj.insert(
                        "cwd".into(),
                        Value::String(cwd.replace(root.to_str().unwrap(), "<ROOT>")),
                    );
                }
                assert!(obj.get("ts").is_some_and(Value::is_number));
                obj.remove("ts");
                Value::Object(obj)
            })
            .collect()
    };
    assert_eq!(
        norm(&pv["sessions"], &py_env.root),
        norm(&rv["sessions"], &rs_env.root)
    );

    // 2. Merged listing `cw sessions --machines` publishes own index and merges sync dir identically
    let p_list = run_python(
        &py_env,
        None,
        &["sessions", "--machines"],
        &[
            ("CROSSWEAVE_MACHINES_DIR", py_env.machines.to_str().unwrap()),
            ("CROSSWEAVE_MACHINE_NAME", "workstation"),
        ],
    );
    let r_list = run_rust(
        &rs_env,
        None,
        &["sessions", "--machines"],
        &[
            ("CROSSWEAVE_MACHINES_DIR", rs_env.machines.to_str().unwrap()),
            ("CROSSWEAVE_MACHINE_NAME", "workstation"),
        ],
    );
    assert_eq!(p_list.status.code(), r_list.status.code());
    assert_eq!(r_list.status.code(), Some(0));
    assert!(rs_env.machines.join("workstation.json").is_file());
    let r_out = stdout_str(&r_list);
    assert!(r_out.contains("on other machines:"));
    assert!(r_out.contains("Remote kernel tweak"));
    assert!(r_out.contains("kestrel"));
    // Mirrored session should NOT appear twice
    assert_eq!(r_out.matches(&sid_mirror[..20]).count(), 1);
    assert!(stderr_str(&r_list).contains("unknown schema 99"));
    assert!(stderr_str(&r_list).contains("days old"));

    // Cache parity for remote entry
    let cache_text =
        fs::read_to_string(rs_env.home.join(".cache/crossweave/last_list.json")).unwrap();
    let cache_arr: Vec<Value> = serde_json::from_str(&cache_text).unwrap();
    let remote_entry = cache_arr.last().unwrap();
    assert_eq!(remote_entry["id"], sid_remote);
    assert_eq!(remote_entry["machine"], "kestrel");
    assert!(remote_entry.get("cwd").is_none());

    // 3. Fake `ssh` test: pull over SSH, mirror notes, remember target, remote resume, update, --forget
    let ssh_log = rs_env.root.join("ssh_calls.log");
    let fake_ssh = format!(
        r#"#!/usr/bin/env python3
import json, sys, os
log_path = {log:?}
args = sys.argv[1:]
with open(log_path, "a") as fh:
    fh.write(json.dumps(args) + "\n")
cmd = args[-1]
if "pre%OS%post" in cmd:
    print("prepost")
    sys.exit(0)
if cmd.strip() == "cw machines --notes":
    print(json.dumps({{
        "schema": 1,
        "machine": "sshbox",
        "machine_id": "dddddddddddddddddddddddddddddddd",
        "notes": [{{"path": "proj/note1.md", "text": "---\nsession: \"s1\"\n---\n# Hi\n", "mtime": 1700000000}}]
    }}))
    sys.exit(0)
if cmd.strip() == "cw machines":
    print(json.dumps({{
        "schema": 1,
        "machine": "sshbox",
        "machine_id": "dddddddddddddddddddddddddddddddd",
        "generated_at": "2099-01-01T00:00:00+00:00",
        "cw_version": "0.4.0",
        "sessions": [
            {{"tool": "codex", "id": "ssh-sess-1", "title": "Pulled SSH job", "cwd": "/srv/app", "ts": 500}}
        ]
    }}))
    sys.exit(0)
if "-t" in args:
    sys.exit(0)
print("ok remote update")
print("cannot set terminal process group (-1): Inappropriate ioctl for device", file=sys.stderr)
sys.exit(0)
"#,
        log = ssh_log.to_string_lossy()
    );
    install_executable(&rs_env.mock_bin, "ssh", &fake_ssh);

    let r_pull = run_rust(
        &rs_env,
        None,
        &["sessions", "--machines", "myalias"],
        &[("CROSSWEAVE_MACHINE_NAME", "workstation")],
    );
    assert_eq!(r_pull.status.code(), Some(0));
    assert!(stdout_str(&r_pull).contains("Pulled SSH job"));
    assert!(rs_env
        .vault
        .join("_machines")
        .join("sshbox")
        .join("proj")
        .join("note1.md")
        .is_file());
    assert!(rs_env
        .home
        .join(".cache/crossweave/ssh_targets.json")
        .is_file());

    // Resume row 3 (ssh-sess-1 from myalias) -> invokes interactive ssh -t myalias
    let r_res_cwd_err = run_rust(
        &rs_env,
        None,
        &["resume", "3", "--cwd", rs_env.work.to_str().unwrap()],
        &[],
    );
    assert_eq!(r_res_cwd_err.status.code(), Some(1));
    assert!(stderr_str(&r_res_cwd_err).contains("drop --cwd to resume it there"));

    let r_res = run_rust(&rs_env, None, &["resume", "3"], &[]);
    assert_eq!(r_res.status.code(), Some(0));
    assert!(stderr_str(&r_res).contains("opening it there (ssh myalias)"));
    let ssh_calls = fs::read_to_string(&ssh_log).unwrap();
    assert!(ssh_calls.contains("\"-t\", \"myalias\""));
    assert!(ssh_calls.contains("resume codex ssh-sess-1"));

    // `--forget` drops target
    let r_forget = run_rust(&rs_env, None, &["machines", "--forget", "myalias"], &[]);
    assert_eq!(r_forget.status.code(), Some(0));
    let r_forget_miss = run_rust(&rs_env, None, &["machines", "--forget", "myalias"], &[]);
    assert_eq!(r_forget_miss.status.code(), Some(1));
    assert!(stderr_str(&r_forget_miss).contains("myalias was not remembered"));
}

#[test]
fn stage4b_tool_launch_hooks_context_and_steer_hint_parity() {
    let py_env = TestEnv::new("hooks_py");
    let rs_env = TestEnv::new("hooks_rs");

    for e in [&py_env, &rs_env] {
        // Mock claude/codex dumps argv as JSON on stdout
        let dump_py = "#!/usr/bin/env python3\nimport json, sys\nprint(json.dumps(sys.argv))\n";
        install_executable(&e.mock_bin, "claude", dump_py);
        install_executable(&e.mock_bin, "codex", dump_py);

        // Vault note matching `board` (e.work folder name)
        let proj_vault = e.vault.join("board");
        fs::create_dir_all(&proj_vault).unwrap();
        fs::write(
            proj_vault.join("2026-12-01_1000_spi.md"),
            "---\nsession: \"s-prev\"\ntool: \"claude\"\nupdated: 2026-12-01T10:00\ntitle: \"SPI clock fix\"\n---\n# SPI clock fix\n\n## Outcome\nFixed divider.\n",
        )
        .unwrap();

        // LLM wiki page matching `board`
        let entities = e.wiki.join("wiki").join("entities");
        fs::create_dir_all(&entities).unwrap();
        fs::write(
            entities.join("board.md"),
            "# Board\n\nHardware SPI flashing notes.\n",
        )
        .unwrap();

        // Steer-hint cache entry (>= 3 topic_members in e.work)
        let cache_dir = e.home.join(".cache").join("crossweave");
        fs::create_dir_all(&cache_dir).unwrap();
        let cache = json!([{
            "tool": "claude",
            "id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "cwd": e.work.to_string_lossy(),
            "title": "(handoff) SPI bringup",
            "when": "2h ago",
            "topic_members": [
                {"tool": "claude", "id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"},
                {"tool": "codex", "id": "11111111-1111-1111-1111-111111111111"},
                {"tool": "claude", "id": "22222222-2222-2222-2222-222222222222"}
            ]
        }]);
        fs::write(
            cache_dir.join("last_list.json"),
            serde_json::to_string(&cache).unwrap(),
        )
        .unwrap();
    }

    // 1. Fresh interactive `cw claude` attaches vault + LLM wiki + prints steer hint
    let p_claude = run_python(
        &py_env,
        None,
        &["claude"],
        &[
            ("CW_CONTEXT", "__UNSET__"),
            ("CW_LLM_WIKI", py_env.wiki.to_str().unwrap()),
        ],
    );
    let r_claude = run_rust(
        &rs_env,
        None,
        &["claude"],
        &[
            ("CW_CONTEXT", "__UNSET__"),
            ("CW_LLM_WIKI", rs_env.wiki.to_str().unwrap()),
        ],
    );
    assert_eq!(p_claude.status.code(), Some(0));
    assert_eq!(r_claude.status.code(), Some(0));

    let p_argv: Vec<String> = serde_json::from_str(&stdout_str(&p_claude)).unwrap();
    let r_argv: Vec<String> = serde_json::from_str(&stdout_str(&r_claude)).unwrap();
    assert_eq!(p_argv[1], "--append-system-prompt");
    assert_eq!(r_argv[1], "--append-system-prompt");
    assert!(r_argv[2].contains("# Notes from earlier sessions in board"));
    assert!(r_argv[2].contains("Fixed divider."));
    assert!(r_argv[2].contains("# From the LLM Wiki at"));
    assert!(r_argv[2].contains("Hardware SPI flashing notes."));

    let p_err = stderr_str(&p_claude);
    let r_err = stderr_str(&r_claude);
    assert_eq!(p_err, r_err);
    assert!(r_err.contains("1 note from board and 1 LLM Wiki page attached as background"));
    assert!(r_err.contains("cw: 3 sessions here continue 'SPI bringup', newest 2h ago -- continue: `cw resume claude aaaaaaaa-bbbb-cccc-d`; distill: `cw note 1`"));

    // 2. Fresh interactive `cw codex` uses `-c developer_instructions=...`
    let p_codex = run_python(&py_env, None, &["codex"], &[("CW_CONTEXT", "__UNSET__")]);
    let r_codex = run_rust(&rs_env, None, &["codex"], &[("CW_CONTEXT", "__UNSET__")]);
    assert_eq!(p_codex.status.code(), Some(0));
    assert_eq!(r_codex.status.code(), Some(0));
    let p_cargv: Vec<String> = serde_json::from_str(&stdout_str(&p_codex)).unwrap();
    let r_cargv: Vec<String> = serde_json::from_str(&stdout_str(&r_codex)).unwrap();
    assert!(p_cargv[0].ends_with("/codex") && r_cargv[0].ends_with("/codex"));
    assert_eq!(p_cargv[1..], r_cargv[1..]);
    assert_eq!(r_cargv[1], "-c");
    assert!(r_cargv[2].starts_with("developer_instructions="));

    // 3. `--no-context` strips flag, skips vault attach, keeps steer hint!
    let r_nocontext = run_rust(
        &rs_env,
        None,
        &["claude", "--no-context", "hello world"],
        &[("CW_CONTEXT", "__UNSET__")],
    );
    assert_eq!(r_nocontext.status.code(), Some(0));
    let nc_argv: Vec<String> = serde_json::from_str(&stdout_str(&r_nocontext)).unwrap();
    assert!(!nc_argv
        .iter()
        .any(|a| a == "--no-context" || a == "--append-system-prompt"));
    assert_eq!(nc_argv[1], "hello world");
    assert!(!stderr_str(&r_nocontext).contains("attached as background"));
    assert!(stderr_str(&r_nocontext).contains("cw: 3 sessions here continue"));

    // 4. `CW_CONTEXT=off` skips both background and steer hint
    let r_off = run_rust(&rs_env, None, &["claude"], &[("CW_CONTEXT", "off")]);
    assert_eq!(r_off.status.code(), Some(0));
    assert_eq!(stderr_str(&r_off), "");

}
