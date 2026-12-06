use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::common::{
    flatten_whitespace, for_each_line_lossy, is_image_only, is_injected_or_pasted, truncate_chars,
    unwrap_openclaw_ctx, StorePaths, TOOLS,
};
use crate::model::LightRecord;
use crate::scan::{literal_texts, session_literal_scan_files, LiteralPattern, LITERAL_SCAN_LIMIT};
use crate::stores::{agy, opencode, zcode};

const STOP_WORDS: &[&str] = &[
    "the", "a", "an", "of", "to", "in", "on", "for", "and", "or", "with", "about", "find",
    "search", "please", "session", "sessions", "what", "how", "this", "that", "这个", "那个",
    "会话", "之前", "相关", "查找", "搜索", "一下", "帮我", "什么", "如何", "怎么", "请问",
];

fn is_stop_word(low: &str) -> bool {
    STOP_WORDS.contains(&low)
}

fn is_ascii_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | ':' | '+' | '-')
}

fn is_cjk_run_char(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}

fn extract_tokens(topic: &str) -> Vec<(String, bool)> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = topic.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if is_ascii_token_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_ascii_token_char(chars[i]) {
                i += 1;
            }
            let tok: String = chars[start..i].iter().collect();
            tokens.push((tok, true));
        } else if is_cjk_run_char(chars[i]) {
            let start = i;
            while i < chars.len() && is_cjk_run_char(chars[i]) {
                i += 1;
            }
            let tok: String = chars[start..i].iter().collect();
            tokens.push((tok, false));
        } else {
            i += 1;
        }
    }
    tokens
}

