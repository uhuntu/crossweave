//! Local bilingual query expansion and ranked search over the mail index.
use crate::mail::{han, rows, J};
use crate::mail_mime::py_strip;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

// Domain terms whose literal translations differ from controller terminology.
const ALIASES: [&[&str]; 3] = [
    &[
        "rain mode",
        "rain immunity",
        "rainmode",
        "雨水模式",
        "雨天模式",
        "防雨模式",
    ],
    &[
        "ghost touch",
        "false touch",
        "phantom touch",
        "误触",
        "誤觸",
    ],
    &[
        "max finger count",
        "maximum finger count",
        "最大触摸点数",
        "最大觸控點數",
    ],
];

const SYSTEM: &str = "Return technical search synonyms and names of features addressing the \
issue. english: 5 short English phrases, e.g. installer hangs, installation stuck, setup \
freezes. chinese: 5 Chinese terms, 2-4 characters each. Use only one language per item, no \
slashes or explanations.";

/// The loopback port of the local Ollama server. Tests may point it elsewhere,
/// but the host is always 127.0.0.1.
fn port() -> u16 {
    std::env::var("CW_MAIL_OLLAMA_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(11434)
}

fn post(body: &str) -> Result<Vec<u8>, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port()));
    let timeout = Duration::from_secs(75);
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    let request = format!(
        "POST /api/generate HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept-Encoding: identity\r\n\
         Content-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",
        port(),
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| e.to_string())?;
    stream
        .write_all(body.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    let status = line.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err("Local model unavailable".into());
    }
    let (mut length, mut chunked) = (None, false);
    loop {
        line.clear();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                length = value.parse::<usize>().ok();
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.eq_ignore_ascii_case("chunked");
            }
        }
    }
    const LIMIT: usize = 65536;
    let mut body = Vec::new();
    if chunked {
        while body.len() < LIMIT {
            line.clear();
            reader.read_line(&mut line).map_err(|e| e.to_string())?;
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)
                .map_err(|e| e.to_string())?;
            if size == 0 {
                break;
            }
            let mut chunk = vec![0; size];
            reader.read_exact(&mut chunk).map_err(|e| e.to_string())?;
            body.extend_from_slice(&chunk);
            line.clear();
            reader.read_line(&mut line).map_err(|e| e.to_string())?;
        }
    } else {
        let want = length.unwrap_or(usize::MAX).min(LIMIT);
        reader
            .take(want as u64)
            .read_to_end(&mut body)
            .map_err(|e| e.to_string())?;
    }
    body.truncate(LIMIT);
    Ok(body)
}

/// `mail_related.expand()`: ask the local model for related search terms.
fn ask(query: &str) -> Result<Vec<String>, String> {
    let group = json!({"type": "array", "items": {"type": "string"}, "minItems": 4, "maxItems": 5});
    let request = json!({
        "model": "qwen3:8b", "stream": false, "think": false,
        "options": {"temperature": 0, "num_predict": 256, "num_ctx": 1024},
        "format": {"type": "object", "properties": {"english": group, "chinese": group},
                   "required": ["english", "chinese"]},
        "system": SYSTEM,
        "prompt": query,
    });
    let body = post(&request.to_string())?;
    let outer: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let inner = outer
        .get("response")
        .and_then(Value::as_str)
        .ok_or("KeyError")?;
    let groups: Value = serde_json::from_str(inner).map_err(|e| e.to_string())?;
    let (english, chinese) = (groups.get("english"), groups.get("chinese"));
    let words: Vec<Value> = match (english, chinese) {
        (Some(Value::Array(a)), Some(Value::Array(b))) => a.iter().chain(b).cloned().collect(),
        _ => return Err("Expected a list".into()),
    };
    let mut suggestions = Vec::new();
    for word in words.iter().take(10).filter_map(Value::as_str) {
        for term in word.split(['/', '／']) {
            let term = py_strip(term);
            if (2..=64).contains(&term.chars().count()) {
                suggestions.push(term.to_string());
            }
        }
    }
    if suggestions.is_empty() {
        return Err("No local suggestions".into());
    }
    suggestions.truncate(12);
    Ok(suggestions)
}

