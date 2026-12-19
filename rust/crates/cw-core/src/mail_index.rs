//! Build and refresh the mail index from MBOX files, which are only ever read.
use crate::mail::{folder, han_runs, os_error, sql_error, status, J};
use crate::mail_mime::{html_unescape, parse_message, parsedate_to_datetime, py_strip};
use regex::Regex;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

const CREATE_CONTENT: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS content USING
    fts5(subject,sender,recipients,attachments,body,han)";

const SCHEMA: &str = "
            CREATE TABLE IF NOT EXISTS roots(path PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS fingerprints(path PRIMARY KEY, digest BLOB);
            CREATE TABLE IF NOT EXISTS boxes(path PRIMARY KEY, size, modified);
            CREATE TABLE IF NOT EXISTS copies(path, offset, id, PRIMARY KEY(path, offset));
            CREATE INDEX IF NOT EXISTS by_id ON copies(id);
            CREATE TABLE IF NOT EXISTS messages(id TEXT PRIMARY KEY, stamp, date, parent);
            CREATE INDEX IF NOT EXISTS replies ON messages(parent);
        ";

/// File size and modification time in nanoseconds, like `os.stat`.
pub type Signature = (i64, i64);

pub fn signature(path: &str) -> Result<Signature, String> {
    let meta = fs::metadata(path).map_err(|e| os_error(&e, Path::new(path)))?;
    Ok(meta_signature(&meta))
}

pub fn meta_signature(meta: &fs::Metadata) -> Signature {
    let ns = match meta.modified().map(|t| t.duration_since(UNIX_EPOCH)) {
        Ok(Ok(d)) => d.as_nanos() as i64,
        Ok(Err(e)) => -(e.duration().as_nanos() as i64),
        Err(_) => 0,
    };
    (meta.len() as i64, ns)
}

/// `mail.database(write=True)`: create the folder and schema, then open for writing.
pub fn open_write() -> Result<Connection, String> {
    let folder = folder();
    if !folder.is_dir() {
        if let Some(parent) = folder.parent() {
            fs::create_dir_all(parent).map_err(|e| os_error(&e, parent))?;
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        if let Err(e) = builder.create(&folder) {
            if !folder.is_dir() {
                return Err(os_error(&e, &folder));
            }
        }
    }
    let path = fs::canonicalize(&folder)
        .map_err(|e| os_error(&e, &folder))?
        .join("index.sqlite3");
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
    let db = Connection::open_with_flags(&path, flags).map_err(sql_error)?;
    db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
        .map_err(sql_error)?;
    db.execute_batch(SCHEMA).map_err(sql_error)?;
    db.execute_batch(CREATE_CONTENT).map_err(sql_error)?;
    db.execute_batch(crate::mail_documents::SCHEMA)
        .map_err(sql_error)?;
    Ok(db)
}

fn read_error(e: std::io::Error, path: &str) -> String {
    os_error(&e, Path::new(path))
}

/// `mail.records()`: split an MBOX stream into `(offset, message)` pairs at lines
/// starting with `From `. `each` returns `false` to stop early.
pub fn records<R: BufRead>(
    stream: &mut R,
    mut pos: u64,
    path: &str,
    mut each: impl FnMut(u64, Vec<u8>) -> Result<bool, String>,
) -> Result<(), String> {
    let mut offset = 0u64;
    let mut data = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = stream
            .read_until(b'\n', &mut line)
            .map_err(|e| read_error(e, path))?;
        if n == 0 {
            break;
        }
        pos += n as u64;
        if line.starts_with(b"From ") {
            if !data.is_empty() && !each(offset, std::mem::take(&mut data))? {
                return Ok(());
            }
            offset = pos - n as u64;
        } else {
            data.extend_from_slice(&line);
        }
    }
    if !data.is_empty() {
        each(offset, data)?;
    }
    Ok(())
}

/// Read the single message stored at `offset`.
pub fn record_at(
    file: &mut File,
    offset: u64,
    path: &str,
) -> Result<Option<(u64, Vec<u8>)>, String> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| read_error(e, path))?;
    let mut reader = BufReader::new(file);
    let mut found = None;
    records(&mut reader, offset, path, |at, data| {
        found = Some((at, data));
        Ok(false)
    })?;
    Ok(found)
}

