use std::env;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Map, Value};

use cw_core::common::{
    format_local_space_hms, local_cal_now, now_epoch_secs, parse_since, write_atomic, StorePaths,
};
use crate::exporter::{
    self, export_all, fresh_note, notes_state, pick_sessions, ts_of, write_notes, ExportAllOpts,
    WikiClient, API_URL, CONTENT_NOTES, TOKEN_ENV,
};
use crate::llmwiki::{wiki_dir, API_ENV};
use crate::note;
use cw_core::search::DEFAULT_JUDGE;
use crate::wiki;

pub const ENV: &str = "CW_AUTO";
pub const WIKI_ENV: &str = "CW_LLM_WIKI_EXPORT";
pub const CHILD_ENV: &str = "CW_AUTO_CHILD";
pub const INTERNAL_CMD: &str = "__autoexport";
pub const DEFAULT_INTERVAL: &str = "1d";
pub const QUIET: &str = "1d";
pub const FIRST_SPAN: f64 = 7.0 * 86400.0;
pub const MAX_SPAN: f64 = 90.0 * 86400.0;
pub const STALE_RUN: f64 = 3600.0;
pub const RETRY_FAILED: f64 = 3600.0;
pub const LOG_BYTES: u64 = 1_000_000;
pub const KEY: &str = "daily";
pub const BACKFILL_LIMIT: usize = 20;
pub const BACKFILL_WINDOW: f64 = 86400.0;

pub fn state_dir(paths: &StorePaths) -> PathBuf {
    paths
        .handoff_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

pub fn state_path(paths: &StorePaths) -> PathBuf {
    state_dir(paths).join("daily.json")
}

pub fn log_path(paths: &StorePaths) -> PathBuf {
    state_dir(paths).join("daily.log")
}

fn read_state(paths: &StorePaths) -> Map<String, Value> {
    let p = state_path(paths);
    let Ok(raw) = fs::read_to_string(p) else {
        return Map::new();
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn write_state(paths: &StorePaths, data: &Map<String, Value>) {
    let p = state_path(paths);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json_str) = serde_json::to_string_pretty(&Value::Object(data.clone())) {
        let _ = write_atomic(&p, &json_str);
    }
}

fn env_is_off(name: &str) -> bool {
    env::var(name)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "no" | "false"
            )
        })
        .unwrap_or(false)
}

fn interval_seconds() -> Option<f64> {
    let raw_env = env::var(ENV).unwrap_or_default();
    let trimmed = raw_env.trim().to_ascii_lowercase();
    let val = if trimmed.is_empty() {
        DEFAULT_INTERVAL
    } else {
        &trimmed
    };
    if matches!(val, "0" | "off" | "no" | "false") {
        return None;
    }
    let secs = parse_since(val);
    if secs.is_none() {
        eprintln!("cw: {ENV}={val} is not a span like 12h or 1d; the daily upkeep is off");
    }
    secs
}

fn targets(paths: &StorePaths) -> (Option<PathBuf>, Option<PathBuf>) {
    let wiki = if env_is_off(WIKI_ENV) {
        None
    } else {
        wiki_dir(paths, None)
    };
    (paths.vault_dir.clone(), wiki)
}

pub fn maybe_start(paths: &StorePaths) {
    if env::var_os(CHILD_ENV).is_some_and(|v| !v.is_empty()) {
        return;
    }
    let (vault, wiki) = targets(paths);
    if vault.is_none() && wiki.is_none() {
        return;
    }
    let Some(interval) = interval_seconds() else {
        return;
    };
    let mut state = read_state(paths);
    let mut mine = state
        .get(KEY)
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let now = now_epoch_secs();

    let is_failed = mine.get("result").and_then(|v| v.as_str()) == Some("failed");
    let notified = mine
        .get("notified")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if is_failed && !notified {
        let err_msg = mine
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("see the log");
        eprintln!(
            "cw: the last daily upkeep failed ({err_msg}); log: {}",
            log_path(paths).display()
        );
        mine.insert("notified".to_string(), Value::Bool(true));
        state.insert(KEY.to_string(), Value::Object(mine.clone()));
        write_state(paths, &state);
    }

    let started = mine.get("started").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let finished = mine.get("finished").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if started > finished && now - started < STALE_RUN {
        return;
    }
    let wait = if is_failed {
        interval.min(RETRY_FAILED)
    } else {
        interval
    };
    if now - started < wait {
        return;
    }

    mine.insert("started".to_string(), json!(now));
    mine.insert("notified".to_string(), Value::Bool(false));
    state.insert(KEY.to_string(), Value::Object(mine));
    write_state(paths, &state);

    if spawn_child(paths).is_err() {
        return;
    }

    let mut steps: Vec<&str> = if vault.is_some() {
        vec!["notes", "project pages"]
    } else {
        Vec::new()
    };
    if wiki.is_some() {
        steps.push("LLM Wiki");
    }
    eprintln!(
        "cw: daily upkeep in the background -- {} (log: {}; {ENV}=off stops it)",
        steps.join(", "),
        log_path(paths).display()
    );
}

