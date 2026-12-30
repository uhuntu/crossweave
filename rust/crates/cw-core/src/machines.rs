use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::common::{
    local_iso_seconds_now, now_epoch_secs, read_json, relative_time, write_atomic, StorePaths,
    TOOLS, TOOL_STARTED_TITLES,
};
use crate::model::LightRecord;
#[cfg(feature = "vault")]
use crate::note;
use crate::render::py_repr;
use crate::stores::{
    claude, codex, gather_light_records, kimi, opencode, resolve_title_and_cwd, step,
    zcode,
};
use crate::VERSION;

pub const SCHEMA: u64 = 1;
pub const INDEX_CAP: usize = 1000;
pub const STALE_MACHINE_SECONDS: f64 = 14.0 * 86400.0;

const WIN_PROBE: &str = "echo pre%OS%post";

const POSIX_ATTEMPTS: &[&str] = &[
    "cw machines",
    "sh -lc 'cw machines'",
    "$HOME/.local/bin/cw machines",
    "sh -lc '$HOME/.local/bin/cw machines'",
];
const WINDOWS_ATTEMPTS: &[&str] = &[r#""%USERPROFILE%\.local\bin\cw.cmd" machines"#];

const NO_TTY_NOISE: &[&str] = &[
    "cannot set terminal process group",
    "no job control in this shell",
];

pub use crate::model::RemoteSession;

#[derive(Debug, Clone)]
pub struct RemoteIndex {
    pub machine: String,
    pub machine_id: Option<String>,
    pub cw_version: String,
    pub path: String,
    pub generated_at: f64,
    pub sessions: Vec<RemoteSession>,
    pub ssh: Option<String>,
    pub notes: Option<Vec<Value>>,
}

fn cache_root(paths: &StorePaths) -> PathBuf {
    paths
        .handoff_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

pub fn machine_id_file(paths: &StorePaths) -> PathBuf {
    cache_root(paths).join("machine_id")
}

pub fn known_targets_file(paths: &StorePaths) -> PathBuf {
    cache_root(paths).join("ssh_targets.json")
}

fn is_valid_machine_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn sanitize_machine_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if is_valid_machine_name(&cleaned) {
        cleaned
    } else {
        "machine".to_string()
    }
}

fn host_name_os() -> String {
    #[cfg(unix)]
    unsafe {
        let mut buf = [0u8; 256];
        if libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(s) = std::str::from_utf8(&buf[..end]) {
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    env::var("COMPUTERNAME")
        .or_else(|_| env::var("HOSTNAME"))
        .unwrap_or_default()
}

pub fn machine_name() -> String {
    let raw = env::var("CROSSWEAVE_MACHINE_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(host_name_os);
    sanitize_machine_name(&raw)
}

fn mint_uuid_hex() -> String {
    let mut bytes = [0u8; 16];
    let mut seeded = false;
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(&mut bytes).is_ok() {
            seeded = true;
        }
    }
    if !seeded {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let pid = std::process::id() as u64;
        let a = nanos ^ (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let b = seq.wrapping_mul(0xBF58_476D_1CE4_E5B9) ^ a.rotate_left(17);
        bytes[..8].copy_from_slice(&a.to_le_bytes());
        bytes[8..].copy_from_slice(&b.to_le_bytes());
    }
    // UUID v4 version/variant bits
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn machine_id(paths: &StorePaths) -> String {
    let path = machine_id_file(paths);
    if let Ok(raw) = fs::read_to_string(&path) {
        let existing = raw.trim();
        if existing.len() == 32
            && existing
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return existing.to_string();
        }
    }
    let minted = mint_uuid_hex();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = write_atomic(&path, &format!("{minted}\n"));
    minted
}

pub fn own_index_path(paths: &StorePaths) -> PathBuf {
    paths.machines_dir.join(format!("{}.json", machine_name()))
}

pub fn own_index(paths: &StorePaths) -> Value {
    let mut light = Vec::new();
    light.extend(claude::light_records(paths));
    light.extend(codex::light_records(paths));
    light.extend(kimi::light_records(paths, false));
    light.extend(step::step_light_records(paths, false));
    light.extend(step::pi_light_records(paths, false));
    light.extend(opencode::light_records(paths, false));
    light.extend(zcode::light_records(paths, false));
    build_index(paths, &light, INDEX_CAP)
}

fn json_ts(ts: f64) -> Value {
    if ts.is_finite() && ts.fract() == 0.0 && ts >= (i64::MIN as f64) && ts <= (i64::MAX as f64) {
        json!(ts as i64)
    } else if ts.is_finite() {
        json!(ts)
    } else {
        json!(0)
    }
}

pub fn build_index(paths: &StorePaths, light_records: &[LightRecord], cap: usize) -> Value {
    let mut by_key: HashMap<(String, String), &LightRecord> = HashMap::new();
    for r in light_records {
        if !TOOLS.contains(&r.tool.as_str()) || r.id.is_empty() {
            continue;
        }
        let key = (r.tool.clone(), r.id.clone());
        match by_key.get(&key) {
            Some(old) if old.ts > r.ts => {}
            _ => {
                by_key.insert(key, r);
            }
        }
    }

    let mut entries: Vec<(f64, Value)> = Vec::new();
    for ((tool, sid), r) in by_key {
        let (title, cwd_show) = resolve_title_and_cwd(paths, r, 0);
        if TOOL_STARTED_TITLES.contains(&title.as_str()) {
            continue;
        }
        let ts = if r.ts.is_finite() { r.ts } else { 0.0 };
        entries.push((
            ts,
            json!({
                "tool": tool,
                "id": sid,
                "title": title,
                "cwd": cwd_show,
                "ts": json_ts(ts),
            }),
        ));
    }
    entries.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let sessions_json: Vec<Value> = entries.into_iter().take(cap).map(|(_, v)| v).collect();

    json!({
        "schema": SCHEMA,
        "machine": machine_name(),
        "machine_id": machine_id(paths),
        "generated_at": local_iso_seconds_now(),
        "cw_version": VERSION,
        "sessions": sessions_json,
    })
}

pub fn write_own_index(paths: &StorePaths, light_records: &[LightRecord]) -> Option<PathBuf> {
    if !paths.machines_dir.is_dir() {
        return None;
    }
    let index = build_index(paths, light_records, INDEX_CAP);
    let dest = own_index_path(paths);
    let text = serde_json::to_string(&index).ok()?;
    if fs::create_dir_all(&paths.machines_dir).is_err() {
        return None;
    }
    if write_atomic(&dest, &text).is_err() {
        return None;
    }
    Some(dest)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn parse_generated_at(value: &str) -> Option<f64> {
    let s = value.trim();
    let b = s.as_bytes();
    if b.len() < 10 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    if *b.get(4)? != b'-' {
        return None;
    }
    let month: i64 = s.get(5..7)?.parse().ok()?;
    if *b.get(7)? != b'-' {
        return None;
    }
    let day: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let (hour, min, sec, mut rest) = if b.len() == 10 {
        (0, 0, 0, "")
    } else {
        let sep = *b.get(10)?;
        if sep != b'T' && sep != b't' && sep != b' ' {
            return None;
        }
        if b.len() < 16 {
            return None;
        }
        let hour: i64 = s.get(11..13)?.parse().ok()?;
        if *b.get(13)? != b':' {
            return None;
        }
        let min: i64 = s.get(14..16)?.parse().ok()?;
        if !(0..=23).contains(&hour) || !(0..=59).contains(&min) {
            return None;
        }
        if b.get(16) == Some(&b':') {
            if b.len() < 19 {
                return None;
            }
            let sec: i64 = s.get(17..19)?.parse().ok()?;
            if !(0..=59).contains(&sec) {
                return None;
            }
            (hour, min, sec, &s[19..])
        } else {
            (hour, min, 0, &s[16..])
        }
    };

    let mut frac = 0.0f64;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits_len == 0 {
            return None;
        }
        let frac_str = &after_dot[..digits_len.min(9)];
        let num = frac_str.parse::<u64>().ok()?;
        frac = (num as f64) / 10f64.powi(frac_str.len() as i32);
        rest = &after_dot[digits_len..];
    }

    if rest.is_empty() {
        #[cfg(unix)]
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            tm.tm_year = (year - 1900) as libc::c_int;
            tm.tm_mon = (month - 1) as libc::c_int;
            tm.tm_mday = day as libc::c_int;
            tm.tm_hour = hour as libc::c_int;
            tm.tm_min = min as libc::c_int;
            tm.tm_sec = sec as libc::c_int;
            tm.tm_isdst = -1;
            let t = libc::mktime(&mut tm);
            if t != -1 {
                return Some((t as f64) + frac);
            }
        }
        let days = days_from_civil(year, month, day);
        let secs = days * 86400 + hour * 3600 + min * 60 + sec;
        return Some((secs as f64) + frac);
    }

    let tz_offset_secs: i64 = if rest == "Z" || rest == "z" {
        0
    } else if rest.starts_with('+') || rest.starts_with('-') {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let tz = &rest[1..];
        let (hh, mm, ss) = if tz.len() == 8 && tz.as_bytes()[2] == b':' && tz.as_bytes()[5] == b':'
        {
            (
                tz[0..2].parse::<i64>().ok()?,
                tz[3..5].parse::<i64>().ok()?,
                tz[6..8].parse::<i64>().ok()?,
            )
        } else if tz.len() == 5 && tz.as_bytes()[2] == b':' {
            (
                tz[0..2].parse::<i64>().ok()?,
                tz[3..5].parse::<i64>().ok()?,
                0,
            )
        } else if tz.len() == 4 && tz.bytes().all(|c| c.is_ascii_digit()) {
            (
                tz[0..2].parse::<i64>().ok()?,
                tz[2..4].parse::<i64>().ok()?,
                0,
            )
        } else if tz.len() == 2 && tz.bytes().all(|c| c.is_ascii_digit()) {
            (tz[0..2].parse::<i64>().ok()?, 0, 0)
        } else {
            return None;
        };
        if !(0..=23).contains(&hh) || !(0..=59).contains(&mm) || !(0..=59).contains(&ss) {
            return None;
        }
        sign * (hh * 3600 + mm * 60 + ss)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days * 86400 + hour * 3600 + min * 60 + sec - tz_offset_secs;
    Some((secs as f64) + frac)
}

fn format_schema_repr(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(s)) => py_repr(s),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Bool(false)) => "False".to_string(),
        Some(other) => other.to_string(),
    }
}

pub fn coerce_index(
    data: Option<&Value>,
    source: &str,
    now: f64,
    mine: &str,
) -> Option<RemoteIndex> {
    let obj = data?.as_object()?;
    if obj.get("schema").and_then(|v| v.as_u64()) != Some(SCHEMA) {
        eprintln!(
            "cw sessions: skipping {source}: unknown schema {}",
            format_schema_repr(obj.get("schema"))
        );
        return None;
    }
    if obj.get("machine_id").and_then(|v| v.as_str()) == Some(mine) {
        return None;
    }
    let Some(generated) = obj
        .get("generated_at")
        .and_then(|v| v.as_str())
        .and_then(parse_generated_at)
    else {
        eprintln!("cw sessions: skipping {source}: unreadable generated_at");
        return None;
    };

    let age = now - generated;
    if age > STALE_MACHINE_SECONDS {
        let days = (age / 86400.0).floor() as i64;
        eprintln!("cw sessions: skipping {source}: index is {days} days old");
        return None;
    }

    let machine = obj
        .get("machine")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            let base = Path::new(source)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(source);
            base.strip_suffix(".json").unwrap_or(source).to_string()
        });

    let cw_version = obj
        .get("cw_version")
        .and_then(|v| v.as_str())
        .unwrap_or("?")
        .to_string();

    let mut sessions_out = Vec::new();
    if let Some(raw) = obj.get("sessions").and_then(|v| v.as_array()) {
        for s in raw {
            let Some(so) = s.as_object() else {
                continue;
            };
            let (Some(tool), Some(sid)) = (
                so.get("tool").and_then(|v| v.as_str()),
                so.get("id").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            if !TOOLS.contains(&tool) || sid.is_empty() {
                continue;
            }
            let title = so
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("(no title)")
                .to_string();
            let cwd = so
                .get("cwd")
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_string();
            let ts = so.get("ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
            sessions_out.push(RemoteSession {
                tool: tool.to_string(),
                id: sid.to_string(),
                title,
                cwd,
                ts,
                machine: machine.clone(),
                ssh: None,
            });
        }
    }

    Some(RemoteIndex {
        machine,
        machine_id: obj
            .get("machine_id")
            .and_then(|v| v.as_str())
            .map(ToString::to_string),
        cw_version,
        path: source.to_string(),
        generated_at: generated,
        sessions: sessions_out,
        ssh: None,
        notes: None,
    })
}

pub fn read_remote_indexes(paths: &StorePaths, now: f64) -> Vec<RemoteIndex> {
    if !paths.machines_dir.is_dir() {
        return Vec::new();
    }
    let mine = machine_id(paths);
    let Ok(rd) = fs::read_dir(&paths.machines_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();

    let mut found = Vec::new();
    for name in names {
        let p = paths.machines_dir.join(&name);
        let source = p.to_string_lossy().into_owned();
        let data = read_json(&p);
        if let Some(idx) = coerce_index(data.as_ref(), &source, now, &mine) {
            found.push(idx);
        }
    }
    found
}

pub fn remote_sessions(
    indexes: &[RemoteIndex],
    local_keys: &HashSet<(String, String)>,
) -> Vec<RemoteSession> {
    let mut by_key: HashMap<(String, String), RemoteSession> = HashMap::new();
    for index in indexes {
        for s in &index.sessions {
            let key = (s.tool.clone(), s.id.clone());
            if local_keys.contains(&key) {
                continue;
            }
            let mut cand = s.clone();
            cand.machine = index.machine.clone();
            if index.ssh.is_some() {
                cand.ssh = index.ssh.clone();
            }
            let replace = match by_key.get(&key) {
                None => true,
                Some(old) => (-cand.ts, &cand.machine) < (-old.ts, &old.machine),
            };
            if replace {
                by_key.insert(key, cand);
            }
        }
    }
    let mut out: Vec<RemoteSession> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        b.ts.partial_cmp(&a.ts)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.machine.cmp(&b.machine))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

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

fn is_cmd_safe(w: &str) -> bool {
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

fn overview(paths: &StorePaths, targets: &[String]) -> i32 {
    let now = now_epoch_secs();
    let light = gather_light_records(paths, None, false);
    let newest_local = light.iter().map(|r| r.ts).fold(0.0f64, f64::max);

    struct Row {
        label: &'static str,
        name: String,
        version: String,
        count: usize,
        ts: f64,
        age: Option<f64>,
        via: String,
    }

    let mut rows = vec![Row {
        label: "this machine",
        name: machine_name(),
        version: VERSION.to_string(),
        count: light.len(),
        ts: newest_local,
        age: None,
        via: String::new(),
    }];

    let sync_line = if paths.machines_dir.is_dir() {
        format!(
            "sync dir  {} -- this machine's index is published there",
            paths.machines_dir.display()
        )
    } else {
        format!(
            "sync dir  {} -- not set up (mkdir it and sync it to publish this machine's index)",
            paths.machines_dir.display()
        )
    };

    let mut remotes = read_remote_indexes(paths, now);
    if !targets.is_empty() {
        let empty = HashSet::new();
        remotes.extend(pull_remote_indexes(
            paths,
            targets,
            15,
            "cw machines",
            &empty,
        ));
    } else {
        let skip: HashSet<String> = remotes.iter().map(|i| i.machine.clone()).collect();
        remotes.extend(remembered_indexes(paths, "cw machines", &skip));
    }

    for idx in &remotes {
        let via = match idx.ssh {
            Some(ref t) => format!("ssh {t}"),
            None => "sync dir".to_string(),
        };
        let newest = idx.sessions.iter().map(|s| s.ts).fold(0.0f64, f64::max);
        let age = now - idx.generated_at;
        rows.push(Row {
            label: "",
            name: idx.machine.clone(),
            version: idx.cw_version.clone(),
            count: idx.sessions.len(),
            ts: newest,
            age: Some(age),
            via,
        });
    }

    let w_name = rows.iter().map(|r| r.name.len()).max().unwrap_or(0);
    let w_ver = rows.iter().map(|r| r.version.len()).max().unwrap_or(0);
    for r in &rows {
        let plural = if r.count != 1 { "s" } else { " " };
        let newest = if r.ts > 0.0 {
            relative_time(r.ts, now)
        } else {
            "-".to_string()
        };
        let mut line = format!(
            "{:<13} {:<w_name$}  cw {:<w_ver$}  {:>5} session{plural}  newest {newest}",
            r.label, r.name, r.version, r.count
        );
        if !r.via.is_empty() {
            let fresh = match r.age {
                Some(a) if a < 60.0 => "just now".to_string(),
                Some(a) => relative_time(now - a, now),
                None => "?".to_string(),
            };
            line.push_str(&format!("  (index {fresh}, {})", r.via));
        }
        println!("{line}");
    }
    println!("{sync_line}");

    if rows.len() == 1 && !targets.is_empty() {
        println!(
            "none of {} answered -- remembered machines are left out when targets are named; plain `cw machines` shows them",
            targets.join(", ")
        );
    } else if rows.len() == 1 && !known_targets(paths).is_empty() {
        println!(
            "none of the remembered machines answered (see above); `cw machines --forget <target>` drops one for good"
        );
    } else if rows.len() == 1 {
        println!(
            "no other machines yet -- `cw machines <ssh-destination>...` checks some, and remembers the ones that answer"
        );
    } else {
        let mut cmd = vec![
            "cw".to_string(),
            "sessions".to_string(),
            "--machines".to_string(),
        ];
        cmd.extend(targets.iter().cloned());
        println!(
            "`{}` lists their sessions; `cw resume <N>` on one opens it there over ssh",
            cmd.join(" ")
        );
        if !targets.is_empty() {
            println!(
                "these targets are remembered: plain `cw machines` and `cw sessions --machines` include them from now on"
            );
        }
    }
    0
}

pub fn cmd_machines(paths: &StorePaths, args: &[String]) -> i32 {
    if args.first().map(String::as_str) == Some("update") {
        return cmd_machines_update(paths, &args[1..]);
    }
    if args.first().map(String::as_str) == Some("--forget") {
        let names = &args[1..];
        if names.is_empty() {
            let rem = known_targets(paths);
            let shown = if rem.is_empty() {
                "none".to_string()
            } else {
                rem.join(", ")
            };
            eprintln!("cw machines: --forget takes the ssh targets to drop (remembered: {shown})");
            return 2;
        }
        let missing = forget_targets(paths, names);
        for name in &missing {
            eprintln!("cw machines: {name} was not remembered");
        }
        return if missing.is_empty() { 0 } else { 1 };
    }
    if args.len() == 1 && args[0] == "--notes" {
        #[cfg(feature = "vault")]
        let notes = paths
            .vault_dir
            .as_deref()
            .map(note::export_notes)
            .unwrap_or_default();
        #[cfg(not(feature = "vault"))]
        let notes: Vec<Value> = Vec::new();
        let payload = json!({
            "schema": SCHEMA,
            "machine": machine_name(),
            "machine_id": machine_id(paths),
            "notes": notes,
        });
        if let Ok(s) = serde_json::to_string(&payload) {
            println!("{s}");
        }
        return 0;
    }

    let as_json = args.iter().any(|a| a == "--json");
    let targets: Vec<String> = args.iter().filter(|a| *a != "--json").cloned().collect();
    if let Some(bad) = targets.iter().find(|a| a.starts_with('-')) {
        eprintln!("cw machines: unknown option '{bad}'");
        return 2;
    }
    if as_json && !targets.is_empty() {
        eprintln!(
            "cw machines: --json prints this machine's index; ssh targets are for the overview"
        );
        return 2;
    }
    if as_json || (targets.is_empty() && !std::io::stdout().is_terminal()) {
        if let Ok(s) = serde_json::to_string(&own_index(paths)) {
            println!("{s}");
        }
        return 0;
    }
    overview(paths, &targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir_for(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "cw_machines_{label}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitize_and_machine_id_stable() {
        assert_eq!(
            sanitize_machine_name("Hunt's MacBook Pro"),
            "Hunt-s-MacBook-Pro"
        );
        assert_eq!(sanitize_machine_name("lab / tmp"), "lab---tmp");
        assert_eq!(sanitize_machine_name("###"), "machine");
        assert_eq!(sanitize_machine_name(""), "machine");

        let home = temp_dir_for("id");
        let paths = StorePaths::for_home(&home);
        let first = machine_id(&paths);
        assert_eq!(first.len(), 32);
        assert!(first
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(machine_id(&paths), first);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn write_own_index_and_coerce_contract() {
        let home = temp_dir_for("idx");
        let paths = StorePaths::for_home(&home);

        // No machines dir -> no-op
        let r1 = LightRecord::new("claude", "s1", 50.0);
        assert!(write_own_index(&paths, std::slice::from_ref(&r1)).is_none());
        assert!(!paths.machines_dir.exists());

        // With machines dir -> writes atomic index
        fs::create_dir_all(&paths.machines_dir).unwrap();
        let written = write_own_index(&paths, &[r1]).unwrap();
        assert_eq!(written, own_index_path(&paths));
        let raw = read_json(&written).unwrap();
        let mine = machine_id(&paths);
        let now = now_epoch_secs();

        // Own file is skipped silently
        assert!(coerce_index(Some(&raw), "own.json", now, &mine).is_none());

        // Foreign file with fresh timestamp succeeds; bad rows dropped
        let foreign = json!({
            "schema": 1,
            "machine": "",
            "machine_id": "other-machine",
            "generated_at": local_iso_seconds_now(),
            "cw_version": "0.1.0",
            "sessions": [
                "bad",
                {"tool": "claude"},
                {"tool": "codex", "id": "ok1", "title": 7, "cwd": null, "ts": "x"},
                {"tool": "kimi", "id": "ok2", "title": "real", "cwd": "/w", "ts": 5}
            ]
        });
        let idx = coerce_index(Some(&foreign), "box.json", now, &mine).unwrap();
        assert_eq!(idx.machine, "box");
        assert_eq!(idx.sessions.len(), 2);
        assert_eq!(idx.sessions[0].title, "(no title)");
        assert_eq!(idx.sessions[0].cwd, "?");
        assert_eq!(idx.sessions[0].ts, 0.0);
        assert_eq!(idx.sessions[1].id, "ok2");

        // Stale boundary (> 14d fails, <= 14d passes)
        assert!(coerce_index(
            Some(&foreign),
            "stale.json",
            now + STALE_MACHINE_SECONDS + 1.0,
            &mine
        )
        .is_none());
        assert!(coerce_index(
            Some(&foreign),
            "edge.json",
            now + STALE_MACHINE_SECONDS - 5.0,
            &mine
        )
        .is_some());

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn remote_sessions_coalesce_and_tiebreak() {
        let idx1 = RemoteIndex {
            machine: "zulu".into(),
            machine_id: Some("m1".into()),
            cw_version: "1".into(),
            path: "z.json".into(),
            generated_at: 100.0,
            sessions: vec![
                RemoteSession {
                    tool: "claude".into(),
                    id: "shared".into(),
                    title: "t".into(),
                    cwd: "/w".into(),
                    ts: 10.0,
                    machine: "zulu".into(),
                    ssh: None,
                },
                RemoteSession {
                    tool: "claude".into(),
                    id: "b".into(),
                    title: "tb".into(),
                    cwd: "/w".into(),
                    ts: 5.0,
                    machine: "zulu".into(),
                    ssh: None,
                },
                RemoteSession {
                    tool: "claude".into(),
                    id: "a".into(),
                    title: "ta".into(),
                    cwd: "/w".into(),
                    ts: 5.0,
                    machine: "zulu".into(),
                    ssh: None,
                },
            ],
            ssh: None,
            notes: None,
        };
        let idx2 = RemoteIndex {
            machine: "alfa".into(),
            machine_id: Some("m2".into()),
            cw_version: "1".into(),
            path: "a.json".into(),
            generated_at: 100.0,
            sessions: vec![
                RemoteSession {
                    tool: "claude".into(),
                    id: "shared".into(),
                    title: "t".into(),
                    cwd: "/w".into(),
                    ts: 99.0,
                    machine: "alfa".into(),
                    ssh: None,
                },
                RemoteSession {
                    tool: "claude".into(),
                    id: "local".into(),
                    title: "loc".into(),
                    cwd: "/w".into(),
                    ts: 200.0,
                    machine: "alfa".into(),
                    ssh: None,
                },
            ],
            ssh: Some("alfa-ssh".into()),
            notes: None,
        };
        let mut local = HashSet::new();
        local.insert(("claude".to_string(), "local".to_string()));
        let merged = remote_sessions(&[idx1, idx2], &local);
        let ids: Vec<(&str, &str)> = merged
            .iter()
            .map(|s| (s.id.as_str(), s.machine.as_str()))
            .collect();
        assert_eq!(ids, vec![("shared", "alfa"), ("a", "zulu"), ("b", "zulu")]);
        assert_eq!(merged[0].ssh.as_deref(), Some("alfa-ssh"));
    }

    #[test]
    fn remote_command_quoting_and_cmd_safety() {
        let cmd_posix = remote_resume_command("codex", "r1", &["hi there".into()], false).unwrap();
        assert!(cmd_posix.starts_with("sh -c "));
        assert!(cmd_posix.contains("resume codex r1"));

        assert!(remote_resume_command("codex", "r1", &[], true)
            .unwrap()
            .contains(r#""%USERPROFILE%\.local\bin\cw.cmd" resume codex r1"#));
        assert!(remote_resume_command("codex", "r1", &["bad & arg".into()], true).is_none());
    }
}
