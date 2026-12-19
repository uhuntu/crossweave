//! Bounded local extraction of text from mail attachments.
use crate::mail::{han_runs, os_error, sql_error};
use crate::mail_index::{all_boxes, record_at, sha256_hex, signature, suffix};
use crate::mail_mime::{parse_message, py_isspace, py_splitlines};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const EXTENSIONS: [&str; 3] = [".pdf", ".docx", ".xlsx"];
const MAX_TEXT: usize = 200_000;
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS scanned(id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS documents(digest TEXT PRIMARY KEY, state TEXT);
CREATE VIRTUAL TABLE IF NOT EXISTS passages USING fts5(text, han);
CREATE TABLE IF NOT EXISTS links(id TEXT, filename TEXT, digest TEXT, PRIMARY KEY(id, filename, digest));
CREATE INDEX IF NOT EXISTS by_digest ON links(digest);
CREATE TRIGGER IF NOT EXISTS forget_document AFTER DELETE ON messages BEGIN
    DELETE FROM scanned WHERE id=old.id;
    DELETE FROM links WHERE id=old.id;
END;
";

/// Failures are recorded by the name of the Python exception they correspond to.
type Failure = &'static str;

fn take_chars(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// `ElementTree` `.text`: character data before the first child element.
fn et_text(node: roxmltree::Node) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_element() {
            break;
        }
        if child.is_text() {
            out.push_str(child.text().unwrap_or(""));
        }
    }
    out
}

/// `"".join(element.itertext())`.
fn itertext(node: roxmltree::Node) -> String {
    node.descendants()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect()
}

fn named<'a, 'b>(node: roxmltree::Node<'a, 'b>, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}

/// `strings[int(value)]` with Python's negative indexing.
fn shared(strings: &[String], value: &str) -> Result<String, Failure> {
    let index = crate::mail_mime::py_int(value).ok_or("ValueError")?;
    let len = strings.len() as i64;
    let index = if index < 0 { index + len } else { index };
    if !(0..len).contains(&index) {
        return Err("IndexError");
    }
    Ok(strings[index as usize].clone())
}

/// `mail_documents.office_text()` for `.docx` and `.xlsx`.
pub fn office_text(data: &[u8], extension: &str) -> Result<String, Failure> {
    static DOCX: OnceLock<Regex> = OnceLock::new();
    static XLSX: OnceLock<Regex> = OnceLock::new();
    let pattern = if extension == ".docx" {
        DOCX.get_or_init(|| Regex::new(r"^word/document\.xml$").unwrap())
    } else {
        XLSX.get_or_init(|| {
            Regex::new(r"^xl/(sharedStrings|worksheets/sheet[0-9]+)\.xml$").unwrap()
        })
    };
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).map_err(|_| "BadZipFile")?;
    let mut parts = Vec::new();
    let mut total = 0u64;
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i).map_err(|_| "BadZipFile")?;
        let name = entry.name().map_err(|_| "BadZipFile")?.to_string();
        if pattern.is_match(&name) {
            total += entry.size();
            parts.push((name, i));
        }
    }
    if total > 32 << 20 || parts.len() > 256 {
        return Err("ValueError");
    }
    parts.sort_by(|a, b| a.0.cmp(&b.0));
    let mut strings: Vec<String> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut size = 0usize;
    for (name, i) in parts {
        let mut xml = Vec::new();
        let mut entry = archive.by_index(i).map_err(|e| match e {
            zip::result::ZipError::UnsupportedArchive(_) => "NotImplementedError",
            _ => "BadZipFile",
        })?;
        entry.read_to_end(&mut xml).map_err(|_| "BadZipFile")?;
        if xml.windows(9).any(|w| w == b"<!DOCTYPE") || xml.contains(&0) {
            return Err("ValueError");
        }
        let text = std::str::from_utf8(xml.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&xml))
            .map_err(|_| "ParseError")?;
        let doc = roxmltree::Document::parse(text).map_err(|_| "ParseError")?;
        let root = doc.root_element();
        if extension != ".docx" && name == "xl/sharedStrings.xml" {
            strings = root
                .children()
                .filter(|n| named(*n, "si"))
                .map(itertext)
                .collect();
            continue;
        }
        let row_name = if extension == ".docx" { "p" } else { "row" };
        for row in root.descendants().skip(1).filter(|n| named(*n, row_name)) {
            let line = if extension == ".docx" {
                row.descendants()
                    .skip(1)
                    .filter(|n| named(*n, "t"))
                    .map(et_text)
                    .collect::<String>()
            } else {
                let mut cells: Vec<String> = Vec::new();
                for cell in row.children().filter(|n| named(*n, "c")) {
                    let mut value = cell
                        .children()
                        .find(|n| named(*n, "v"))
                        .map(et_text)
                        .unwrap_or_default();
                    match cell.attribute("t") {
                        Some("s") => value = shared(&strings, &value)?,
                        Some("inlineStr") => value = itertext(cell),
                        _ => {}
                    }
                    let kept = take_chars(&value, MAX_TEXT - size).to_string();
                    size += kept.chars().count() + 1;
                    cells.push(kept);
                    if size >= MAX_TEXT {
                        break;
                    }
                }
                cells.join(" ")
            };
            if extension == ".docx" {
                size += line.chars().count() + 1;
            }
            lines.push(line);
            if size >= MAX_TEXT {
                break;
            }
        }
        if size >= MAX_TEXT {
            break;
        }
    }
    Ok(take_chars(&lines.join("\n"), MAX_TEXT).to_string())
}