fn starts_with_from(file: &mut File, path: &str) -> Result<bool, String> {
    let mut head = Vec::with_capacity(5);
    file.take(5)
        .read_to_end(&mut head)
        .map_err(|e| read_error(e, path))?;
    Ok(head == b"From ")
}

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn encoded_block() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?m)^(?:[A-Za-z0-9+/]{64,80}={0,2}\r?\n){8,}(?:[A-Za-z0-9+/]{2,80}={1,2}\r?$)?",
        )
        .unwrap()
    })
}

/// ASCII words directly next to a CJK character, which unicode61 would not split.
fn mixed_words(field: &str) -> Vec<&str> {
    let cjk = |c: Option<char>| c.is_some_and(|c| ('\u{3400}'..='\u{9fff}').contains(&c));
    let mut out = Vec::new();
    let bytes = field.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if cjk(field[..start].chars().next_back()) || cjk(field[i..].chars().next()) {
            out.push(&field[start..i]);
        }
    }
    out
}

/// The stamp column: a float for parsed dates, integer 0 otherwise.
fn stamp(db: &Connection, date: &str) -> rusqlite::types::Value {
    let Some(parsed) = parsedate_to_datetime(date) else {
        return 0i64.into();
    };
    if let Some(ts) = parsed.utc_timestamp() {
        return ts.into();
    }
    if cfg!(unix) {
        return parsed.local_timestamp().map_or(0i64.into(), Into::into);
    }
    let local: Option<i64> = db
        .query_row("SELECT unixepoch(?,'utc')", [parsed.local_text()], |r| {
            r.get(0)
        })
        .ok()
        .flatten();
    match local {
        Some(ts) => (ts as f64).into(),
        None => 0i64.into(),
    }
}

/// `mail.insert()`.
pub fn insert(db: &Connection, path: &str, offset: u64, mut data: Vec<u8>) -> Result<(), String> {
    let msg = parse_message(&mut data);
    let header_id = msg.header("Message-ID");
    let mid = match py_strip(&header_id) {
        "" => sha256_hex(&data),
        id => id.to_string(),
    };
    db.execute(
        "INSERT INTO copies VALUES(?,?,?)",
        params![path, offset as i64, mid],
    )
    .map_err(sql_error)?;
    let known = db
        .query_row("SELECT 1 FROM messages WHERE id=?", [&mid], |_| Ok(()))
        .optional()
        .map_err(sql_error)?;
    if known.is_some() {
        return Ok(());
    }
    static REFS: OnceLock<Regex> = OnceLock::new();
    static TAGS: OnceLock<Regex> = OnceLock::new();
    let refs = REFS.get_or_init(|| Regex::new(r"<[^<>]+>").unwrap());
    let replying = match msg.header("In-Reply-To") {
        v if v.is_empty() => msg.header("References"),
        v => v,
    };
    let parent = refs
        .find_iter(&replying)
        .last()
        .map(|m| m.as_str().to_string());
    let date = msg.header("Date");
    let mut body = String::new();
    if let Some(part) = msg.body().filter(|p| p.has_headers()) {
        body = part.text();
        if part.content_type() == "text/html" {
            let tags = TAGS.get_or_init(|| Regex::new(r"<[^>]*>").unwrap());
            body = html_unescape(&tags.replace_all(&body, " "));
        }
    }
    let names: Vec<String> = msg.walk().into_iter().filter_map(|p| p.named()).collect();
    db.execute(
        "INSERT INTO messages VALUES(?,?,?,?)",
        params![mid, stamp(db, &date), date, parent],
    )
    .map_err(sql_error)?;
    let rowid = db.last_insert_rowid();
    let fields = [
        msg.header("Subject"),
        msg.header("From"),
        msg.header("To") + " " + &msg.header("Cc"),
        names.join("\n"),
        encoded_block()
            .replace_all(&body, "[encoded block omitted]\n")
            .into_owned(),
    ];
    let runs = han_runs(fields.iter().map(String::as_str));
    let mixed: Vec<&str> = fields.iter().flat_map(|f| mixed_words(f)).collect();
    db.execute(
        "INSERT INTO content(rowid,subject,sender,recipients,attachments,body,han) \
         VALUES(?,?,?,?,?,?,?)",
        params![
            rowid,
            fields[0],
            fields[1],
            fields[2],
            fields[3],
            fields[4],
            format!("{runs} {}", mixed.join(" "))
        ],
    )
    .map_err(sql_error)?;
    Ok(())
}

pub fn suffix(name: &str) -> &str {
    let stem = name.trim_start_matches('.');
    match stem.rfind('.') {
        Some(i) => &stem[i..],
        None => "",
    }
}

