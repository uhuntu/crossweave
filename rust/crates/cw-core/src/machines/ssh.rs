use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::common::{now_epoch_secs, read_json, write_atomic, StorePaths};
#[cfg(feature = "vault")]
use crate::note;

use super::{
    coerce_index, known_targets_file, machine_id, machine_name, read_remote_indexes, NO_TTY_NOISE,
    POSIX_ATTEMPTS, RemoteIndex, SCHEMA, WINDOWS_ATTEMPTS, WIN_PROBE,
};

fn run_cmd_timeout(
    program: &str,
    args: &[&str],
    timeout_secs: u64,
) -> Result<(i32, String, String), ()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| ())?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    match status {
        Some(st) => Ok((st.code().unwrap_or(1), stdout, stderr)),
        None => Err(()),
    }
}

fn probe_target(ssh_argv: &[&str], timeout: u64) -> (Option<bool>, String) {
    let mut full = ssh_argv.to_vec();
    full.push(WIN_PROBE);
    let Ok((rc, stdout, stderr)) = run_cmd_timeout("ssh", &full, timeout) else {
        return (None, "timed out".to_string());
    };
    if rc != 0 {
        let last = stderr
            .trim()
            .lines()
            .last()
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("exit {rc}"));
        return (None, last);
    }
    (Some(stdout.contains("Windows_NT")), String::new())
}

fn answer_detail(rc: i32, stderr: &str) -> String {
    let last = stderr
        .trim()
        .lines()
        .last()
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("exit {rc}"));
    if last.contains("unknown tool") {
        return "has a cw older than this feature -- run `cw update` on it".to_string();
    }
    last
}

fn pull_notes(ssh_argv: &[&str], command: &str, timeout: u64) -> Option<Vec<Value>> {
    let notes_cmd = command.replacen("machines", "machines --notes", 1);
    let mut full = ssh_argv.to_vec();
    full.push(&notes_cmd);
    let Ok((rc, stdout, _)) = run_cmd_timeout("ssh", &full, timeout) else {
        return None;
    };
    if rc != 0 {
        return None;
    }
    let data: Value = serde_json::from_str(&stdout).ok()?;
    if data.get("schema").and_then(|v| v.as_u64()) != Some(SCHEMA) {
        return None;
    }
    data.get("notes").and_then(|v| v.as_array()).cloned()
}

fn pull_one(
    target: &str,
    timeout: u64,
    now: f64,
    mine: &str,
) -> (Option<RemoteIndex>, Option<String>) {
    let ssh_argv = [
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ClearAllForwardings=yes",
        target,
    ];
    let (is_cmd_opt, mut detail) = probe_target(&ssh_argv, timeout);
    let Some(is_cmd) = is_cmd_opt else {
        return (None, Some(detail));
    };
    let attempts = if is_cmd {
        WINDOWS_ATTEMPTS
    } else {
        POSIX_ATTEMPTS
    };
    let source = format!("ssh {target}");
    for &command in attempts {
        let mut full = ssh_argv.to_vec();
        full.push(command);
        let Ok((rc, stdout, stderr)) = run_cmd_timeout("ssh", &full, timeout) else {
            detail = "timed out".to_string();
            continue;
        };
        if rc != 0 {
            detail = answer_detail(rc, &stderr);
            continue;
        }
        let data: Option<Value> = serde_json::from_str(&stdout).ok();
        if data
            .as_ref()
            .and_then(|d| d.get("machine_id"))
            .and_then(|v| v.as_str())
            == Some(mine)
        {
            return (None, None);
        }
        if let Some(mut idx) = coerce_index(data.as_ref(), &source, now, mine) {
            idx.ssh = Some(target.to_string());
            idx.notes = pull_notes(&ssh_argv, command, timeout);
            return (Some(idx), None);
        }
        detail = "did not return an index".to_string();
    }
    (None, Some(detail))
}

pub fn mirror_notes(paths: &StorePaths, indexes: &[RemoteIndex], prog: &str) {
    #[cfg(feature = "vault")]
    for index in indexes {
        let Some(ref notes) = index.notes else {
            continue;
        };
        if note::mirror_remote_notes(paths, &index.machine, notes).is_none() {
            // Note: mirror_remote_notes handles vault resolution gracefully;
            // only warn when write actually fails if vault exists.
            if paths.vault_dir.is_some() {
                eprintln!("{prog}: could not keep {}'s notes", index.machine);
            }
        }
    }
    #[cfg(not(feature = "vault"))]
    let _ = (paths, indexes, prog);
}

