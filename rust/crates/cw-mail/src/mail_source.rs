//! Verified MBOX source access and local mail diagnostics.
use crate::mail::{open_read, os_error, sql_error, status, J};
use crate::mail_index::{boxes, meta_signature, record_at, sha256_hex, signature, Signature};
use crate::mail_mime::{parse_message, py_strip, Part};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `shutil.which`.
pub fn which(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        let raw = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        std::iter::once(String::new())
            .chain(raw.split(';').map(str::to_string))
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&paths) {
        for ext in &exts {
            let candidate = dir.join(format!("{name}{ext}"));
            let Ok(meta) = fs::metadata(&candidate) else {
                continue;
            };
            #[cfg(unix)]
            let runnable = {
                use std::os::unix::fs::PermissionsExt;
                meta.is_file() && meta.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let runnable = meta.is_file();
            if runnable {
                return Some(candidate);
            }
        }
    }
    None
}

fn message_id(msg: &Part, data: &[u8]) -> String {
    match py_strip(&msg.header("Message-ID")) {
        "" => sha256_hex(data),
        id => id.to_string(),
    }
}

/// `mail_source.source()`: the first copy whose mailbox is unchanged and whose
/// bytes still parse to the same message ID.
pub fn source(db: &Connection, mid: &str) -> Result<(J, Vec<u8>, Part), String> {
    let mut stmt = db
        .prepare(
            "SELECT path,offset,size,modified FROM copies JOIN boxes USING(path)
                         WHERE id=? ORDER BY path,offset",
        )
        .map_err(sql_error)?;
    let rows: Vec<(String, i64, i64, i64)> = stmt
        .query_map([mid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(sql_error)?
        .collect::<Result<_, _>>()
        .map_err(sql_error)?;
    let found = !rows.is_empty();
    for (path, offset, size, modified) in rows {
        let expected: Signature = (size, modified);
        let Ok(mut file) = File::open(&path) else {
            continue;
        };
        let current = |f: &File| f.metadata().map(|m| meta_signature(&m)).ok();
        if current(&file) != Some(expected) {
            continue;
        }
        let Ok(Some((actual, mut data))) = record_at(&mut file, offset as u64, &path) else {
            continue;
        };
        if actual != offset as u64 || current(&file) != Some(expected) {
            continue;
        }
        let msg = parse_message(&mut data);
        if message_id(&msg, &data) == mid {
            let location = J::obj(vec![
                ("id", J::str(mid)),
                ("mailbox", J::Str(path)),
                ("offset", J::Int(offset)),
            ]);
            return Ok((location, data, msg));
        }
    }
    if found {
        return Err(
            "No verified source copy. Check the mount and run cw mail index --attachments".into(),
        );
    }
    Err("Unknown message ID".into())
}

/// `mail_source.save()`: create a new file, never overwriting an existing one.
pub fn save(path: &Path, data: &[u8]) -> Result<String, String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).map_err(|e| os_error(&e, path))?;
    file.write_all(data).map_err(|e| os_error(&e, path))?;
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    Ok(absolute.to_string_lossy().into_owned())
}

/// `mail_source.attachments()`: parts with a filename or an attachment disposition.
pub fn attachments(msg: &Part) -> Vec<&Part> {
    msg.walk()
        .into_iter()
        .filter(|p| p.named().is_some() || p.is_attachment())
        .collect()
}

fn private_dir(parent: &Path) -> Result<PathBuf, String> {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ ((std::process::id() as u128) << 64);
    let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789_";
    for attempt in 0..100u128 {
        let mut n = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(attempt * 1442695040888963407);
        let mut name = String::from("tmp");
        for _ in 0..8 {
            name.push(alphabet[(n % alphabet.len() as u128) as usize] as char);
            n /= alphabet.len() as u128;
        }
        let dir = parent.join(name);
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(os_error(&e, &dir)),
        }
    }
    Err("No usable temporary directory".into())
}

/// `mail_source.locate()`.
pub fn locate(db: &Connection, mid: &str, eml: Option<&Path>, open: bool) -> Result<J, String> {
    let (mut result, data, msg) = source(db, mid)?;
    let listed = attachments(&msg)
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            J::obj(vec![
                ("number", J::Int(i as i64 + 1)),
                ("name", part.filename().map_or(J::Null, J::Str)),
                ("type", J::Str(part.content_type())),
            ])
        })
        .collect();
    result.push("attachments", J::List(listed));
    let viewer = if open { which("thunderbird") } else { None };
    if open && viewer.is_none() {
        return Err("Thunderbird not found. Use --eml PATH instead".into());
    }
    let mut target = eml.map(Path::to_path_buf);
    if viewer.is_some() && target.is_none() {
        let path: String = db
            .query_row("PRAGMA database_list", [], |r| r.get(2))
            .map_err(sql_error)?;
        let parent = Path::new(&path).parent().unwrap_or(Path::new("."));
        target = Some(private_dir(parent)?.join("message.eml"));
    }
    if let Some(target) = target {
        let saved = save(&target, &data)?;
        if let Some(viewer) = viewer {
            Command::new(viewer)
                .arg("-file")
                .arg(&saved)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        result.push("eml", J::Str(saved));
    }
    Ok(result)
}