/// `mail.boxes()`: MBOX files under a registered file or Thunderbird directory.
pub fn boxes(root: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let text = root.to_string_lossy().into_owned();
    if root.is_file() {
        let mut file = File::open(root).map_err(|e| os_error(&e, root))?;
        if !starts_with_from(&mut file, &text)? {
            return Err("Expected an MBOX file".into());
        }
        out.push(text);
        return Ok(());
    }
    for entry in fs::read_dir(root).map_err(|e| os_error(&e, root))? {
        let item = entry.map_err(|e| os_error(&e, root))?.path();
        let link = fs::symlink_metadata(&item).map_err(|e| os_error(&e, &item))?;
        if link.file_type().is_symlink() {
            continue;
        }
        let name = item
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if item.is_dir() && suffix(&name) == ".sbd" {
            boxes(&item, out)?;
        } else if item.is_file() && suffix(&name).to_lowercase() != ".msf" {
            let path = item.to_string_lossy().into_owned();
            let mut file = File::open(&item).map_err(|e| os_error(&e, &item))?;
            if starts_with_from(&mut file, &path)? {
                out.push(path);
            }
        }
    }
    Ok(())
}

/// `mail.repair_headers()`: reparse undated copies of an unversioned index.
fn repair_headers(db: &Connection) -> Result<(), String> {
    let mut stmt = db
        .prepare(
            "SELECT path,offset FROM copies JOIN messages USING(id)
                         WHERE stamp=0 ORDER BY path,offset",
        )
        .map_err(sql_error)?;
    let rows: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sql_error)?
        .collect::<Result<_, _>>()
        .map_err(sql_error)?;
    db.execute_batch(
        "DELETE FROM copies WHERE id IN (SELECT id FROM messages WHERE stamp=0);
         DELETE FROM content WHERE rowid IN (SELECT rowid FROM messages WHERE stamp=0);
         DELETE FROM messages WHERE stamp=0;",
    )
    .map_err(sql_error)?;
    for (path, offset) in rows {
        let mut file = File::open(&path).map_err(|e| os_error(&e, Path::new(&path)))?;
        file.seek(SeekFrom::Start(offset as u64))
            .map_err(|e| read_error(e, &path))?;
        if !starts_with_from(&mut file, &path)? {
            return Err(format!("Mailbox changed during repair: {path}"));
        }
        let (_, data) = record_at(&mut file, offset as u64, &path)?
            .ok_or_else(|| format!("Mailbox changed during repair: {path}"))?;
        insert(db, &path, offset as u64, data)?;
    }
    for (path, size, modified) in all_boxes(db)? {
        if signature(&path)? != (size, modified) {
            return Err(format!("Mailbox changed during repair: {path}"));
        }
    }
    Ok(())
}

pub fn all_boxes(db: &Connection) -> Result<Vec<(String, i64, i64)>, String> {
    let mut stmt = db.prepare("SELECT * FROM boxes").map_err(sql_error)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    Ok(rows)
}

/// `mail.fingerprint()`: SHA-256 of the first `length` bytes.
fn fingerprint(path: &str, mut length: u64) -> Result<Sha256, String> {
    let mut digest = Sha256::new();
    let mut file = File::open(path).map_err(|e| os_error(&e, Path::new(path)))?;
    let mut buf = vec![0u8; 1 << 20];
    while length > 0 {
        let want = length.min(buf.len() as u64) as usize;
        let n = file
            .read(&mut buf[..want])
            .map_err(|e| read_error(e, path))?;
        if n == 0 {
            return Err(format!("Mailbox truncated while indexing: {path}"));
        }
        digest.update(&buf[..n]);
        length -= n as u64;
    }
    Ok(digest)
}

