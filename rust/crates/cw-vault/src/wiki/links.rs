use std::collections::{HashMap, HashSet};
use std::path::Path;

use cw_core::common::lexically_normalized_eq;

use super::all_pages;

pub(super) fn related(
    vault: &Path,
    this_path: &Path,
    this_sources: &[String],
) -> Vec<(String, String, usize)> {
    let mine: HashSet<(&str, &str)> = this_sources
        .iter()
        .filter_map(|s| s.split_once(' '))
        .collect();
    if mine.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (path, topic, _built, sources) in all_pages(vault) {
        if lexically_normalized_eq(&path, this_path) {
            continue;
        }
        let shared = sources
            .iter()
            .filter_map(|s| s.split_once(' '))
            .filter(|pair| mine.contains(pair))
            .collect::<HashSet<_>>()
            .len();
        if shared > 0 {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            out.push((stem, topic, shared));
        }
    }
    out
}

fn split_wikilinks(text: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut last = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'[' {
            let mut j = i + 2;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == b']' {
                    if j + 1 < bytes.len() && bytes[j + 1] == b']' {
                        closed = true;
                    }
                    break;
                }
                j += 1;
            }
            if closed {
                if i > last {
                    out.push((&text[last..i], false));
                }
                out.push((&text[i..j + 2], true));
                i = j + 2;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    if last < text.len() {
        out.push((&text[last..], false));
    }
    out
}

pub(crate) fn split_code_spans(text: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut last = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            if text[i..].starts_with("```") {
                if let Some(rel_end) = text[i + 3..].find("```") {
                    let end = i + 3 + rel_end + 3;
                    if i > last {
                        out.push((&text[last..i], false));
                    }
                    out.push((&text[i..end], true));
                    i = end;
                    last = i;
                    continue;
                }
            }
            // Inline code span: `[^`\n]*`
            let mut j = i + 1;
            let mut found_end = None;
            while j < bytes.len() {
                if bytes[j] == b'\n' {
                    break;
                }
                if bytes[j] == b'`' {
                    found_end = Some(j + 1);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found_end {
                if i > last {
                    out.push((&text[last..i], false));
                }
                out.push((&text[i..end], true));
                i = end;
                last = i;
                continue;
            }
        } else if bytes[i] == b"~"[0] && bytes[i..].starts_with(b"~~~") {
            if let Some(rel_end) = text[i + 3..].find("~~~") {
                let end = i + 3 + rel_end + 3;
                if i > last {
                    out.push((&text[last..i], false));
                }
                out.push((&text[i..end], true));
                i = end;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    if last < text.len() {
        out.push((&text[last..], false));
    }
    out
}

fn is_word_or_open_bracket(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '['
}

fn is_word_or_close_bracket(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == ']'
}

fn replace_stem_word_boundary(text: &str, stem: &str) -> String {
    if stem.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find(stem) {
        let start = pos + rel;
        let end = start + stem.len();
        let prev_ok = text[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_word_or_open_bracket(c));
        let next_ok = text[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_word_or_close_bracket(c));
        if prev_ok && next_ok {
            out.push_str(&text[pos..start]);
            out.push_str("[[");
            out.push_str(stem);
            out.push_str("]]");
            pos = end;
        } else {
            // Advance past the current character to keep UTF-8 boundaries valid.
            let step = text[start..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&text[pos..start + step]);
            pos = start + step;
        }
    }
    out.push_str(&text[pos..]);
    out
}

pub fn crosslink(body: &str, stems: &[String]) -> String {
    if stems.is_empty() {
        return body.to_string();
    }
    let mut out = String::with_capacity(body.len());
    for (part, is_link) in split_wikilinks(body) {
        if is_link {
            out.push_str(part);
            continue;
        }
        for (chunk, is_code) in split_code_spans(part) {
            if is_code {
                out.push_str(chunk);
                continue;
            }
            let mut updated = chunk.to_string();
            for stem in stems {
                updated = replace_stem_word_boundary(&updated, stem);
            }
            out.push_str(&updated);
        }
    }
    out
}

pub(super) fn replace_bracket_citations<F>(text: &str, prefix: char, mut on_num: F) -> String
where
    F: FnMut(usize, &str) -> String,
{
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let p_byte = prefix as u8;
    while i < bytes.len() {
        if bytes[i] == b'[' && i + 2 < bytes.len() && bytes[i + 1] == p_byte {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 && j < bytes.len() && bytes[j] == b']' {
                if let Ok(num) = text[i + 2..j].parse::<usize>() {
                    let raw = &text[i..j + 1];
                    out.push_str(&on_num(num, raw));
                    i = j + 1;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(super) fn extract_bracket_citations(text: &str, prefix: char) -> HashSet<usize> {
    let mut out = HashSet::new();
    let _ = replace_bracket_citations(text, prefix, |n, raw| {
        out.insert(n);
        raw.to_string()
    });
    out
}

pub(super) fn link_citations(body: &str, stems: &HashMap<usize, String>) -> String {
    replace_bracket_citations(body, 'S', |n, raw| {
        if let Some(stem) = stems.get(&n) {
            format!("[[{stem}|S{n}]]")
        } else {
            raw.to_string()
        }
    })
}