pub fn pull_remote_indexes(
    paths: &StorePaths,
    targets: &[String],
    timeout: u64,
    prog: &str,
    remembered: &HashSet<String>,
) -> Vec<RemoteIndex> {
    let now = now_epoch_secs();
    let mine = machine_id(paths);
    type PullOutcome = (Option<RemoteIndex>, Option<String>);
    let results: Vec<PullOutcome> = if targets.len() > 1 {
        let queue = Mutex::new(targets.iter().enumerate().collect::<Vec<_>>());
        let slots: Mutex<Vec<Option<PullOutcome>>> = Mutex::new(vec![None; targets.len()]);
        let workers = 8usize.min(targets.len());
        thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    let next = {
                        let mut q = queue.lock().unwrap();
                        if q.is_empty() {
                            None
                        } else {
                            Some(q.remove(0))
                        }
                    };
                    let Some((idx, target)) = next else {
                        break;
                    };
                    let res = pull_one(target, timeout, now, &mine);
                    slots.lock().unwrap()[idx] = Some(res);
                });
            }
        });
        slots
            .into_inner()
            .unwrap()
            .into_iter()
            .map(|r| r.unwrap_or((None, None)))
            .collect()
    } else {
        targets
            .iter()
            .map(|t| pull_one(t, timeout, now, &mine))
            .collect()
    };

    let mut found = Vec::new();
    for (target, (idx_opt, detail_opt)) in targets.iter().zip(results) {
        if let Some(idx) = idx_opt {
            found.push(idx);
        } else if let Some(detail) = detail_opt {
            let hint = if remembered.contains(target) {
                format!(" (remembered -- `cw machines --forget {target}` drops it)")
            } else {
                String::new()
            };
            eprintln!("{prog}: {target}: {detail}{hint}");
        }
    }
    if !found.is_empty() {
        remember_targets(paths, &found);
        mirror_notes(paths, &found, prog);
    }
    found
}

fn known_entries(paths: &StorePaths) -> Vec<Map<String, Value>> {
    let Some(Value::Array(items)) = read_json(&known_targets_file(paths)) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|v| match v {
            Value::Object(m) if m.get("target").and_then(|t| t.as_str()).is_some() => Some(m),
            _ => None,
        })
        .collect()
}

fn write_known(paths: &StorePaths, entries: &[Map<String, Value>]) {
    let file = known_targets_file(paths);
    if let Some(parent) = file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let val = Value::Array(entries.iter().cloned().map(Value::Object).collect());
    if let Ok(text) = serde_json::to_string_pretty(&val) {
        let _ = write_atomic(&file, &text);
    }
}

pub fn known_targets(paths: &StorePaths) -> Vec<String> {
    let mut entries: Vec<Map<String, Value>> = known_entries(paths)
        .into_iter()
        .filter(|e| {
            e.get("target")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty())
        })
        .collect();
    entries.sort_by(|a, b| {
        let oa = a.get("ok").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let ob = b.get("ok").and_then(|v| v.as_f64()).unwrap_or(0.0);
        ob.partial_cmp(&oa).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for e in entries {
        let target = e["target"].as_str().unwrap_or("");
        let machine = e
            .get("machine")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(target);
        if seen.insert(machine.to_string()) {
            out.push(target.to_string());
        }
    }
    out
}

pub fn remember_targets(paths: &StorePaths, indexes: &[RemoteIndex]) {
    let mut entries: HashMap<String, Map<String, Value>> = known_entries(paths)
        .into_iter()
        .filter_map(|m| {
            let t = m.get("target")?.as_str()?.to_string();
            Some((t, m))
        })
        .collect();
    let now = now_epoch_secs();
    for idx in indexes {
        if let Some(ref target) = idx.ssh {
            let mut m = Map::new();
            m.insert("target".to_string(), json!(target));
            m.insert("machine".to_string(), json!(idx.machine));
            m.insert("ok".to_string(), json!(now));
            entries.insert(target.clone(), m);
        }
    }
    let vals: Vec<Map<String, Value>> = entries.into_values().collect();
    write_known(paths, &vals);
}

pub fn forget_targets(paths: &StorePaths, targets: &[String]) -> Vec<String> {
    let entries = known_entries(paths);
    let known: HashSet<String> = entries
        .iter()
        .filter_map(|e| {
            e.get("target")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        })
        .collect();
    let drop_set: HashSet<&str> = targets.iter().map(String::as_str).collect();
    let kept: Vec<Map<String, Value>> = entries
        .into_iter()
        .filter(|e| {
            e.get("target")
                .and_then(|v| v.as_str())
                .is_none_or(|t| !drop_set.contains(t))
        })
        .collect();
    write_known(paths, &kept);
    targets
        .iter()
        .filter(|t| !known.contains(t.as_str()))
        .cloned()
        .collect()
}

pub fn remembered_indexes(
    paths: &StorePaths,
    prog: &str,
    skip_machines: &HashSet<String>,
) -> Vec<RemoteIndex> {
    let machine_of: HashMap<String, String> = known_entries(paths)
        .into_iter()
        .filter_map(|e| {
            let t = e.get("target")?.as_str()?.to_string();
            let m = e.get("machine")?.as_str()?.to_string();
            Some((t, m))
        })
        .collect();
    let targets: Vec<String> = known_targets(paths)
        .into_iter()
        .filter(|t| machine_of.get(t).is_none_or(|m| !skip_machines.contains(m)))
        .collect();
    if targets.is_empty() {
        return Vec::new();
    }
    let rem_set: HashSet<String> = targets.iter().cloned().collect();
    pull_remote_indexes(paths, &targets, 15, prog, &rem_set)
}

pub(super) fn is_cmd_safe(w: &str) -> bool {
    !w.is_empty()
        && w.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'_' | b'.' | b':' | b'@' | b'+' | b'=' | b',' | b'/' | b'-'
                )
        })
}