fn extract_ascii_subwords(token: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in token.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn pattern_groups(topic: &str) -> Option<(LiteralPattern, Vec<Vec<LiteralPattern>>)> {
    let topic = flatten_whitespace(topic);
    if topic.is_empty() {
        return None;
    }
    let exact_pat = LiteralPattern::new(&topic);
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(topic.to_lowercase());
    let mut groups: Vec<Vec<LiteralPattern>> = Vec::new();
    let mut total = 0usize;

    for (token, is_ascii) in extract_tokens(&topic) {
        if total >= 16 {
            break;
        }
        let mut raw_terms = vec![token.clone()];
        if is_ascii {
            raw_terms.extend(extract_ascii_subwords(&token));
        } else {
            let chars: Vec<char> = token.chars().collect();
            for i in 0..chars.len().saturating_sub(1) {
                raw_terms.push(chars[i..i + 2].iter().collect());
            }
        }
        let mut group = Vec::new();
        for raw in raw_terms {
            let low = raw.to_lowercase();
            if is_stop_word(&low) || low.chars().count() < 2 || seen.contains(&low) {
                continue;
            }
            seen.insert(low);
            group.push(LiteralPattern::new(&raw));
            total += 1;
            if total >= 16 {
                break;
            }
        }
        if !group.is_empty() {
            groups.push(group);
        }
    }

    Some((exact_pat, groups))
}

#[derive(Clone)]
struct Window {
    center: Vec<char>,
    relative: usize,
    before: Vec<char>,
    following: Vec<char>,
}

#[derive(Clone)]
struct BucketEntry {
    exact_win: Option<Window>,
    matched_groups: Vec<usize>,
    windows: HashMap<usize, Window>,
    order: usize,
    location: String,
    has_exact: bool,
    group_count: usize,
}

struct PendingHit {
    exact_pos: Option<usize>,
    matched_groups: Vec<(usize, usize)>,
    order: usize,
    source: String,
    location: String,
    text_chars: Vec<char>,
    before: Vec<char>,
}

fn tail_chars(chars: &[char], n: usize) -> Vec<char> {
    let start = chars.len().saturating_sub(n);
    chars[start..].to_vec()
}

fn window_for(text_chars: &[char], pos: usize, before: &[char], following: &[char]) -> Window {
    let begin = pos.saturating_sub(100);
    let end = (begin + 260).min(text_chars.len());
    let mut center = Vec::with_capacity((end - begin) + 2);
    if begin > 0 {
        center.push('…');
    }
    center.extend_from_slice(&text_chars[begin..end]);
    if end < text_chars.len() {
        center.push('…');
    }
    let relative = pos - begin + usize::from(begin > 0);
    let follow_len = following.len().min(65);
    Window {
        center,
        relative,
        before: before.to_vec(),
        following: following[..follow_len].to_vec(),
    }
}

struct ExcerptState {
    exact_pat: LiteralPattern,
    groups: Vec<Vec<LiteralPattern>>,
    max_chars: usize,
    df: Vec<usize>,
    buckets: HashMap<Option<usize>, Vec<BucketEntry>>,
    previous: (String, Vec<char>),
    pending: Option<PendingHit>,
    order: usize,
}

impl ExcerptState {
    fn new(topic: &str, max_chars: usize) -> Option<Self> {
        if max_chars < 120 {
            return None;
        }
        let (exact_pat, groups) = pattern_groups(topic)?;
        let n_groups = groups.len();
        Some(Self {
            exact_pat,
            groups,
            max_chars,
            df: vec![0; n_groups],
            buckets: HashMap::new(),
            previous: (String::new(), Vec::new()),
            pending: None,
            order: 0,
        })
    }

    fn keep(&mut self, hit: PendingHit, following: &[char]) {
        if hit.matched_groups.is_empty() && hit.exact_pos.is_none() {
            return;
        }
        let mut windows = HashMap::with_capacity(hit.matched_groups.len());
        let mut group_ids = Vec::with_capacity(hit.matched_groups.len());
        for (gi, pos) in &hit.matched_groups {
            windows.insert(
                *gi,
                window_for(&hit.text_chars, *pos, &hit.before, following),
            );
            group_ids.push(*gi);
        }
        let exact_win = hit
            .exact_pos
            .map(|pos| window_for(&hit.text_chars, pos, &hit.before, following));
        let entry = BucketEntry {
            has_exact: exact_win.is_some(),
            group_count: group_ids.len(),
            exact_win,
            matched_groups: group_ids.clone(),
            windows,
            order: hit.order,
            location: truncate_chars(&hit.location, 40),
        };
        let target_keys: Vec<Option<usize>> = if group_ids.is_empty() {
            vec![None]
        } else {
            group_ids.into_iter().map(Some).collect()
        };
        for key in target_keys {
            let bucket = self.buckets.entry(key).or_default();
            bucket.push(entry.clone());
            bucket.sort_by(|a, b| {
                (b.has_exact, b.group_count, Reverse(b.order)).cmp(&(
                    a.has_exact,
                    a.group_count,
                    Reverse(a.order),
                ))
            });
            if bucket.len() > 2 {
                bucket.truncate(2);
            }
        }
    }

    fn push(&mut self, source: String, location: String, raw: &str) {
        let cur_order = self.order;
        self.order += 1;

        if raw.trim().is_empty() {
            return;
        }
        let unwrapped = unwrap_openclaw_ctx(raw);
        if is_injected_or_pasted(&unwrapped) || is_image_only(&unwrapped) {
            return;
        }
        let text = flatten_whitespace(&unwrapped);
        if text.is_empty() {
            return;
        }
        let text_chars: Vec<char> = text.chars().collect();
        if let Some(pending) = self.pending.take() {
            if pending.source == source {
                self.keep(pending, &text_chars);
            } else {
                self.keep(pending, &[]);
            }
        }

        let exact_pos = self.exact_pat.find_char_offset(&text);
        let mut matched_groups = Vec::new();
        for (gi, group) in self.groups.iter().enumerate() {
            for pat in group {
                if let Some(pos) = pat.find_char_offset(&text) {
                    matched_groups.push((gi, pos));
                    self.df[gi] += 1;
                    break;
                }
            }
        }

        if exact_pos.is_some() || !matched_groups.is_empty() {
            let before = if self.previous.0 == source {
                self.previous.1.clone()
            } else {
                Vec::new()
            };
            self.pending = Some(PendingHit {
                exact_pos,
                matched_groups,
                order: cur_order,
                source: source.clone(),
                location,
                text_chars: text_chars.clone(),
                before,
            });
        }
        self.previous = (source, tail_chars(&text_chars, 65));
    }

    fn finish(mut self) -> String {
        if let Some(pending) = self.pending.take() {
            self.keep(pending, &[]);
        }
        if self.buckets.is_empty() {
            return String::new();
        }
        let mut unique: HashMap<usize, BucketEntry> = HashMap::new();
        for bucket in self.buckets.into_values() {
            for entry in bucket {
                unique.insert(entry.order, entry);
            }
        }
        let mut entries: Vec<BucketEntry> = unique.into_values().collect();
        entries.sort_by(|a, b| {
            let rarity_a: f64 = a
                .matched_groups
                .iter()
                .filter(|&&gi| self.df[gi] > 0)
                .map(|&gi| 1.0 / (self.df[gi] as f64))
                .sum();
            let rarity_b: f64 = b
                .matched_groups
                .iter()
                .filter(|&&gi| self.df[gi] > 0)
                .map(|&gi| 1.0 / (self.df[gi] as f64))
                .sum();
            b.has_exact
                .cmp(&a.has_exact)
                .then_with(|| {
                    rarity_b
                        .partial_cmp(&rarity_a)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| b.group_count.cmp(&a.group_count))
                .then_with(|| a.order.cmp(&b.order))
        });
        entries.truncate(2);
        if entries.is_empty() {
            return String::new();
        }

        let prefix = "[query context] ";
        let budget = (self.max_chars - prefix.len() - 3 * (entries.len() - 1)) / entries.len();
        let neighbors = budget >= 300;
        let mut parts = Vec::with_capacity(entries.len());

        for entry in entries {
            let win = if let Some(ref ew) = entry.exact_win {
                ew
            } else {
                let mut best_gi = entry.matched_groups[0];
                let mut best_score = -1.0f64;
                for &gi in &entry.matched_groups {
                    let s = if self.df[gi] > 0 {
                        1.0 / (self.df[gi] as f64)
                    } else {
                        0.0
                    };
                    if s > best_score {
                        best_score = s;
                        best_gi = gi;
                    }
                }
                &entry.windows[&best_gi]
            };

            let label = format!("[{}] ", entry.location);
            let lead = if !win.before.is_empty() && neighbors {
                let tail: String = tail_chars(&win.before, 35).into_iter().collect();
                format!("Before: {tail}\n")
            } else {
                String::new()
            };
            let tail = if !win.following.is_empty() && neighbors {
                let head: String = win.following.iter().take(35).collect();
                format!("\nAfter: {head}")
            } else {
                String::new()
            };
            let width = (budget as isize
                - label.chars().count() as isize
                - lead.chars().count() as isize
                - tail.chars().count() as isize
                - "Match: ".len() as isize)
                .max(1) as usize;
            let begin = win.relative.saturating_sub(width / 3);
            let end = (begin + width).min(win.center.len());
            let match_str: String = win.center[begin..end].iter().collect();
            parts.push(format!("{label}{lead}Match: {match_str}{tail}"));
        }

        format!("{prefix}{}", parts.join(" | "))
    }
}

pub fn excerpt_from_iter<I>(texts: I, topic: &str, max_chars: usize) -> String
where
    I: IntoIterator<Item = (String, String, String)>,
{
    let Some(mut state) = ExcerptState::new(topic, max_chars) else {
        return String::new();
    };
    for (source, location, raw) in texts {
        state.push(source, location, &raw);
    }
    state.finish()
}

pub fn context_for(
    paths: &StorePaths,
    record: &LightRecord,
    topic: &str,
    max_chars: usize,
) -> String {
    let has_loc = match record.tool.as_str() {
        "codex" | "zcode" | "opencode" | "agy" => !record.id.is_empty(),
        "kimi" => record
            .dir
            .as_ref()
            .is_some_and(|d| !d.as_os_str().is_empty()),
        _ => record
            .path
            .as_ref()
            .is_some_and(|p| !p.as_os_str().is_empty()),
    };
    if !has_loc {
        return String::new();
    }

    let Some(mut state) = ExcerptState::new(topic, max_chars) else {
        return String::new();
    };

    match record.tool.as_str() {
        "agy" | "opencode" | "zcode" => {
            let texts = match record.tool.as_str() {
                "agy" => agy::all_texts(paths, &record.id, true),
                "opencode" => opencode::all_texts(paths, &record.id, true),
                _ => zcode::all_texts(paths, &record.id, true),
            };
            for (i, text) in texts.into_iter().enumerate() {
                state.push(
                    record.tool.clone(),
                    format!("{} part {}", record.tool, i + 1),
                    &text,
                );
            }
        }
        tool if TOOLS.contains(&tool) => {
            let scan_as = if tool == "pi" { "step" } else { tool };
            for path in session_literal_scan_files(paths, record) {
                let path_str = path.to_string_lossy().into_owned();
                let base = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                let is_jsonl = path_str.ends_with(".jsonl") || path_str.ends_with(".jsonl.zst");
                for_each_line_lossy(&path, |idx0, raw| {
                    let i = idx0 + 1;
                    if i > LITERAL_SCAN_LIMIT {
                        return false;
                    }
                    if is_jsonl {
                        if let Ok(entry) = serde_json::from_str::<Value>(raw) {
                            for text in literal_texts(scan_as, &entry) {
                                state.push(path_str.clone(), format!("{base}:{i}"), &text);
                            }
                        }
                    } else {
                        state.push(path_str.clone(), format!("{base}:{i}"), raw);
                    }
                    true
                });
            }
        }
        _ => {}
    }

    state.finish()
}

pub fn note_context(body: &str, topic: &str, max_chars: usize) -> String {
    let lines = body.lines().enumerate().filter_map(|(i, text)| {
        if text.starts_with("原文 / Transcript") || text.starts_with("- `cw show ") {
            None
        } else {
            Some((
                "note".to_string(),
                format!("note line {}", i + 1),
                text.to_string(),
            ))
        }
    });
    excerpt_from_iter(lines, topic, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_groups_filters_stop_words_builds_cjk_bigrams_and_caps_at_16() {
        assert!(pattern_groups("   ").is_none());
        let (_exact, groups) = pattern_groups("please find 编译器优化 in foo/bar_baz").unwrap();
        // "please", "find", "in" are stop words; "编译器优化" produces full + bigrams;
        // "foo/bar_baz" produces full + "foo", "bar_baz".
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 5);
        assert_eq!(groups[1].len(), 3);

        let (_exact2, many) = pattern_groups(
            "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma",
        )
        .unwrap();
        let total: usize = many.iter().map(Vec::len).sum();
        assert_eq!(total, 16);
    }

    #[test]
    fn excerpt_idf_ranking_and_neighbor_context() {
        let texts = vec![
            (
                "s".to_string(),
                "a.jsonl:1".to_string(),
                "Earlier unrelated setup note".to_string(),
            ),
            (
                "s".to_string(),
                "a.jsonl:2".to_string(),
                "First discussion mentions foo helper".to_string(),
            ),
            (
                "s".to_string(),
                "a.jsonl:3".to_string(),
                "Following details after foo".to_string(),
            ),
            (
                "s".to_string(),
                "a.jsonl:10".to_string(),
                "Another mention of foo".to_string(),
            ),
            (
                "s".to_string(),
                "a.jsonl:11".to_string(),
                "Rarest ssh key rotation details".to_string(),
            ),
        ];
        let out = excerpt_from_iter(texts, "foo ssh", 800);
        assert!(out.starts_with("[query context] "));
        assert!(out.contains("[a.jsonl:11]"));
        assert!(out.contains("Before:"));
        assert!(out.contains("Match:"));
        assert!(out.contains("After:"));
    }

    #[test]
    fn note_context_skips_transcript_pointers() {
        let body = "## Summary\n原文 / Transcript aria2c\n- `cw show claude 123` aria2c\nImplemented aria2c download queue\n";
        let ctx = note_context(body, "aria2c", 600);
        assert!(ctx.contains("Implemented aria2c download queue"));
        assert!(!ctx.contains("cw show"));
        assert!(!ctx.contains("原文"));
    }
}
