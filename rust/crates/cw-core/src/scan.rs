use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde_json::Value;

use crate::common::{all_text_blocks, block_text, dict_field, StorePaths};
use crate::model::LightRecord;
use crate::stores::codex::{codex_tool_call_text, rollout_path, CODEX_BOILERPLATE_PREFIXES};
use crate::stores::step::step_tool_call_text;
use crate::stores::{agy, kimi, opencode, zcode};

pub const LITERAL_SCAN_LIMIT: usize = 20000;

// UTF-8 and JSON-escaped byte markers for Unicode characters whose Python `re.I`
// case fold maps to an ASCII letter (`İ` -> `i`, `K` -> `k`, `ſ` -> `s`).
const CASE_FOLDING_MARKERS: &[&[u8]] = &[
    b"\xc4\xb0",     // İ (U+0130)
    b"\xe2\x84\xaa", // K (U+212A)
    b"\xc5\xbf",     // ſ (U+017F)
    b"\\u212a",
    b"\\u212A",
    b"\\u0130",
    b"\\u130",
    b"\\u017f",
    b"\\u017F",
];

#[inline]
pub fn fold_char(ch: char) -> char {
    match ch {
        '\u{0130}' => 'i',
        '\u{212a}' => 'k',
        '\u{017f}' => 's',
        c if c.is_ascii() => c.to_ascii_lowercase(),
        c => c.to_lowercase().next().unwrap_or(c),
    }
}

#[derive(Debug, Clone)]
pub struct LiteralPattern {
    needle: Vec<char>,
    whole_word: bool,
}

impl LiteralPattern {
    pub fn new(topic: &str) -> Self {
        let whole_word = topic.chars().count() <= 3
            && topic.is_ascii()
            && topic.chars().all(|c| c.is_ascii_alphabetic());
        let needle: Vec<char> = topic.chars().map(fold_char).collect();
        Self { needle, whole_word }
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.find_char_offset(text).is_some()
    }

    pub fn find_char_offset(&self, text: &str) -> Option<usize> {
        let m = self.needle.len();
        if m == 0 {
            return Some(0);
        }
        let chars: Vec<char> = text.chars().collect();
        if chars.len() < m {
            return None;
        }
        for i in 0..=chars.len() - m {
            let mut matched = true;
            for j in 0..m {
                if fold_char(chars[i + j]) != self.needle[j] {
                    matched = false;
                    break;
                }
            }
            if !matched {
                continue;
            }
            if self.whole_word {
                let left_ok = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
                let right_ok = i + m == chars.len() || !chars[i + m].is_ascii_alphanumeric();
                if !left_ok || !right_ok {
                    continue;
                }
            }
            return Some(i);
        }
        None
    }
}

pub fn bytes_needle(topic: &str) -> Option<Vec<u8>> {
    topic
        .is_ascii()
        .then(|| topic.to_ascii_lowercase().into_bytes())
}

#[inline]
pub fn holds_case_folder(buf: &[u8]) -> bool {
    CASE_FOLDING_MARKERS
        .iter()
        .any(|marker| contains_bytes(buf, marker))
}

#[inline]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[inline]
fn contains_ascii_icase(haystack: &[u8], lower_needle: &[u8]) -> bool {
    if lower_needle.is_empty() {
        return true;
    }
    if haystack.len() < lower_needle.len() {
        return false;
    }
    let first = lower_needle[0];
    let first_upper = first.to_ascii_uppercase();
    let end = haystack.len() - lower_needle.len();
    for i in 0..=end {
        let b = haystack[i];
        if (b == first || b == first_upper)
            && haystack[i..i + lower_needle.len()].eq_ignore_ascii_case(lower_needle)
        {
            return true;
        }
    }
    false
}