/// `mail.append_records()`: index only the messages appended after `previous`.
fn append_records(
    db: &Connection,
    path: &str,
    previous: Signature,
    current: Signature,
    expected: Option<&Vec<u8>>,
) -> Result<bool, String> {
    let size = previous.0;
    let Some(expected) = expected.filter(|e| !e.is_empty()) else {
        return Ok(false);
    };
    if !(0 < size && size < current.0) {
        return Ok(false);
    }
    let mut digest = fingerprint(path, size as u64)?;
    if digest.clone().finalize().as_slice() != expected.as_slice() {
        return Ok(false);
    }
    let mut file = File::open(path).map_err(|e| os_error(&e, Path::new(path)))?;
    file.seek(SeekFrom::Start(size as u64 - 1))
        .map_err(|e| read_error(e, path))?;
    let mut head = Vec::new();
    (&mut file)
        .take(6)
        .read_to_end(&mut head)
        .map_err(|e| read_error(e, path))?;
    if head != b"\nFrom " {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(size as u64))
        .map_err(|e| read_error(e, path))?;
    {
        let mut reader = BufReader::new(&mut file);
        records(&mut reader, size as u64, path, |offset, data| {
            insert(db, path, offset, data)?;
            Ok(true)
        })?;
    }
    file.seek(SeekFrom::Start(size as u64))
        .map_err(|e| read_error(e, path))?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).map_err(|e| read_error(e, path))?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    let digest = digest.finalize().to_vec();
    db.execute(
        "UPDATE fingerprints SET digest=? WHERE path=?",
        params![digest, path],
    )
    .map_err(sql_error)?;
    db.execute(
        "UPDATE boxes SET size=?,modified=? WHERE path=?",
        params![current.0, current.1, path],
    )
    .map_err(sql_error)?;
    Ok(true)
}

fn verify_signature(path: &str, expected: Signature) -> Result<(), String> {
    if signature(path)? != expected {
        return Err(format!("Mailbox changed during indexing: {path}. Retry."));
    }
    Ok(())
}

fn index_mailbox(db: &Connection, path: &str) -> Result<(), String> {
    let file = File::open(path).map_err(|e| os_error(&e, Path::new(path)))?;
    let mut reader = BufReader::new(file);
    records(&mut reader, 0, path, |offset, data| {
        insert(db, path, offset, data)?;
        Ok(true)
    })
}

fn user_version(db: &Connection) -> Result<i64, String> {
    db.query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(sql_error)
}