pub fn sh_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
                )
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

pub fn remote_cw_command(words: &[String], is_cmd: bool) -> Option<String> {
    if is_cmd {
        if !words.iter().all(|w| is_cmd_safe(w)) {
            return None;
        }
        return Some(format!(
            r#""%USERPROFILE%\.local\bin\cw.cmd" {}"#,
            words.join(" ")
        ));
    }
    let args = words
        .iter()
        .map(|w| sh_quote(w))
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!(
        "if command -v cw >/dev/null 2>&1; then exec cw {args}; else exec \"$HOME/.local/bin/cw\" {args}; fi"
    );
    Some(format!(
        "sh -c {} {}",
        sh_quote(r#"exec "${SHELL:-/bin/sh}" -ilc "$0""#),
        sh_quote(&script)
    ))
}

pub fn remote_resume_command(
    tool: &str,
    sid: &str,
    extra: &[String],
    is_cmd: bool,
) -> Option<String> {
    let mut words = vec!["resume".to_string(), tool.to_string(), sid.to_string()];
    words.extend(extra.iter().cloned());
    remote_cw_command(&words, is_cmd)
}

pub fn resume_remote(
    machine: &str,
    ssh_target: Option<&str>,
    tool: &str,
    sid: &str,
    extra: &[String],
    forced_cwd: Option<&str>,
) -> i32 {
    let target = ssh_target.filter(|s| !s.is_empty()).unwrap_or(machine);
    if forced_cwd.is_some() {
        eprintln!(
            "cw resume: --cwd names a directory here, and this session lives on {machine} -- drop --cwd to resume it there"
        );
        return 1;
    }
    let (is_cmd_opt, _) = probe_target(
        &[
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=8",
            "-o",
            "ClearAllForwardings=yes",
            target,
        ],
        15,
    );
    let Some(command) = remote_resume_command(tool, sid, extra, is_cmd_opt.unwrap_or(false)) else {
        eprintln!(
            "cw resume: {machine} runs cmd.exe, which cannot take these arguments safely -- resume it there, or without extra words"
        );
        return 1;
    };
    eprintln!("cw resume: {tool} session on {machine} -- opening it there (ssh {target})");
    let _ = std::io::stderr().flush();

    let rc = match Command::new("ssh")
        .args([
            "-o",
            "ConnectTimeout=8",
            "-o",
            "ExitOnForwardFailure=no",
            "-t",
            target,
            &command,
        ])
        .status()
    {
        Ok(st) => st.code().unwrap_or(1),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("cw resume: 'ssh' not found on PATH");
            return 127;
        }
        Err(_) => 1,
    };

    if rc == 255 && ssh_target.is_none() {
        eprintln!(
            "cw resume: could not reach {machine} over ssh -- add a `Host {machine}` entry to ~/.ssh/config, or list it with `cw sessions --machines <ssh-destination>` and resume from there"
        );
    }
    rc
}

fn capture_command(program: &str, args: &[&str]) -> (i32, String) {
    let out = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(o) => o,
        Err(e) => return (127, e.to_string()),
    };
    let rc = out.status.code().unwrap_or(1);
    let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&out.stderr));
    let filtered: Vec<&str> = combined
        .lines()
        .filter(|line| !NO_TTY_NOISE.iter().any(|noise| line.contains(noise)))
        .collect();
    (rc, filtered.join("\n").trim().to_string())
}