fn spawn_child(paths: &StorePaths) -> std::io::Result<()> {
    let log = log_path(paths);
    if let Some(parent) = log.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = fs::metadata(&log) {
        if meta.len() > LOG_BYTES {
            if let Ok(mut fh) = OpenOptions::new().read(true).open(&log) {
                if fh.seek(SeekFrom::End(-(LOG_BYTES as i64 / 2))).is_ok() {
                    let mut tail = Vec::new();
                    if fh.read_to_end(&mut tail).is_ok() {
                        let _ = fs::write(&log, tail);
                    }
                }
            }
        }
    }

    let out = OpenOptions::new().create(true).append(true).open(&log)?;
    let err = out.try_clone()?;

    let exe = env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg(INTERNAL_CMD)
        .env(CHILD_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    let _child = cmd.spawn()?;
    Ok(())
}

pub fn span_since(mine: &Map<String, Value>, now: f64) -> f64 {
    let last = mine
        .get("succeeded")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    if last <= 0.0 {
        return FIRST_SPAN;
    }
    let quiet = parse_since(QUIET).unwrap_or(86400.0);
    (now - last + quiet + 3600.0).clamp(2.0 * 86400.0, MAX_SPAN)
}

fn write_quiet_notes(paths: &StorePaths, vault: &Path, since: f64) -> Option<String> {
    let quiet = parse_since(QUIET);
    let (picked, _, _) = pick_sessions(paths, Some(since), None, quiet);
    let state = notes_state(vault);
    let need: Vec<_> = picked
        .iter()
        .filter(|u| fresh_note(u, &state).is_none())
        .cloned()
        .collect();
    println!(
        "cw note: {} of {} quiet sessions and topics need a note",
        need.len(),
        picked.len()
    );
    let _ = std::io::stdout().flush();
    if need.is_empty() {
        return None;
    }
    let (_, failed) = write_notes(paths, &need, vault, DEFAULT_JUDGE, false, "cw note");
    if let Some((_, first_err)) = failed.first() {
        return Some(format!("{} note(s) not written: {first_err}", failed.len()));
    }
    None
}

fn backfill_notes(paths: &StorePaths, vault: &Path, since: f64) -> Option<String> {
    let now = now_epoch_secs();
    let mut state = read_state(paths);
    let mut quotas = state
        .get("backfill")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let key = fs::canonicalize(vault)
        .unwrap_or_else(|_| vault.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let mut quota = quotas
        .get(&key)
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let q_started = quota.get("started").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if now - q_started >= BACKFILL_WINDOW {
        quota.clear();
        quota.insert("started".to_string(), json!(now));
        quota.insert("attempted".to_string(), json!(0));
    }
    let attempted = quota.get("attempted").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let remaining = BACKFILL_LIMIT.saturating_sub(attempted);
    if remaining == 0 {
        println!("cw note: historical backfill budget used; waiting for the next day");
        let _ = std::io::stdout().flush();
        return None;
    }

    let quiet = parse_since(QUIET);
    let (picked, _, _) = pick_sessions(paths, None, None, quiet);
    let notes = notes_state(vault);
    let cutoff = now - since;
    let need: Vec<_> = picked
        .into_iter()
        .filter(|u| {
            u.members
                .iter()
                .all(|r| ts_of(r) > 0.0 && ts_of(r) < cutoff)
                && fresh_note(u, &notes).is_none()
        })
        .collect();
    let batch: Vec<_> = need.iter().take(remaining).cloned().collect();
    println!(
        "cw note: historical backfill {} of {} pending (limit {BACKFILL_LIMIT} attempts per 24h)",
        batch.len(),
        need.len()
    );
    let _ = std::io::stdout().flush();
    if batch.is_empty() {
        return None;
    }
    quota.insert("attempted".to_string(), json!(attempted + batch.len()));
    if !quota.contains_key("started") {
        quota.insert("started".to_string(), json!(now));
    }
    quotas.insert(key, Value::Object(quota));
    state.insert("backfill".to_string(), Value::Object(quotas));
    write_state(paths, &state);

    let (_, failed) = write_notes(
        paths,
        &batch,
        vault,
        DEFAULT_JUDGE,
        false,
        "cw note history",
    );
    if let Some((_, first_err)) = failed.first() {
        return Some(format!(
            "{} historical note(s) not written: {first_err}",
            failed.len()
        ));
    }
    None
}

fn sort_home_step(_paths: &StorePaths, vault: &Path) -> Option<String> {
    if !note::unsorted_home_notes(vault).is_empty() {
        note::sort_home(vault, DEFAULT_JUDGE, false, true, false);
    }
    None
}

fn refresh_project_pages(_paths: &StorePaths, vault: &Path) -> Option<String> {
    let stale = wiki::stale_projects(vault);
    if !stale.is_empty() {
        println!(
            "cw wiki: updating {} project page(s): {}",
            stale.len(),
            stale.join(", ")
        );
        let _ = std::io::stdout().flush();
    }
    let mut failed = Vec::new();
    for name in stale {
        if let Some(p) = wiki::build_project(vault, &name, DEFAULT_JUDGE, false, false) {
            println!("wiki: {}", p.display());
            let _ = std::io::stdout().flush();
        } else {
            failed.push(name);
        }
    }
    if failed.is_empty() {
        None
    } else {
        Some(format!(
            "project page(s) not updated: {}",
            failed.join(", ")
        ))
    }
}

fn export_to_wiki(
    paths: &StorePaths,
    wiki_path: &Path,
    since: f64,
) -> (Option<String>, Option<bool>) {
    let hours = ((since as u64).div_ceil(3600)).max(1);
    let api_url = env::var(API_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| API_URL.to_string());
    let opts = ExportAllOpts {
        since: Some(format!("{hours}h")),
        older_than: Some(QUIET.to_string()),
        cwd: None,
        content: CONTENT_NOTES.to_string(),
        judge: None,
        dry_run: false,
        yes: true,
        llm_wiki: wiki_path.to_path_buf(),
        project_id: None,
    };
    match export_all(paths, &opts, None) {
        Ok(0) => {
            let token = env::var(TOKEN_ENV).unwrap_or_default();
            match WikiClient::new(&api_url, &token).and_then(|c| c.rescan(wiki_path, None)) {
                Ok(_) => {
                    println!("LLM Wiki source rescan accepted; check the app for ingest progress.");
                    (None, Some(false))
                }
                Err(exc) => {
                    let msg = exc.to_string();
                    if msg.starts_with("LLM Wiki API unavailable") {
                        eprintln!(
                            "cw export: snapshots saved; LLM Wiki app is offline, rescan deferred until it is running"
                        );
                        (None, Some(true))
                    } else {
                        eprintln!("cw export: {msg}");
                        (Some(msg), None)
                    }
                }
            }
        }
        Ok(_) => (Some("export failed".to_string()), None),
        Err(exc) => {
            let msg = exc.to_string();
            eprintln!("cw export: {msg}");
            (Some(msg), None)
        }
    }
}

pub fn run(paths: &StorePaths) -> i32 {
    let (vault, wiki_path) = targets(paths);
    let state = read_state(paths);
    let mine = state
        .get(KEY)
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let began = mine
        .get("started")
        .and_then(|v| v.as_f64())
        .unwrap_or_else(now_epoch_secs);
    let since = span_since(&mine, now_epoch_secs());
    let ts_str = format_local_space_hms(&local_cal_now());
    println!(
        "\n== {ts_str} cw daily upkeep (last {}h, quiet for {QUIET}) ==",
        (since as u64) / 3600
    );
    let _ = std::io::stdout().flush();

    let mut errors: Vec<String> = Vec::new();
    let mut pending_rescan_flag: Option<bool> = None;

    if let Some(ref v) = vault {
        if let Some(e) = write_quiet_notes(paths, v, since) {
            errors.push(e);
        }
        if let Some(e) = backfill_notes(paths, v, since) {
            errors.push(e);
        }
        if let Some(e) = sort_home_step(paths, v) {
            errors.push(e);
        }
        if let Some(e) = refresh_project_pages(paths, v) {
            errors.push(e);
        }
    }
    if let Some(ref w) = wiki_path {
        let (err_opt, pending) = export_to_wiki(paths, w, since);
        pending_rescan_flag = pending;
        if let Some(e) = err_opt {
            errors.push(e);
        }
    }
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();

    let mut state = read_state(paths);
    let mut mine = state
        .get(KEY)
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    mine.insert("finished".to_string(), json!(now_epoch_secs()));
    mine.insert(
        "result".to_string(),
        Value::String(if errors.is_empty() { "ok" } else { "failed" }.to_string()),
    );
    mine.insert(
        "error".to_string(),
        errors
            .first()
            .map(|s| Value::String(s.clone()))
            .unwrap_or(Value::Null),
    );
    if let Some(flag) = pending_rescan_flag {
        if flag {
            mine.insert("pending_rescan".to_string(), Value::Bool(true));
        } else {
            mine.remove("pending_rescan");
        }
    }
    if errors.is_empty() {
        mine.insert("succeeded".to_string(), json!(began));
    }
    state.insert(KEY.to_string(), Value::Object(mine));
    write_state(paths, &state);

    if errors.is_empty() {
        0
    } else {
        1
    }
}

#[allow(dead_code)]
fn _exporter_ref_unused() {
    let _ = exporter::SNAPSHOT_NAME;
}
