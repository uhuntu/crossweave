//! Read the shared Thunderbird index without starting Python.
use regex::Regex;
use rusqlite::{params_from_iter, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{env, path::PathBuf};

const HELP: &str = "cw mail status
cw mail search|timeline QUERY [--sender TEXT] [--recipient TEXT] [--since YYYY-MM-DD] [--before YYYY-MM-DD] [--attachment-type EXT]
cw mail attachments QUERY
cw mail read ID
cw mail thread ID
cw mail contacts NAME_OR_ADDRESS
cw mail locate ID [--eml PATH] [--open]
cw mail extract ID NUMBER OUTPUT
Use --limit N and --offset N to page results. Read offsets count characters.
cw mail related QUERY | add PATH | index [--attachments] | serve   (Python backend)";

pub fn run(args: &[String]) -> Result<Value, Box<dyn std::error::Error>> {
    let Some((action, rest)) = args.split_first() else {
        return Err(HELP.into());
    };
    let root = env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::common::resolve_home_dir().join(".cache"));
    let db = Connection::open_with_flags(
        root.join("crossweave/mail/index.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("{e}. Run cw mail add and cw mail index first"))?;
    if action == "status" && rest.is_empty() {
        return Ok(db.query_row(
            "SELECT (SELECT count(*) FROM messages), (SELECT count(*) FROM boxes)",
            [],
            |r| Ok(json!({"messages":r.get::<_,i64>(0)?,"mailboxes":r.get::<_,i64>(1)?})),
        )?);
    }
    let mut value = None;
    let mut limit = 20i64;
    let mut offset = 0i64;
    let mut conditions = Vec::new();
    let mut params = Vec::<String>::new();
    let mut it = rest.iter();
    while let Some(key) = it.next() {
        if !key.starts_with("--") && value.is_none() {
            value = Some(key);
            continue;
        }
        let v = it.next().ok_or(HELP)?;
        match key.as_str() {
            "--limit" => limit = v.parse::<i64>()?.clamp(1, 50),
            "--offset" => offset = v.parse::<i64>()?.max(0),
            _ if action != "search" && action != "timeline" => return Err(HELP.into()),
            "--sender" | "--recipient" => {
                let field = if key == "--sender" {
                    "sender"
                } else {
                    "recipients"
                };
                conditions.push(format!("instr(lower({field}),lower(?))>0"));
                params.push(v.clone());
            }
            "--since" | "--before" => {
                let stamp: i64 = db
                    .query_row(
                        "SELECT unixepoch(?,'utc') WHERE date(?,'+0 days')=?",
                        [v, v, v],
                        |r| r.get(0),
                    )
                    .map_err(|_| "Expected a valid YYYY-MM-DD date")?;
                let op = if key == "--since" { ">=" } else { "<" };
                conditions.push(format!("stamp<>0 AND stamp {op} CAST(? AS INTEGER)"));
                params.push(stamp.to_string());
            }
            "--attachment-type" => {
                let ext = v.trim_start_matches('.');
                if ext.is_empty() || !ext.bytes().all(|c| c.is_ascii_alphanumeric()) {
                    return Err("Invalid extension".into());
                }
                conditions.push("instr(lower(attachments)||char(10),?||char(10))>0".into());
                params.push(format!(".{}", ext.to_ascii_lowercase()));
            }
            _ => return Err(HELP.into()),
        }
    }
    let value = value.ok_or(HELP)?;
    let docs = action == "attachments";
    let mut prefix = "";
    let mut order = "stamp DESC,m.id";
    match action.as_str() {
        "search" | "timeline" | "attachments" => {
            if action == "timeline" {
                order = "stamp=0,stamp,m.id";
            }
            if value.trim().is_empty() || value.chars().count() > 512 {
                return Err("Enter 1–512 characters".into());
            }
            let han = Regex::new(r"[\x{3400}-\x{9fff}\x{f900}-\x{faff}\x{20000}-\x{323af}]+")?;
            let table = if docs { "passages" } else { "content" };
            for word in value.split_whitespace() {
                if word.bytes().all(|c| c.is_ascii_alphanumeric()) {
                    conditions.push(format!("{table} MATCH ?"));
                    params.push(format!("{}\"{word}\"", if docs { "text : " } else { "" }));
                } else {
                    if let Some(run) = han.find_iter(word).max_by_key(|s| s.len()) {
                        conditions.push(format!("{table} MATCH ?"));
                        let chars = run
                            .as_str()
                            .chars()
                            .map(|c| c.to_string())
                            .collect::<Vec<_>>()
                            .join(" ");
                        params.push(format!("han : \"{chars}\""));
                    }
                    let field = if docs {
                        "text"
                    } else {
                        "subject||' '||sender||' '||recipients||' '||attachments||' '||body"
                    };
                    conditions.push(format!("instr(lower({field}),lower(?))>0"));
                    params.push(word.to_string());
                }
            }
        }
        "contacts" => {
            if value.trim().is_empty() || value.chars().count() > 512 {
                return Err("Enter a contact name or email address".into());
            }
            conditions.push(
                "(instr(lower(sender),lower(?))>0 OR instr(lower(recipients),lower(?))>0)".into(),
            );
            params.extend([value.trim().to_owned(), value.trim().to_owned()]);
        }
        "thread" => {
            prefix="WITH RECURSIVE chain(key) AS (SELECT ? UNION SELECT parent FROM messages JOIN chain ON id=key WHERE parent IS NOT NULL UNION SELECT id FROM messages JOIN chain ON parent=key)";
            order = "stamp,m.id";
            conditions.push("m.id IN (SELECT key FROM chain)".into());
            params.push(value.clone());
        }
        "read" => {
            conditions.push("m.id=?".into());
            params.push(value.clone());
        }
        _ => return Err(HELP.into()),
    }
    let select = if docs {
        params.insert(0, value.split_whitespace().next().ok_or(HELP)?.to_string());
        order = "stamp DESC,m.id,filename,d.digest";
        "SELECT m.id,date,subject,filename,substr(text,max(1,instr(lower(text),lower(?))-100),500) AS excerpt
         FROM passages JOIN documents d ON d.rowid=passages.rowid JOIN links l ON l.digest=d.digest
         JOIN messages m ON m.id=l.id JOIN content c ON c.rowid=m.rowid".into()
    } else {
        let (start, len) = if action == "read" {
            (std::mem::take(&mut offset).saturating_add(1), 12000)
        } else {
            (1, 400)
        };
        let context = if action == "timeline" {
            "coalesce(parent,'') AS in_reply_to,
            CASE WHEN stamp=0 THEN '' ELSE datetime(stamp,'unixepoch','localtime') END AS local_time,"
        } else {
            ""
        };
        format!("SELECT {context} m.id,date,subject,sender,recipients,attachments,substr(body,{start},{len}) AS body,
        length(body) AS body_length,(SELECT path FROM copies WHERE copies.id=m.id LIMIT 1) AS mailbox
        FROM messages m JOIN content ON m.rowid=content.rowid")
    };
    let mut stmt = db.prepare(&format!(
        "{prefix} {select} WHERE {} ORDER BY {order} LIMIT {limit} OFFSET {offset}",
        conditions.join(" AND ")
    ))?;
    let mut rows = stmt.query(params_from_iter(params))?;
    let mut output = Vec::new();
    while let Some(row) = rows.next()? {
        let mut item = json!({});
        for (i, name) in row.as_ref().column_names().iter().enumerate() {
            item[*name] = if *name == "body_length" {
                json!(row.get::<_, i64>(i)?)
            } else {
                json!(row.get::<_, String>(i)?)
            };
        }
        output.push(item);
    }
    Ok(Value::Array(output))
}

pub fn cmd(args: &[String]) -> u8 {
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return 0;
    }
    match run(args) {
        Ok(result) => {
            println!("{result:#}");
            0
        }
        Err(e) => {
            eprintln!("cw mail: {e}");
            1
        }
    }
}