fn run_local_update(words: &[String]) -> (i32, String) {
    let exe = match env::current_exe() {
        Ok(p) => p,
        Err(e) => return (127, e.to_string()),
    };
    let exe_str = exe.to_string_lossy().into_owned();
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    capture_command(&exe_str, &refs)
}

fn run_remote_update(target: &str, words: &[String]) -> (i32, String) {
    let ssh = [
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ClearAllForwardings=yes",
        target,
    ];
    let (is_cmd_opt, detail) = probe_target(&ssh, 15);
    let Some(is_cmd) = is_cmd_opt else {
        return (255, format!("unreachable: {detail}"));
    };
    let Some(command) = remote_cw_command(words, is_cmd) else {
        return (1, "cmd.exe cannot take these arguments safely".to_string());
    };
    let mut full = ssh.to_vec();
    full.push(&command);
    capture_command("ssh", &full)
}

pub fn update_targets(paths: &StorePaths) -> Vec<(String, String)> {
    let names: HashMap<String, String> = known_entries(paths)
        .into_iter()
        .filter_map(|e| {
            let t = e.get("target")?.as_str()?.to_string();
            let m = e
                .get("machine")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some((t, m))
        })
        .collect();
    let mut out: Vec<(String, String)> = known_targets(paths)
        .into_iter()
        .map(|t| {
            let m = names
                .get(&t)
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| t.clone());
            (m, t)
        })
        .collect();
    let mut covered: HashSet<String> = out.iter().map(|(m, _)| m.clone()).collect();
    for idx in read_remote_indexes(paths, now_epoch_secs()) {
        if covered.insert(idx.machine.clone()) {
            out.push((idx.machine.clone(), idx.machine));
        }
    }
    out
}

pub fn cmd_machines_update(paths: &StorePaths, args: &[String]) -> i32 {
    if !args.is_empty() && args != ["tools"] && args != ["all"] {
        eprintln!(
            "cw machines update: unexpected argument '{}' (expected 'tools' or 'all', as for `cw update`)",
            args[0]
        );
        return 2;
    }
    let mut words = vec!["update".to_string()];
    words.extend(args.iter().cloned());

    let mut jobs: Vec<(String, Option<String>)> =
        vec![(format!("{} (this machine)", machine_name()), None)];
    for (machine, target) in update_targets(paths) {
        jobs.push((format!("{machine} (ssh {target})"), Some(target)));
    }
    let noun = if jobs.len() != 1 { "s" } else { "" };
    let labels = jobs
        .iter()
        .map(|(l, _)| l.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    println!(
        "cw machines: running `cw {}` on {} machine{noun}: {labels}",
        words.join(" "),
        jobs.len()
    );
    if jobs.len() == 1 {
        println!("  (no other machines known yet -- `cw machines <ssh-destination>...` adds them)");
    }
    let _ = std::io::stdout().flush();

    let mut results = vec![0i32; jobs.len()];
    let (tx, rx) = mpsc::channel::<(usize, i32, String)>();
    let queue = Mutex::new(
        jobs.iter()
            .enumerate()
            .map(|(i, (_, t))| (i, t.clone()))
            .collect::<Vec<_>>(),
    );
    let workers = 8usize.min(jobs.len());
    thread::scope(|s| {
        let queue_ref = &queue;
        let words_ref = &words;
        for _ in 0..workers {
            let worker_tx = tx.clone();
            s.spawn(move || loop {
                let next = {
                    let mut q = queue_ref.lock().unwrap();
                    if q.is_empty() {
                        None
                    } else {
                        Some(q.remove(0))
                    }
                };
                let Some((idx, target_opt)) = next else {
                    break;
                };
                let (rc, output) = match target_opt {
                    None => run_local_update(words_ref),
                    Some(ref t) => run_remote_update(t, words_ref),
                };
                let _ = worker_tx.send((idx, rc, output));
            });
        }
        drop(tx);
        for (idx, rc, output) in rx {
            results[idx] = rc;
            let status = if rc == 0 {
                "ok".to_string()
            } else {
                format!("failed (exit {rc})")
            };
            println!("\n── {}: {status}", jobs[idx].0);
            for line in output.lines() {
                println!("   {line}");
            }
            let _ = std::io::stdout().flush();
        }
    });

    let failed: Vec<&str> = jobs
        .iter()
        .enumerate()
        .filter(|(i, _)| results[*i] != 0)
        .map(|(_, (l, _))| l.as_str())
        .collect();
    let tail = if failed.is_empty() {
        String::new()
    } else {
        format!("; failed: {}", failed.join(", "))
    };
    println!(
        "\ncw machines: {} of {} updated{tail}",
        jobs.len() - failed.len(),
        jobs.len()
    );
    if failed.is_empty() {
        0
    } else {
        1
    }
}