pub fn literal_texts(tool: &str, entry: &Value) -> Vec<String> {
    let kind = entry.get("type").and_then(|v| v.as_str());
    match tool {
        "mcode" => {
            // one {"message_id", "turn_id", "message": {...}} line per message,
            // with no top-level type of its own; the record reader walks the
            // blocks, and the scan wants the results and the thinking too.
            crate::stores::mcode::record_texts(entry, true, true)
        }
        "kiro" => {
            let Some(payload) = dict_field(entry, "payload") else {
                return Vec::new();
            };
            let ptype = payload.get("type").and_then(|v| v.as_str());
            if matches!(ptype, Some("user" | "assistant")) {
                if let Some(s) = payload.get("content").and_then(|v| v.as_str()) {
                    return vec![s.to_string()];
                }
            }
            Vec::new()
        }
        "claude" => {
            if !matches!(kind, Some("user" | "assistant")) {
                return Vec::new();
            }
            let Some(msg) = dict_field(entry, "message") else {
                return Vec::new();
            };
            let Some(content) = msg.get("content") else {
                return Vec::new();
            };
            if let Some(s) = content.as_str() {
                return vec![s.to_string()];
            }
            let Some(arr) = content.as_array() else {
                return Vec::new();
            };
            let mut texts = Vec::new();
            for block in arr {
                if !block.is_object() {
                    continue;
                }
                match block.get("type").and_then(|v| v.as_str()) {
                    Some("text" | "thinking") => texts.push(block_text(block).to_string()),
                    Some("tool_use") => {
                        let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let input_val = block
                            .get("input")
                            .cloned()
                            .unwrap_or_else(|| Value::Object(Default::default()));
                        let input_json =
                            serde_json::to_string(&input_val).unwrap_or_else(|_| "{}".into());
                        texts.push(format!("{name} {input_json}"));
                    }
                    Some("tool_result") => {
                        if let Some(output) = block.get("content") {
                            if let Some(s) = output.as_str() {
                                texts.push(s.to_string());
                            } else if output.is_array() {
                                texts.extend(all_text_blocks(Some(output), &["text"]));
                            }
                        }
                    }
                    _ => {}
                }
            }
            texts
        }
        "codex" => {
            if kind != Some("response_item") {
                return Vec::new();
            }
            let Some(payload) = dict_field(entry, "payload") else {
                return Vec::new();
            };
            match payload.get("type").and_then(|v| v.as_str()) {
                Some("message") => {
                    let role = payload.get("role").and_then(|v| v.as_str());
                    if !matches!(role, Some("user" | "assistant")) {
                        return Vec::new();
                    }
                    let texts = all_text_blocks(
                        payload.get("content"),
                        &["input_text", "text", "output_text"],
                    );
                    texts
                        .into_iter()
                        .filter(|t| {
                            let trimmed = t.trim();
                            !CODEX_BOILERPLATE_PREFIXES
                                .iter()
                                .any(|p| trimmed.starts_with(p))
                        })
                        .collect()
                }
                Some("function_call" | "custom_tool_call") => {
                    vec![codex_tool_call_text(payload)]
                }
                Some("function_call_output" | "custom_tool_call_output") => {
                    let out = payload.get("output").and_then(|v| v.as_str()).unwrap_or("");
                    vec![out.to_string()]
                }
                _ => Vec::new(),
            }
        }
        "step" => {
            if kind != Some("message") {
                return Vec::new();
            }
            let Some(message) = dict_field(entry, "message") else {
                return Vec::new();
            };
            let role = message.get("role").and_then(|v| v.as_str());
            if !matches!(role, Some("user" | "assistant" | "toolResult")) {
                return Vec::new();
            }
            let Some(content) = message.get("content").and_then(|v| v.as_array()) else {
                return Vec::new();
            };
            let mut texts = Vec::new();
            for block in content {
                if !block.is_object() {
                    continue;
                }
                match block.get("type").and_then(|v| v.as_str()) {
                    Some("text") => texts.push(block_text(block).to_string()),
                    Some("thinking") => {
                        if let Some(thinking) = block.get("thinking").and_then(|v| v.as_str()) {
                            texts.push(thinking.to_string());
                        }
                    }
                    Some("toolCall") => texts.push(step_tool_call_text(block)),
                    _ => {}
                }
            }
            texts
        }
        "kimi" => {
            if kind == Some("turn.prompt") {
                return all_text_blocks(entry.get("input"), &["text"]);
            }
            if kind == Some("context.append_loop_event") {
                let Some(event) = dict_field(entry, "event") else {
                    return Vec::new();
                };
                match event.get("type").and_then(|v| v.as_str()) {
                    Some("content.part") => {
                        let Some(part) = dict_field_map(event, "part") else {
                            return vec![String::new()];
                        };
                        let text = part
                            .get("text")
                            .and_then(|v| v.as_str())
                            .or_else(|| part.get("think").and_then(|v| v.as_str()))
                            .unwrap_or("");
                        return vec![text.to_string()];
                    }
                    Some("tool.result") => {
                        let output = dict_field_map(event, "result")
                            .and_then(|r| r.get("output"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        return vec![output.to_string()];
                    }
                    _ => {}
                }
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn dict_field_map<'a>(
    obj: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Option<&'a serde_json::Map<String, Value>> {
    obj.get(key).and_then(|v| v.as_object())
}

pub fn file_contains(
    path: &Path,
    pattern: &LiteralPattern,
    tool: Option<&str>,
    needle: Option<&[u8]>,
    limit: usize,
) -> bool {
    let is_zst = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zst"));
    let Ok(file) = File::open(path) else {
        return false;
    };
    if is_zst {
        let Ok(decoder) = zstd::stream::read::Decoder::new(file) else {
            return false;
        };
        scan_reader_contains(
            BufReader::with_capacity(64 * 1024, decoder),
            pattern,
            tool,
            needle,
            limit,
        )
    } else {
        scan_reader_contains(
            BufReader::with_capacity(64 * 1024, file),
            pattern,
            tool,
            needle,
            limit,
        )
    }
}

fn scan_reader_contains<R: BufRead>(
    mut reader: R,
    pattern: &LiteralPattern,
    tool: Option<&str>,
    needle: Option<&[u8]>,
    limit: usize,
) -> bool {
    let mut buf = Vec::with_capacity(4096);
    let mut idx = 0usize;
    loop {
        if idx > limit {
            break;
        }
        buf.clear();
        let n = match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        let _ = n;
        let mut raw = buf.as_slice();
        if raw.ends_with(b"\n") {
            raw = &raw[..raw.len() - 1];
        }
        if idx == 0 {
            if let Some(stripped) = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                raw = stripped;
            }
        }
        idx += 1;

        if let Some(nd) = needle {
            if !holds_case_folder(raw) && !contains_ascii_icase(raw, nd) {
                continue;
            }
        }

        if let Some(t) = tool {
            let Ok(entry) = serde_json::from_slice::<Value>(raw) else {
                continue;
            };
            let texts = literal_texts(t, &entry);
            if texts.iter().any(|txt| pattern.is_match(txt)) {
                return true;
            }
        } else {
            let text = String::from_utf8_lossy(raw);
            if pattern.is_match(&text) {
                return true;
            }
        }
    }
    false
}

pub fn session_literal_scan_files(paths: &StorePaths, record: &LightRecord) -> Vec<PathBuf> {
    match record.tool.as_str() {
        "claude" | "step" | "pi" => record.path.clone().into_iter().collect(),
        "codex" => record
            .path
            .clone()
            .or_else(|| rollout_path(paths, &record.id))
            .into_iter()
            .collect(),
        "kiro" => record
            .path
            .iter()
            .map(|p| p.join("messages.jsonl"))
            .collect(),
        "mcode" => record
            .path
            .iter()
            .map(|p| p.join("messages.jsonl"))
            .collect(),
        "kimi" => record
            .dir
            .as_deref()
            .map(kimi::literal_scan_files)
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn is_jsonl_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.ends_with(".jsonl") || s.ends_with(".jsonl.zst")
}

pub fn record_matches_literal(
    paths: &StorePaths,
    record: &LightRecord,
    pattern: &LiteralPattern,
    needle: Option<&[u8]>,
) -> bool {
    match record.tool.as_str() {
        "zcode" => zcode::all_texts(paths, &record.id, true)
            .iter()
            .any(|t| pattern.is_match(t)),
        "opencode" => opencode::all_texts(paths, &record.id, true)
            .iter()
            .any(|t| pattern.is_match(t)),
        "agy" => agy::all_texts(paths, &record.id, true)
            .iter()
            .any(|t| pattern.is_match(t)),
        _ => {
            let scan_as = if record.tool == "pi" {
                "step"
            } else {
                record.tool.as_str()
            };
            session_literal_scan_files(paths, record)
                .into_iter()
                .any(|p| {
                    let tool_opt = if is_jsonl_path(&p) {
                        Some(scan_as)
                    } else {
                        None
                    };
                    file_contains(&p, pattern, tool_opt, needle, LITERAL_SCAN_LIMIT)
                })
        }
    }
}

pub fn literal_matches<'a>(
    paths: &StorePaths,
    candidates: &'a [LightRecord],
    topic: &str,
) -> Vec<&'a LightRecord> {
    let pattern = LiteralPattern::new(topic);
    let needle = bytes_needle(topic);
    let flags: Vec<bool> = candidates
        .par_iter()
        .map(|rec| record_matches_literal(paths, rec, &pattern, needle.as_deref()))
        .collect();
    candidates
        .iter()
        .zip(flags)
        .filter_map(|(rec, hit)| hit.then_some(rec))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_file(name: &str, content: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("cw_scan_test_{}_{}", std::process::id(), n));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join(name);
        fs::write(&p, content).unwrap();
        p
    }

    #[test]
    fn literal_pattern_whole_word_and_case_folding() {
        let cra = LiteralPattern::new("cra");
        assert!(cra.is_match("use CRA template"));
        assert!(!cra.is_match("craftsmanship"));
        assert!(!cra.is_match("minecraft"));

        let longer = LiteralPattern::new("raft");
        assert!(longer.is_match("craftsmanship"));

        let k = LiteralPattern::new("k");
        assert!(k.is_match("300 \u{212a} temp"));

        let i = LiteralPattern::new("i");
        assert!(i.is_match("section İ end"));
        assert!(!i.is_match("İstanbul"));
        assert!(LiteralPattern::new("istanbul").is_match("İstanbul"));
    }

    #[test]
    fn file_contains_handles_escaped_non_ascii_and_kelvin_bypass() {
        let line1 = r#"{"type":"user","message":{"content":[{"type":"text","text":"请排查\u7f16\u8bd1失败"}]}}"#;
        let p1 = temp_file("cjk.jsonl", &format!("{line1}\n"));
        let pat_cjk = LiteralPattern::new("编译");
        assert!(file_contains(
            &p1,
            &pat_cjk,
            Some("claude"),
            None,
            LITERAL_SCAN_LIMIT
        ));
        let _ = fs::remove_dir_all(p1.parent().unwrap());

        let line2 = "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"temp \\u212a\"}]}}";
        let p2 = temp_file("kelvin.jsonl", &format!("{line2}\n"));
        let pat_k = LiteralPattern::new("k");
        assert!(holds_case_folder(line2.as_bytes()));
        assert!(file_contains(
            &p2,
            &pat_k,
            Some("claude"),
            bytes_needle("k").as_deref(),
            LITERAL_SCAN_LIMIT
        ));
        let _ = fs::remove_dir_all(p2.parent().unwrap());
    }

    #[test]
    fn literal_texts_extracts_tool_calls_and_outputs() {
        let claude_entry: Value = serde_json::json!({
            "type": "assistant",
            "message": {
                "content": [
                    {"type": "tool_use", "name": "Bash", "input": {"command": "aria2c -x 4"}},
                    {"type": "tool_result", "content": [{"type": "text", "text": "download complete"}]}
                ]
            }
        });
        let ct = literal_texts("claude", &claude_entry);
        assert!(ct.iter().any(|t| t.contains("aria2c")));
        assert!(ct.iter().any(|t| t.contains("download complete")));

        let codex_entry: Value = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "output": "Exit code 0: secret_needle"
            }
        });
        assert_eq!(
            literal_texts("codex", &codex_entry),
            vec!["Exit code 0: secret_needle".to_string()]
        );
    }
}