/// `mail_source.extract()`: write a numbered attachment to a new file.
pub fn extract(db: &Connection, mid: &str, number: i64, output: &Path) -> Result<J, String> {
    let (_, _, msg) = source(db, mid)?;
    for (i, part) in attachments(&msg).into_iter().enumerate() {
        if i as i64 + 1 != number {
            continue;
        }
        let Some((data, damaged)) = part.decoded() else {
            return Err(
                "Multipart attachment. Export the containing email with locate --eml".into(),
            );
        };
        if damaged {
            return Err("Damaged Base64 attachment".into());
        }
        return Ok(J::obj(vec![
            ("output", J::Str(save(output, &data)?)),
            ("bytes", J::Int(data.len() as i64)),
            ("sha256", J::Str(sha256_hex(&data))),
        ]));
    }
    Err("Unknown attachment number. Run cw mail locate ID first".into())
}

/// `systemctl --user show UNIT -p FIELD --value`, or `unknown`.
pub fn unit_state(unit: &str, field: &str) -> String {
    let child = Command::new("systemctl")
        .args(["--user", "show", unit, "-p", field, "--value"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return "unknown".into();
    };
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return "unknown".into();
            }
        }
    }
    match child.wait_with_output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            match py_strip(&text) {
                "" => "unknown".into(),
                value => value.to_string(),
            }
        }
        _ => "unknown".into(),
    }
}

/// `mail_source.health()`: index integrity, source freshness and timer state.
pub fn health(db: &Connection) -> Result<J, String> {
    let index: String = db
        .query_row("PRAGMA database_list", [], |r| r.get(2))
        .map_err(sql_error)?;
    let index_bytes = fs::metadata(&index)
        .map_err(|e| os_error(&e, Path::new(&index)))?
        .len();
    let sqlite: String = db
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(sql_error)?;
    let timer = unit_state("crossweave-mail.timer", "ActiveState");
    let last_result = unit_state("crossweave-mail.service", "Result");
    let known: BTreeMap<String, Signature> = crate::mail_index::all_boxes(db)?
        .into_iter()
        .map(|(p, s, m)| (p, (s, m)))
        .collect();
    let mut stmt = db.prepare("SELECT path FROM roots").map_err(sql_error)?;
    let roots: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .map_err(sql_error)?
        .collect::<Result<_, _>>()
        .map_err(sql_error)?;
    let mut current: BTreeMap<String, Signature> = BTreeMap::new();
    let mut errors = Vec::new();
    for root in roots {
        let mut found = Vec::new();
        let scanned = boxes(Path::new(&root), &mut found);
        let mut failed = scanned.is_err();
        for path in found {
            match signature(&path) {
                Ok(sig) => {
                    current.insert(path, sig);
                }
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            errors.push(J::Str(root));
        }
    }
    let list = |items: Vec<&String>| J::List(items.into_iter().map(J::str).collect());
    let missing = list(known.keys().filter(|p| !current.contains_key(*p)).collect());
    let new = list(current.keys().filter(|p| !known.contains_key(*p)).collect());
    let changed = list(
        current
            .iter()
            .filter(|(p, s)| known.get(*p).is_some_and(|k| k != *s))
            .map(|e| e.0)
            .collect(),
    );
    let ok = !known.is_empty()
        && errors.is_empty()
        && current == known
        && sqlite == "ok"
        && timer == "active"
        && last_result == "success";
    let mut result = status(db)?;
    for (key, value) in [
        ("index", J::Str(index)),
        ("index_bytes", J::Int(index_bytes as i64)),
        ("sqlite", J::Str(sqlite)),
        ("timer", J::Str(timer)),
        ("last_result", J::Str(last_result)),
        ("unavailable", J::List(errors)),
        ("missing", missing),
        ("new", new),
        ("changed", changed),
        ("ok", J::Bool(ok)),
    ] {
        result.push(key, value);
    }
    Ok(result)
}

/// `cw doctor --mail`.
pub fn cmd_doctor_mail() -> u8 {
    match open_read().and_then(|db| health(&db)) {
        Ok(result) => {
            println!("{}", result.dumps(true));
            u8::from(result.get("ok") != Some(&J::Bool(true)))
        }
        Err(e) => {
            eprintln!("cw doctor --mail: {e}");
            1
        }
    }
}
