//! Local Thunderbird MBOX index. Only the CLI updates the database; queries
//! and the MCP tools open it read-only.
use crate::mail_mime::py_strip;
use rusqlite::types::ValueRef;
use rusqlite::{params_from_iter, Connection, OpenFlags, Row};
use std::path::{Path, PathBuf};
use std::{env, io};

const HELP: &str = "cw mail status
cw mail search|timeline QUERY [--sender TEXT] [--recipient TEXT] [--since YYYY-MM-DD] [--before YYYY-MM-DD] [--attachment-type EXT]
cw mail attachments QUERY
cw mail related QUERY
cw mail read ID
cw mail thread ID
cw mail contacts NAME_OR_ADDRESS
cw mail locate ID [--eml PATH] [--open]
cw mail extract ID NUMBER OUTPUT
Use --limit N and --offset N to page results. Read offsets count characters.
cw mail add PATH | index [--attachments] | serve";

/// A JSON value that keeps key order, printed like Python's `json.dumps`.
#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn obj(items: Vec<(&str, J)>) -> J {
        J::Obj(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn str(s: impl Into<String>) -> J {
        J::Str(s.into())
    }

    pub fn get(&self, key: &str) -> Option<&J> {
        match self {
            J::Obj(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn push(&mut self, key: &str, value: J) {
        if let J::Obj(items) = self {
            items.push((key.to_string(), value));
        }
    }

    /// `json.dumps(value, ensure_ascii=False, indent=2)` when `pretty`, else
    /// `json.dumps(value, ensure_ascii=False)`.
    pub fn dumps(&self, pretty: bool) -> String {
        let mut out = String::new();
        self.write(&mut out, pretty, 0);
        out
    }

    fn write(&self, out: &mut String, pretty: bool, level: usize) {
        let newline = |out: &mut String, level: usize| {
            out.push('\n');
            out.push_str(&"  ".repeat(level));
        };
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Int(i) => out.push_str(&i.to_string()),
            J::Float(f) => out.push_str(&py_float(*f)),
            J::Str(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
            J::List(items) if items.is_empty() => out.push_str("[]"),
            J::Obj(items) if items.is_empty() => out.push_str("{}"),
            J::List(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(if pretty { "," } else { ", " });
                    }
                    if pretty {
                        newline(out, level + 1);
                    }
                    item.write(out, pretty, level + 1);
                }
                if pretty {
                    newline(out, level);
                }
                out.push(']');
            }
            J::Obj(items) => {
                out.push('{');
                for (i, (key, value)) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(if pretty { "," } else { ", " });
                    }
                    if pretty {
                        newline(out, level + 1);
                    }
                    out.push_str(&serde_json::to_string(key).unwrap_or_default());
                    out.push_str(": ");
                    value.write(out, pretty, level + 1);
                }
                if pretty {
                    newline(out, level);
                }
                out.push('}');
            }
        }
    }
}

fn py_float(f: f64) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        if f > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else if f.fract() == 0.0 && f.abs() < 1e16 {
        format!("{f:.1}")
    } else {
        format!("{f}")
    }
}

/// Convert each row into an ordered object, like `dict(sqlite3.Row)`.
pub fn rows(db: &Connection, sql: &str, args: &[rusqlite::types::Value]) -> Result<J, String> {
    let mut stmt = db.prepare(sql).map_err(sql_error)?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut found = stmt.query(params_from_iter(args)).map_err(sql_error)?;
    let mut out = Vec::new();
    while let Some(row) = found.next().map_err(sql_error)? {
        out.push(row_obj(row, &names)?);
    }
    Ok(J::List(out))
}

fn row_obj(row: &Row, names: &[String]) -> Result<J, String> {
    let mut item = Vec::with_capacity(names.len());
    for (i, name) in names.iter().enumerate() {
        let value = match row.get_ref(i).map_err(sql_error)? {
            ValueRef::Null => J::Null,
            ValueRef::Integer(v) => J::Int(v),
            ValueRef::Real(v) => J::Float(v),
            ValueRef::Text(t) => J::Str(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(b) => J::Str(String::from_utf8_lossy(b).into_owned()),
        };
        item.push((name.clone(), value));
    }
    Ok(J::Obj(item))
}

pub fn sql_error(e: rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg,
        other => other.to_string(),
    }
}

/// Format an OS error the way Python prints `OSError` for a path.
pub fn os_error(e: &io::Error, path: &Path) -> String {
    let text = e.to_string();
    let text = text.split(" (os error").next().unwrap_or(&text).to_string();
    match e.raw_os_error() {
        Some(code) => format!("[Errno {code}] {text}: '{}'", path.display()),
        None => text,
    }
}