/// `mail.index()`.
pub fn index(db: &Connection, attachments: bool) -> Result<J, String> {
    let mut stmt = db.prepare("SELECT path FROM roots").map_err(sql_error)?;
    let roots: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .map_err(sql_error)?
        .collect::<Result<_, _>>()
        .map_err(sql_error)?;
    drop(stmt);
    if roots.is_empty() {
        return Err("Register a directory with cw mail add first".into());
    }
    let mut found = Vec::new();
    for root in &roots {
        boxes(Path::new(root), &mut found)?;
    }
    let paths: BTreeSet<String> = found.into_iter().collect();
    let mut stmt = db
        .prepare("PRAGMA table_info(content)")
        .map_err(sql_error)?;
    let columns: Vec<String> = stmt
        .query_map([], |r| r.get(1))
        .map_err(sql_error)?
        .collect::<Result<_, _>>()
        .map_err(sql_error)?;
    drop(stmt);
    if !columns.iter().any(|c| c == "han") {
        // Rebuild the original, unversioned cache while retaining registered sources.
        db.execute_batch(
            "DELETE FROM boxes; DELETE FROM copies; DELETE FROM messages; DROP TABLE content;",
        )
        .map_err(sql_error)?;
        db.execute_batch(CREATE_CONTENT).map_err(sql_error)?;
    }
    let old: HashMap<String, Signature> = all_boxes(db)?
        .into_iter()
        .map(|(p, s, m)| (p, (s, m)))
        .collect();
    let upgrade = !old.is_empty() && user_version(db)? == 0;
    let (mut changed, mut appended) = (0i64, 0i64);
    let mut stmt = db
        .prepare("SELECT path,digest FROM fingerprints")
        .map_err(sql_error)?;
    let hashes: HashMap<String, Vec<u8>> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default(),
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<_, _>>()
        .map_err(sql_error)?;
    drop(stmt);
    let all: BTreeSet<&String> = paths.iter().chain(old.keys()).collect();
    for path in all {
        let mut current = None;
        if paths.contains(path) {
            let sig = signature(path)?;
            current = Some(sig);
            if old.get(path) == Some(&sig) {
                if !hashes.contains_key(path) {
                    let digest = fingerprint(path, sig.0 as u64)?.finalize().to_vec();
                    verify_signature(path, sig)?;
                    db.execute(
                        "INSERT INTO fingerprints VALUES(?,?)",
                        params![path, digest],
                    )
                    .map_err(sql_error)?;
                }
                continue;
            }
            if let Some(prev) = old.get(path) {
                if append_records(db, path, *prev, sig, hashes.get(path))? {
                    verify_signature(path, sig)?;
                    changed += 1;
                    appended += 1;
                    continue;
                }
            }
        }
        changed += 1;
        db.execute("DELETE FROM fingerprints WHERE path=?", [path])
            .map_err(sql_error)?;
        // Refresh edited messages even when Thunderbird retains their Message-ID.
        db.execute(
            "DELETE FROM content WHERE rowid IN (
            SELECT m.rowid FROM copies c JOIN messages m ON m.id=c.id
            WHERE c.path=? AND NOT EXISTS
            (SELECT 1 FROM copies other WHERE other.id=c.id AND other.path<>c.path))",
            [path],
        )
        .map_err(sql_error)?;
        db.execute(
            "DELETE FROM messages WHERE id IN
            (SELECT id FROM copies WHERE path=?) AND rowid NOT IN (SELECT rowid FROM content)",
            [path],
        )
        .map_err(sql_error)?;
        db.execute("DELETE FROM copies WHERE path=?", [path])
            .map_err(sql_error)?;
        db.execute("DELETE FROM boxes WHERE path=?", [path])
            .map_err(sql_error)?;
        if let Some(sig) = current {
            index_mailbox(db, path)?;
            let digest = fingerprint(path, sig.0 as u64)?.finalize().to_vec();
            verify_signature(path, sig)?;
            db.execute(
                "INSERT INTO fingerprints VALUES(?,?)",
                params![path, digest],
            )
            .map_err(sql_error)?;
            db.execute(
                "INSERT INTO boxes VALUES(?,?,?)",
                params![path, sig.0, sig.1],
            )
            .map_err(sql_error)?;
        }
    }
    if upgrade {
        repair_headers(db)?;
    }
    db.execute_batch("PRAGMA user_version=1")
        .map_err(sql_error)?;
    let mut result = J::obj(vec![
        ("changed_mailboxes", J::Int(changed)),
        ("appended_mailboxes", J::Int(appended)),
    ]);
    if let J::Obj(items) = status(db)? {
        for (k, v) in items {
            result.push(&k, v);
        }
    }
    if attachments {
        let scanned = crate::mail_documents::update(db)?;
        result.push("scanned_messages", J::Int(scanned));
    }
    if changed > 0 || upgrade {
        // Keep cached text until reprocessed messages have relinked their files.
        db.execute_batch(
            "DELETE FROM passages WHERE rowid IN (SELECT rowid FROM documents
            WHERE NOT EXISTS (SELECT 1 FROM links WHERE links.digest=documents.digest));
            DELETE FROM documents WHERE NOT EXISTS
            (SELECT 1 FROM links WHERE links.digest=documents.digest);",
        )
        .map_err(sql_error)?;
    }
    if attachments {
        let mut stmt = db
            .prepare("SELECT state,count(*) FROM documents GROUP BY state")
            .map_err(sql_error)?;
        let states: Vec<(String, J)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    J::Int(r.get(1)?),
                ))
            })
            .map_err(sql_error)?
            .collect::<Result<_, _>>()
            .map_err(sql_error)?;
        result.push("documents", J::Obj(states));
    }
    Ok(result)
}

fn in_transaction<T>(db: &Connection, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    db.execute_batch("BEGIN").map_err(sql_error)?;
    match f() {
        Ok(v) => {
            db.execute_batch("COMMIT").map_err(sql_error)?;
            Ok(v)
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// `cw mail add PATH`.
pub fn add(source: &Path) -> Result<J, String> {
    let db = open_write()?;
    in_transaction(&db, || {
        let root = fs::canonicalize(source).map_err(|e| os_error(&e, source))?;
        if root.is_file() {
            boxes(&root, &mut Vec::new())?;
        } else if !root.is_dir() {
            return Err("Expected a Thunderbird directory".into());
        }
        let text = root.to_string_lossy().into_owned();
        db.execute("INSERT OR IGNORE INTO roots VALUES(?)", [&text])
            .map_err(sql_error)?;
        Ok(J::obj(vec![("registered", J::Str(text))]))
    })
}

/// `cw mail index [--attachments]`.
pub fn run_index(attachments: bool) -> Result<J, String> {
    let db = open_write()?;
    in_transaction(&db, || index(&db, attachments))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ascii_words_next_to_cjk() {
        assert_eq!(mixed_words("新版本SDK更新 abc 测x1 y"), vec!["SDK", "x1"]);
        assert_eq!(suffix("a.SBD"), ".SBD");
        assert_eq!(suffix(".sbd"), "");
        assert_eq!(suffix("x.tar.msf"), ".msf");
    }
}