/// `expand()` with the same 64-entry cache of successful answers.
fn expand(query: &str) -> Result<Vec<String>, String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().ok().and_then(|c| c.get(query).cloned()) {
        return Ok(hit);
    }
    let words = ask(query)?;
    if let Ok(mut c) = cache.lock() {
        if c.len() >= 64 {
            c.clear();
        }
        c.insert(query.to_string(), words.clone());
    }
    Ok(words)
}

/// `mail_related.related()`.
pub fn related(db: &Connection, query: &str, limit: i64, offset: i64) -> Result<J, String> {
    static WATER: OnceLock<Regex> = OnceLock::new();
    static TOUCH: OnceLock<Regex> = OnceLock::new();
    static TOKENS: OnceLock<Regex> = OnceLock::new();
    let query = py_strip(query);
    if !(1..=512).contains(&query.chars().count()) {
        return Err("Enter 1–512 characters".into());
    }
    let mut terms = vec![query.to_string()];
    let water = WATER.get_or_init(|| Regex::new(r"(?i)(水|雨|wet|rain)").unwrap());
    let touch = TOUCH.get_or_init(|| Regex::new(r"(?i)触|觸|touch|屏").unwrap());
    if water.is_match(query) && touch.is_match(query) {
        terms.extend(ALIASES[0].iter().map(|s| s.to_string()));
    }
    let lower = query.to_lowercase();
    for group in ALIASES {
        if group.iter().any(|word| lower.contains(word)) {
            terms.extend(group.iter().map(|s| s.to_string()));
        }
    }
    let mode = match expand(query) {
        Ok(words) => {
            terms.extend(words);
            "local_query_expansion"
        }
        Err(_) => "keyword_fallback",
    };
    // Keep model output out of SQL and quote each FTS literal independently.
    let tokens =
        TOKENS.get_or_init(|| Regex::new(&format!("[a-zA-Z0-9]+|{}", han().as_str())).unwrap());
    let mut clauses: Vec<(String, String)> = Vec::new();
    for term in &terms {
        let lowered = term.to_lowercase();
        let parts: Vec<String> = tokens
            .find_iter(&lowered)
            .map(|m| {
                let token = m.as_str();
                if han().find(token).is_some_and(|h| h.as_str() == token) {
                    let spaced: Vec<String> = token.chars().map(String::from).collect();
                    format!("han : \"{}\"", spaced.join(" "))
                } else {
                    format!("\"{token}\"")
                }
            })
            .collect();
        if !parts.is_empty() && parts.len() <= 24 {
            let key = parts.join(" AND ");
            if !clauses.iter().any(|c| c.0 == key) {
                clauses.push((key, term.clone()));
            }
        }
    }
    if clauses.is_empty() {
        return Err("No searchable words".into());
    }
    let matched: Vec<String> = clauses.iter().map(|c| format!("({})", c.0)).collect();
    let sql = "SELECT id,date,subject,sender,
        snippet(content,4,'[',']','…',40) AS excerpt
        FROM content JOIN messages ON messages.rowid=content.rowid
        WHERE content MATCH ?
        ORDER BY bm25(content,8,0,0,2,1,1), stamp DESC,id LIMIT ? OFFSET ?";
    let found = rows(
        db,
        sql,
        &[
            matched.join(" OR ").into(),
            limit.clamp(1, 50).into(),
            offset.max(0).into(),
        ],
    )?;
    Ok(J::obj(vec![
        ("mode", J::str(mode)),
        (
            "terms",
            J::List(clauses.into_iter().map(|c| J::Str(c.1)).collect()),
        ),
        ("results", found),
    ]))
}