fn resolve_home_dir() -> PathBuf {
    if let Some(h) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    if let Some(h) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    if let (Some(d), Some(p)) = (env::var_os("HOMEDRIVE"), env::var_os("HOMEPATH")) {
        let mut s = d;
        s.push(p);
        if !s.is_empty() {
            return PathBuf::from(s);
        }
    }
    PathBuf::from(".")
}

/// The index folder, `$XDG_CACHE_HOME/crossweave/mail`.
pub fn folder() -> PathBuf {
    env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_home_dir().join(".cache"))
        .join("crossweave")
        .join("mail")
}

/// `mail.database()`: open the index read-only.
pub fn open_read() -> Result<Connection, String> {
    let folder = folder();
    let path = std::fs::canonicalize(&folder)
        .unwrap_or(folder)
        .join("index.sqlite3");
    if !path.is_file() {
        return Err("Run cw mail add and cw mail index first".into());
    }
    Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql_error)
}

pub fn han() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"[\x{3400}-\x{9fff}\x{f900}-\x{faff}\x{20000}-\x{323af}]+").unwrap()
    })
}

pub fn han_runs<'a>(fields: impl IntoIterator<Item = &'a str>) -> String {
    let mut runs = Vec::new();
    for field in fields {
        for m in han().find_iter(field) {
            runs.push(
                m.as_str()
                    .chars()
                    .map(String::from)
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
    }
    runs.join(" ")
}

pub fn han_phrase(term: &str) -> Option<String> {
    let mut best: Option<&str> = None;
    for m in han().find_iter(term) {
        if best.is_none_or(|b| m.as_str().chars().count() > b.chars().count()) {
            best = Some(m.as_str());
        }
    }
    let run = best?;
    Some(format!(
        "han : \"{}\"",
        run.chars().map(String::from).collect::<Vec<_>>().join(" ")
    ))
}

fn is_word(term: &str) -> bool {
    !term.is_empty() && term.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn has_column(db: &Connection, table: &str, column: &str) -> Result<bool, String> {
    let mut stmt = db
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(sql_error)?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    Ok(names.iter().any(|n| n == column))
}

pub fn status(db: &Connection) -> Result<J, String> {
    let count = |sql: &str| {
        db.query_row(sql, [], |r| r.get::<_, i64>(0))
            .map_err(sql_error)
    };
    Ok(J::obj(vec![
        ("messages", J::Int(count("SELECT count(*) FROM messages")?)),
        ("mailboxes", J::Int(count("SELECT count(*) FROM boxes")?)),
    ]))
}

/// Search filters for `search` and `timeline`.
#[derive(Default, Clone)]
pub struct Filters {
    pub sender: String,
    pub recipient: String,
    pub since: String,
    pub before: String,
    pub attachment_type: String,
}

fn day_stamp(db: &Connection, day: &str) -> Result<i64, String> {
    db.query_row(
        "SELECT unixepoch(?1,'utc') WHERE date(?1,'+0 days')=?1",
        [day],
        |r| r.get(0),
    )
    .map_err(|_| format!("time data '{day}' does not match format '%Y-%m-%d'"))
}

fn attachment_search(db: &Connection, value: &str, limit: i64, offset: i64) -> Result<J, String> {
    if py_strip(value).is_empty() || value.chars().count() > 512 {
        return Err("Enter 1–512 characters".into());
    }
    let exists = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE name='passages'",
            [],
            |_| Ok(()),
        )
        .is_ok();
    if !exists {
        return Err("Run cw mail index --attachments first".into());
    }
    let (mut matches, mut literals) = (Vec::new(), Vec::new());
    for term in value
        .split(crate::mail_mime::py_isspace)
        .filter(|t| !t.is_empty())
    {
        if is_word(term) {
            matches.push(format!("text : \"{term}\""));
        } else {
            if let Some(phrase) = han_phrase(term) {
                matches.push(phrase);
            }
            literals.push(term.to_string());
        }
    }
    let mut clauses: Vec<&str> = literals
        .iter()
        .map(|_| "instr(lower(text),lower(?))>0")
        .collect();
    if !matches.is_empty() {
        clauses.insert(0, "passages MATCH ?");
        literals.insert(0, matches.join(" AND "));
    }
    let sql = format!(
        "SELECT m.id, date, subject, filename,
        substr(text,max(1,instr(lower(text),lower(?))-100),500) AS excerpt
        FROM passages JOIN documents d ON d.rowid=passages.rowid
        JOIN links l ON l.digest=d.digest JOIN messages m ON m.id=l.id
        JOIN content c ON c.rowid=m.rowid WHERE {} ORDER BY stamp DESC,m.id,filename,d.digest \
         LIMIT ? OFFSET ?",
        clauses.join(" AND ")
    );
    let first = value
        .split(crate::mail_mime::py_isspace)
        .find(|t| !t.is_empty())
        .unwrap_or("");
    let mut args: Vec<rusqlite::types::Value> = vec![first.to_string().into()];
    args.extend(literals.into_iter().map(Into::into));
    args.push(limit.clamp(1, 50).into());
    args.push(offset.max(0).into());
    rows(db, &sql, &args)
}

/// `mail.query()` for every read action.
pub fn query(
    action: &str,
    value: &str,
    limit: i64,
    offset: i64,
    filters: &Filters,
) -> Result<J, String> {
    let db = open_read()?;
    match action {
        "locate" => return crate::mail_source::locate(&db, value, None, false),
        "related" => return crate::mail_related::related(&db, value, limit, offset),
        "attachments" => return attachment_search(&db, value, limit, offset),
        "status" => return status(&db),
        _ => {}
    }
    let mut args: Vec<rusqlite::types::Value> = vec![value.to_string().into()];
    let mut prefix = "";
    let mut condition = "id=?".to_string();
    let mut order = "stamp DESC,id";
    match action {
        "search" | "timeline" => {
            if action == "timeline" {
                order = "stamp=0,stamp,id";
            }
            let terms: Vec<&str> = value
                .split(crate::mail_mime::py_isspace)
                .filter(|t| !t.is_empty())
                .collect();
            if terms.is_empty() || value.chars().count() > 512 {
                return Err("Enter 1–512 characters".into());
            }
            if !has_column(&db, "content", "han")? {
                return Err("Run cw mail index to upgrade the mail index".into());
            }
            let mut clauses = Vec::new();
            args.clear();
            for term in terms {
                if is_word(term) {
                    clauses.push("content MATCH ?".to_string());
                    args.push(format!("\"{term}\"").into());
                } else {
                    if let Some(phrase) = han_phrase(term) {
                        clauses.push("content MATCH ?".to_string());
                        args.push(phrase.into());
                    }
                    clauses.push(
                        "instr(lower(subject||' '||sender||' '||recipients||' '||attachments||' '\
                         ||body),lower(?))>0"
                            .to_string(),
                    );
                    args.push(term.to_string().into());
                }
            }
            for (field, text) in [
                ("sender", &filters.sender),
                ("recipients", &filters.recipient),
            ] {
                if !text.is_empty() {
                    clauses.push(format!("instr(lower({field}),lower(?))>0"));
                    args.push(text.clone().into());
                }
            }
            for (op, day) in [(">=", &filters.since), ("<", &filters.before)] {
                if !day.is_empty() {
                    clauses.push(format!("stamp<>0 AND stamp {op} ?"));
                    args.push(day_stamp(&db, day)?.into());
                }
            }
            if !filters.attachment_type.is_empty() {
                let ext = filters
                    .attachment_type
                    .trim_start_matches('.')
                    .to_lowercase();
                if !is_word(&ext) {
                    return Err("Expected a file extension".into());
                }
                clauses.push("instr(lower(attachments)||char(10),?||char(10))>0".to_string());
                args.push(format!(".{ext}").into());
            }
            condition = clauses.join(" AND ");
        }
        "contacts" => {
            let v = py_strip(value);
            if v.is_empty() || value.chars().count() > 512 {
                return Err("Enter a contact name or email address".into());
            }
            condition =
                "(instr(lower(sender),lower(?))>0 OR instr(lower(recipients),lower(?))>0)".into();
            args = vec![v.to_string().into(), v.to_string().into()];
        }
        "thread" => {
            prefix = "WITH RECURSIVE chain(key) AS (
                SELECT ? UNION SELECT parent FROM messages JOIN chain ON id=key WHERE parent IS NOT NULL
                UNION SELECT id FROM messages JOIN chain ON parent=key) ";
            condition = "id IN (SELECT key FROM chain)".into();
            order = "stamp,id";
        }
        "read" => {}
        _ => return Err(HELP.into()),
    }
    let length = if action == "read" { 12000 } else { 400 };
    let start = if action == "read" { offset.max(0) } else { 0 };
    let offset = if action == "read" { 0 } else { offset };
    let context = if action == "timeline" {
        "coalesce(parent,'') AS in_reply_to,
                CASE WHEN stamp=0 THEN '' ELSE datetime(stamp,'unixepoch','localtime') END AS local_time,"
    } else {
        ""
    };
    let sql = format!(
        "{prefix}SELECT {context} id,date,subject,sender,recipients,attachments,
            substr(body,?,{length}) AS body,length(body) AS body_length,
            (SELECT path FROM copies WHERE copies.id=messages.id LIMIT 1) AS mailbox
            FROM messages JOIN content ON messages.rowid=content.rowid
            WHERE {condition} ORDER BY {order} LIMIT ? OFFSET ?"
    );
    args.insert(if prefix.is_empty() { 0 } else { 1 }, (start + 1).into());
    args.push(limit.clamp(1, 50).into());
    args.push(offset.max(0).into());
    rows(&db, &sql, &args)
}

fn int_arg(v: &str) -> Result<i64, String> {
    crate::mail_mime::py_int(v).ok_or_else(|| format!("invalid int value: '{v}'"))
}

fn run(args: &[String]) -> Result<J, String> {
    let Some((action, rest)) = args.split_first() else {
        return Err(HELP.into());
    };
    let action = action.as_str();
    let mut positional = Vec::new();
    let mut limit = 20i64;
    let mut offset = 0i64;
    let mut filters = Filters::default();
    let mut attachments = false;
    let mut eml = None;
    let mut open = false;
    let mut it = rest.iter();
    let mut options_done = false;
    while let Some(arg) = it.next() {
        if options_done || !arg.starts_with("--") {
            positional.push(arg.clone());
            continue;
        }
        if arg == "--" {
            options_done = true;
            continue;
        }
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (arg.as_str(), None),
        };
        let flag = matches!(
            (action, key),
            ("index", "--attachments") | ("locate", "--open")
        );
        if flag {
            if inline.is_some() {
                return Err(HELP.into());
            }
            attachments |= key == "--attachments";
            open |= key == "--open";
            continue;
        }
        let value = match inline {
            Some(v) => v,
            None => it.next().cloned().ok_or(HELP)?,
        };
        let pages = matches!(
            action,
            "contacts" | "search" | "read" | "thread" | "attachments" | "timeline" | "related"
        );
        let filtered = matches!(action, "search" | "timeline");
        match key {
            "--limit" if pages => limit = int_arg(&value)?,
            "--offset" if pages => offset = int_arg(&value)?,
            "--sender" if filtered => filters.sender = value,
            "--recipient" if filtered => filters.recipient = value,
            "--since" if filtered => filters.since = value,
            "--before" if filtered => filters.before = value,
            "--attachment-type" if filtered => filters.attachment_type = value,
            "--eml" if action == "locate" => eml = Some(PathBuf::from(value)),
            _ => return Err(HELP.into()),
        }
    }
    let expected = match action {
        "status" | "index" | "serve" => 0,
        "extract" => 3,
        _ => 1,
    };
    if positional.len() != expected {
        return Err(HELP.into());
    }
    match action {
        "add" => crate::mail_index::add(Path::new(&positional[0])),
        "index" => crate::mail_index::run_index(attachments),
        "locate" => {
            let db = open_read()?;
            crate::mail_source::locate(&db, &positional[0], eml.as_deref(), open)
        }
        "extract" => {
            let number = int_arg(&positional[1])?;
            let db = open_read()?;
            crate::mail_source::extract(&db, &positional[0], number, Path::new(&positional[2]))
        }
        "status" => query(action, "", limit, offset, &filters),
        "contacts" | "search" | "read" | "thread" | "attachments" | "timeline" | "related" => {
            query(action, &positional[0], limit, offset, &filters)
        }
        _ => Err(HELP.into()),
    }
}

pub fn cmd(args: &[String]) -> u8 {
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return 0;
    }
    if args[0] == "serve" {
        if args.len() > 1 {
            eprintln!("cw mail: {HELP}");
            return 1;
        }
        return crate::mail_mcp::serve_stdio();
    }
    match run(args) {
        Ok(result) => {
            println!("{}", result.dumps(true));
            0
        }
        Err(e) => {
            eprintln!("cw mail: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dumps_like_python() {
        let value = J::obj(vec![
            ("a", J::List(vec![J::Int(1), J::str("é\n")])),
            ("b", J::Obj(vec![])),
            ("c", J::Float(3.0)),
        ]);
        assert_eq!(
            value.dumps(false),
            "{\"a\": [1, \"é\\n\"], \"b\": {}, \"c\": 3.0}"
        );
        assert_eq!(
            value.dumps(true),
            "{\n  \"a\": [\n    1,\n    \"é\\n\"\n  ],\n  \"b\": {},\n  \"c\": 3.0\n}"
        );
    }
}