/// Run `pdftotext -l 100 - -` with a 15 second limit.
fn pdf_text(data: &[u8]) -> Result<String, Failure> {
    let mut child = Command::new("pdftotext")
        .args(["-l", "100", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "FileNotFoundError",
            std::io::ErrorKind::PermissionDenied => "PermissionError",
            _ => "OSError",
        })?;
    let mut stdin = child.stdin.take();
    let input = data.to_vec();
    let writer = std::thread::spawn(move || {
        if let Some(stdin) = stdin.as_mut() {
            let _ = stdin.write_all(&input);
        }
        drop(stdin);
    });
    let mut stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buf = [0u8; 65536];
        while let Some(Ok(n)) = stdout.as_mut().map(|s| s.read(&mut buf)) {
            if n == 0 {
                break;
            }
            let room = (MAX_TEXT * 4).saturating_sub(kept.len());
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
        kept
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer.join();
                let _ = reader.join();
                return Err("TimeoutExpired");
            }
            Err(_) => return Err("OSError"),
        }
    };
    let _ = writer.join();
    let output = reader.join().unwrap_or_default();
    if !status.success() {
        return Err("CalledProcessError");
    }
    Ok(take_chars(&String::from_utf8_lossy(&output), MAX_TEXT).to_string())
}

/// `mail_documents.extract()`: the state and the extracted text.
pub fn extract(data: &[u8], extension: &str) -> (String, String) {
    if data.is_empty() || data.len() > 20 << 20 {
        return ("skipped".into(), String::new());
    }
    let text = if extension == ".pdf" {
        pdf_text(data)
    } else {
        office_text(data, extension)
    };
    match text {
        // One malformed attachment must not roll back the whole mailbox.
        Err(name) => (name.into(), String::new()),
        Ok(text) => {
            let state = if text.trim_matches(py_isspace).is_empty() {
                "empty"
            } else {
                "indexed"
            };
            (state.into(), text.replace('\0', " "))
        }
    }
}

/// The suffix of the last component of a MIME filename, like `Path(name).suffix`.
fn name_suffix(name: &str) -> &str {
    let seps: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let last = name
        .split(seps)
        .rfind(|s| !s.is_empty())
        .unwrap_or("");
    if last == "." || last == ".." {
        return "";
    }
    suffix(last)
}

/// `mail_documents.update()`: index attachment text for unscanned messages.
pub fn update(db: &Connection) -> Result<i64, String> {
    if crate::mail_source::which("pdftotext").is_none() {
        return Err("Install pdftotext for attachment indexing".into());
    }
    let mut stmt = db
        .prepare(
            "SELECT m.id, attachments FROM messages m JOIN content c
        ON m.rowid=c.rowid WHERE attachments<>'' AND NOT EXISTS
        (SELECT 1 FROM scanned WHERE scanned.id=m.id)",
        )
        .map_err(sql_error)?;
    let pending: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sql_error)?
        .collect::<Result<_, _>>()
        .map_err(sql_error)?;
    drop(stmt);
    let mut count = 0;
    for (mid, names) in pending {
        let wanted = py_splitlines(&names).iter().any(|name| {
            let lower = name.to_lowercase();
            EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
        });
        if !wanted {
            continue;
        }
        let (path, offset): (String, i64) = db
            .query_row(
                "SELECT path,offset FROM copies WHERE id=? LIMIT 1",
                [&mid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(sql_error)?;
        let mut file = File::open(&path).map_err(|e| os_error(&e, Path::new(&path)))?;
        let (_, mut data) = record_at(&mut file, offset as u64, &path)?
            .ok_or_else(|| format!("Mailbox changed during extraction: {path}"))?;
        let msg = parse_message(&mut data);
        for part in msg.walk() {
            let name = part.filename().unwrap_or_default();
            let extension = name_suffix(&name).to_lowercase();
            if !EXTENSIONS.contains(&extension.as_str()) {
                continue;
            }
            let payload = part.decoded().map(|d| d.0).unwrap_or_default();
            let digest = sha256_hex(&[extension.as_bytes(), &payload].concat());
            let known = db
                .query_row("SELECT 1 FROM documents WHERE digest=?", [&digest], |_| {
                    Ok(())
                })
                .optional()
                .map_err(sql_error)?;
            if known.is_none() {
                let (state, text) = extract(&payload, &extension);
                db.execute("INSERT INTO documents VALUES(?,?)", params![digest, state])
                    .map_err(sql_error)?;
                if state == "indexed" {
                    let rowid = db.last_insert_rowid();
                    db.execute(
                        "INSERT INTO passages(rowid,text,han) VALUES(?,?,?)",
                        params![rowid, text, han_runs([text.as_str()])],
                    )
                    .map_err(sql_error)?;
                }
            }
            db.execute(
                "INSERT OR IGNORE INTO links VALUES(?,?,?)",
                params![mid, name, digest],
            )
            .map_err(sql_error)?;
        }
        db.execute("INSERT INTO scanned VALUES(?)", [&mid])
            .map_err(sql_error)?;
        count += 1;
    }
    for (path, size, modified) in all_boxes(db)? {
        if signature(&path)? != (size, modified) {
            return Err("Mailbox changed during extraction. Retry indexing.".into());
        }
    }
    Ok(count)
}
