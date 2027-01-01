use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use super::block_text;

pub const TITLE_SCAN_LINES: usize = 200;

pub const JUDGE_PROMPT_PREFIX: &str = "You are filtering a list of past AI";
pub const JUDGE_PROMPT_PREFIXES: &[&str] = &[
    JUDGE_PROMPT_PREFIX,
    "Below is a digest of one past AI coding-assistant session:",
    "Below are digests of several past AI coding-assistant sessions",
    "Below are notes from past AI coding-assistant sessions",
    "Below are past AI coding-assistant sessions about one topic,",
    "Below are notes distilled from past AI coding-assistant sessions,",
    "Below are the notes from past AI coding-assistant sessions on one",
    "Below is the current overview page of one project in the user's",
    "Classify project facts for a durable knowledge index.",
    "Below is one project's overview page from the user's",
    "Below is the catalog of the user's knowledge base:",
    "Below are pages from the user's knowledge base:",
    "Each line below describes a past AI coding-assistant session:",
];
pub const JUDGE_SESSION_TITLE: &str = "cw search judge";

pub fn is_judge_prompt(text: &str) -> bool {
    let t = text.trim_start();
    JUDGE_PROMPT_PREFIXES.iter().any(|p| t.starts_with(p))
}

pub fn is_judge_cwd(cwd: Option<&str>) -> bool {
    let Some(cwd) = cwd.filter(|s| !s.is_empty()) else {
        return false;
    };
    let trimmed = cwd.trim_end_matches(['/', '\\']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    base.starts_with("cw-judge-")
}

pub const HANDOFF_PROMPT_PREFIX: &str = "Continue the work from this ";
pub const HANDOFF_SESSION_TITLE: &str = "cw handoff";

pub const IMAGE_MESSAGE_PREFIX: &str = "[Image:";
pub const IMAGE_REFERENCE_PREFIXES: &[&str] = &["<image_local_path", "@image#"];
pub const RESUME_SEED_PREFIX: &str = "Continue from where you left off";
pub const OPENCLAW_CTX_PREFIX: &str = "Conversation info: ⟦openclaw:ctx⟧";
pub const CONTINUATION_PROMPT_PREFIX: &str =
    "This session is being continued from a previous conversation";
pub const CODEX_APPROVAL_PROMPT_PREFIX: &str = "The following is the Codex agent history";
pub const CODEX_APPROVAL_SESSION_TITLE: &str = "codex approval review";
pub const AGY_APPROVAL_SESSION_TITLE: &str = "agy approval review";

pub const SEED_PREFIXES: &[&str] = &[
    JUDGE_PROMPT_PREFIX,
    HANDOFF_PROMPT_PREFIX,
    CODEX_APPROVAL_PROMPT_PREFIX,
];

pub const TOOL_STARTED_TITLES: &[&str] = &[
    JUDGE_SESSION_TITLE,
    CODEX_APPROVAL_SESSION_TITLE,
    AGY_APPROVAL_SESSION_TITLE,
    "ai search judge",
    "Guardian review",
];

pub const TRIVIAL_TITLES: &[&str] = &[
    "yes",
    "no",
    "ok",
    "okay",
    "sure",
    "yep",
    "yeah",
    "nope",
    "please",
    "continue",
    "go ahead",
    "do it",
    "thanks",
    "thank you",
    "correct",
    "proceed",
    "fine",
    "alright",
    "got it",
    "sounds good",
    "lgtm",
    "you decide",
    "your call",
    "you pick",
    "you choose",
    "your choice",
    "up to you",
    "hi",
    "hello",
    "中文",
    "用中文",
    "说中文",
    "请用中文",
    "中文回答",
    "请用中文回答",
    "用中文回答",
    "english",
    "in english",
    "chinese",
    "in chinese",
    "英文",
    "用英文",
    "好的",
    "好",
    "好吧",
    "可以",
    "行",
    "嗯",
    "是",
    "是的",
    "对",
    "对的",
    "继续",
    "谢谢",
    "收到",
    "没问题",
    "确认",
    "同意",
    "你决定",
    "你来定",
    "greeting",
    "session greeting",
    "try again",
];

pub const INJECTED_PREFIXES: &[&str] = &[
    "<scheduled-task",
    "<system-reminder",
    "<command-message",
    "<command-name",
    "<local-command-stdout",
    "<bash-input",
    "<bash-stdout",
    "<bash-stderr",
    "<task-notification",
    "<notification id=",
    "<artifact-content-authored-by-others/>",
    "<local-command-caveat>",
    "[Request interrupted by user",
    JUDGE_PROMPT_PREFIX,
    HANDOFF_PROMPT_PREFIX,
    IMAGE_MESSAGE_PREFIX,
    CONTINUATION_PROMPT_PREFIX,
    RESUME_SEED_PREFIX,
    "<cb_summary",
    "<conversation_history_summary",
    "<image_local_path",
    "@image#",
];

pub const EMAIL_HEADER_PREFIXES: &[&str] = &[
    "From:",
    "To:",
    "Cc:",
    "Bcc:",
    "Sent:",
    "Subject:",
    "Reply-To:",
    "发件人:",
    "收件人:",
    "主题:",
    "[mailto:",
    "[答复_",
    "[转发_",
];

pub const TITLE_NOISE_PREFIXES: &[&str] = &["<!--", "[cron:"];


/// Picks the noun that agrees with `n` in number: `plural_word(1, "turn", "turns")` is
/// `"turn"`, any other count uses the plural form. Keeps "1 turn" from reading "1 turns".
pub fn plural_word<'a>(n: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if n == 1 {
        singular
    } else {
        plural
    }
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

pub fn sample_stride<T: Clone>(texts: &[T], limit: usize) -> Vec<T> {
    if limit == 0 {
        return Vec::new();
    }
    if texts.len() <= limit || limit <= 2 {
        return texts[..texts.len().min(limit)].to_vec();
    }
    let step = (texts.len() as f64) / (limit as f64);
    let mut indices = BTreeSet::new();
    for i in 0..limit {
        let idx = ((i as f64) * step) as usize;
        indices.insert(idx.min(texts.len() - 1));
    }
    indices.insert(texts.len() - 1);
    indices.into_iter().map(|i| texts[i].clone()).collect()
}

pub fn join_with_fair_budget(texts: &[String], max_chars: usize) -> String {
    if texts.is_empty() {
        return String::new();
    }
    let per_message = (max_chars / texts.len()).max(40);
    let joined = texts
        .iter()
        .map(|t| truncate_chars(t, per_message))
        .collect::<Vec<_>>()
        .join(" | ");
    truncate_chars(&joined, max_chars)
}

pub fn flatten_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

pub fn as_title(value: Option<&Value>) -> Option<String> {
    let raw = value.and_then(|v| v.as_str())?;
    let flat = flatten_whitespace(raw);
    Some(truncate_chars(&flat, 70))
}

pub fn as_title_str(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let flat = flatten_whitespace(raw);
    Some(truncate_chars(&flat, 70))
}

pub fn extract_text_from_content(content: Option<&Value>, text_types: &[&str]) -> Option<String> {
    let content = content?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = content.as_array() {
        for block in arr {
            let Some(kind) = block.get("type").and_then(|v| v.as_str()) else {
                continue;
            };
            if text_types.contains(&kind) {
                return Some(block_text(block).to_string());
            }
        }
    }
    None
}

pub fn all_text_blocks(content: Option<&Value>, text_types: &[&str]) -> Vec<String> {
    let Some(content) = content else {
        return Vec::new();
    };
    if let Some(s) = content.as_str() {
        return if !s.trim().is_empty() {
            vec![s.to_string()]
        } else {
            Vec::new()
        };
    }
    let Some(arr) = content.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for block in arr {
        let Some(kind) = block.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        if text_types.contains(&kind) {
            let t = block_text(block);
            if !t.trim().is_empty() {
                out.push(t.to_string());
            }
        }
    }
    out
}


pub fn unwrap_openclaw_ctx(text: &str) -> String {
    let stripped = text.trim_start();
    let Some(after) = stripped.strip_prefix(OPENCLAW_CTX_PREFIX) else {
        return text.to_string();
    };
    let mut rest = after.trim();
    if rest.starts_with("```") {
        if let Some(end) = rest[3..].find("```") {
            rest = &rest[3 + end + 3..];
        } else {
            rest = "";
        }
    }
    rest.trim().to_string()
}

/// Strip one or more leading `<system-reminder ...>...</system-reminder>` blocks
/// (such as MiniMax Code's `<agent-context>` header prepended to user prompts),
/// returning the trimmed remainder.
pub fn strip_leading_system_reminders(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim_start();
        let Some(after_open) = trimmed.strip_prefix("<system-reminder") else {
            return trimmed;
        };
        if !after_open.starts_with(['>', ' ', '\t', '\n', '\r']) {
            return trimmed;
        }
        let Some(open_end) = after_open.find('>') else {
            return trimmed;
        };
        let body = &after_open[open_end + 1..];
        let close = "</system-reminder>";
        let Some(close_idx) = body.find(close) else {
            return trimmed;
        };
        text = &body[close_idx + close.len()..];
    }
}

pub fn unwrap_user_query(text: &str) -> String {
    let stripped = text.trim();
    if !stripped.starts_with("<system-reminder") {
        return text.to_string();
    }
    let close = "</system-reminder>";
    let Some(end) = stripped.rfind(close) else {
        return text.to_string();
    };
    let after = &stripped[end + close.len()..];
    if let Some(start) = after.find("<user_query>") {
        let inner = &after[start + "<user_query>".len()..];
        let body = match inner.find("</user_query>") {
            Some(c) => &inner[..c],
            None => inner,
        };
        return body.trim().to_string();
    }
    text.to_string()
}

pub fn is_trivial_title(text: &str) -> bool {
    let cleaned = text
        .trim()
        .to_lowercase()
        .trim_matches(|c| matches!(c, '.' | '!' | '?'))
        .to_string();
    TRIVIAL_TITLES.contains(&cleaned.as_str())
}

pub fn is_seed_restatement(title: &str) -> bool {
    let t = title.trim();
    if let Some(rest) = t.strip_prefix("Continue ") {
        let mut chars = rest.chars().peekable();
        let mut word_len = 0;
        while let Some(&c) = chars.peek() {
            if c.is_alphanumeric() || c == '_' {
                word_len += 1;
                chars.next();
            } else {
                break;
            }
        }
        if word_len > 0 {
            let after_word: String = chars.collect();
            if let Some(after_sp) = after_word.strip_prefix(' ') {
                if let Some(after_sess) = after_sp.strip_prefix("session") {
                    if after_sess.is_empty()
                        || after_sess
                            .chars()
                            .next()
                            .is_some_and(|c| !c.is_alphanumeric() && c != '_')
                    {
                        return true;
                    }
                }
            }
        }
    }
    t.starts_with(RESUME_SEED_PREFIX)
        || t.starts_with(CONTINUATION_PROMPT_PREFIX)
        || is_judge_prompt(t)
}

pub fn is_image_only(text: &str) -> bool {
    let t = text.trim();
    t.starts_with(IMAGE_MESSAGE_PREFIX) || IMAGE_REFERENCE_PREFIXES.iter().any(|p| t.starts_with(p))
}

fn starts_with_bare_prompt(line: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(after) = trimmed.strip_prefix('$') else {
        return false;
    };
    let mut chars = after.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_whitespace() {
        return false;
    }
    chars.any(|c| !c.is_whitespace())
}

fn matches_shell_prompt(head: &str) -> bool {
    // ^[^\s@]+@[^\s@]+[^\n]*?[$#](\s|$)
    let first_line = head.split('\n').next().unwrap_or("");
    let Some(at) = first_line.find('@') else {
        return false;
    };
    let user = &first_line[..at];
    if user.is_empty() || user.chars().any(char::is_whitespace) {
        return false;
    }
    let after_at = &first_line[at + 1..];
    let mut chars = after_at.char_indices().peekable();
    let Some((_, first)) = chars.next() else {
        return false;
    };
    if first.is_whitespace() || first == '@' {
        return false;
    }
    for (idx, ch) in after_at.char_indices() {
        if matches!(ch, '$' | '#') {
            let next = after_at[idx + ch.len_utf8()..].chars().next();
            if next.is_none() || next.is_some_and(char::is_whitespace) {
                return true;
            }
        }
    }
    false
}

fn matches_ls_output(head: &str) -> bool {
    let mut chars = head.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '-' | 'd' | 'l' | 'b' | 'c' | 'p' | 's') {
        return false;
    }
    for _ in 0..9 {
        let Some(c) = chars.next() else {
            return false;
        };
        if !matches!(c, '-' | 'r' | 'w' | 'x' | 'X' | 's' | 'S' | 't' | 'T') {
            return false;
        }
    }
    chars.next().is_some_and(char::is_whitespace)
}

fn matches_path_only(head: &str) -> bool {
    let s = head.strip_prefix('~').unwrap_or(head);
    s.starts_with('/') && !s.chars().any(char::is_whitespace)
}

fn matches_pkg_log(head: &str) -> bool {
    let lower = head.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("npm") {
        r
    } else if let Some(r) = lower.strip_prefix("pnpm") {
        r
    } else if let Some(r) = lower.strip_prefix("yarn") {
        r
    } else {
        return false;
    };
    let trimmed = rest.trim_start();
    if trimmed.len() == rest.len() {
        return false;
    }
    for level in [
        "warning", "warn", "err!", "error", "notice", "info", "verb", "http",
    ] {
        if let Some(after) = trimmed.strip_prefix(level) {
            return after.is_empty()
                || after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_whitespace() || c == ':');
        }
    }
    false
}

fn prompt_head(text: &str) -> String {
    let trimmed = text.trim();
    let mut lines = trimmed.split('\n');
    let first = lines.next().unwrap_or("");
    if let Some(second) = lines.next() {
        if starts_with_bare_prompt(second) {
            return format!("{first} {}", second.trim());
        }
    }
    first.to_string()
}

pub fn is_injected_or_pasted(text: &str) -> bool {
    let stripped = text.trim();
    if stripped.is_empty() {
        return true;
    }
    if INJECTED_PREFIXES.iter().any(|p| stripped.starts_with(p)) || is_judge_prompt(stripped) {
        return true;
    }
    if matches_shell_prompt(&prompt_head(stripped)) || starts_with_bare_prompt(stripped) {
        return true;
    }
    let head = stripped.split('\n').next().unwrap_or("").trim();
    matches_ls_output(head) || matches_path_only(head) || matches_pkg_log(head)
}

fn matches_url_only(t: &str) -> bool {
    let Some(idx) = t.find("://") else {
        return false;
    };
    let scheme = &t[..idx];
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '.' | '-')) {
        return false;
    }
    let rest = &t[idx + 3..];
    !rest.is_empty() && !rest.chars().any(char::is_whitespace)
}

fn matches_log_line(t: &str) -> bool {
    let b = t.as_bytes();
    if b.len() < 19 {
        return false;
    }
    b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && (b[10] == b' ' || b[10] == b'T')
        && b[11..13].iter().all(u8::is_ascii_digit)
        && b[13] == b':'
        && b[14..16].iter().all(u8::is_ascii_digit)
        && b[16] == b':'
        && b[17..19].iter().all(u8::is_ascii_digit)
}

fn has_banner_run(t: &str) -> bool {
    let mut run = 0usize;
    for ch in t.chars() {
        if ('\u{2500}'..='\u{259f}').contains(&ch) {
            run += 1;
            if run >= 6 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

pub fn title_says_nothing(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t == "(no title)" {
        return true;
    }
    if is_trivial_title(t) || is_injected_or_pasted(t) {
        return true;
    }
    if matches_url_only(t) || matches_log_line(t) || has_banner_run(t) {
        return true;
    }
    if TITLE_NOISE_PREFIXES.iter().any(|p| t.starts_with(p))
        || EMAIL_HEADER_PREFIXES.iter().any(|p| t.starts_with(p))
    {
        return true;
    }
    t.chars().count() > 40
        && !t.chars().any(char::is_whitespace)
        && t.chars().any(|c| c.is_uppercase())
        && t.chars().any(|c| c.is_lowercase())
        && t.chars().any(|c| c.is_ascii_digit())
}

pub fn title_or_placeholder(title: Option<String>, fallback: Option<String>) -> String {
    let chosen = title.or(fallback);
    if let Some(ref text) = chosen {
        if is_judge_prompt(text) {
            return JUDGE_SESSION_TITLE.to_string();
        }
        if let Some(after) = text.strip_prefix(HANDOFF_PROMPT_PREFIX) {
            let word: String = after
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !word.is_empty() {
                return format!("{HANDOFF_SESSION_TITLE} from {word}");
            }
            return HANDOFF_SESSION_TITLE.to_string();
        }
        if text.starts_with(CODEX_APPROVAL_PROMPT_PREFIX) {
            return CODEX_APPROVAL_SESSION_TITLE.to_string();
        }
        return text.clone();
    }
    "(no title)".to_string()
}


/// Shift every Markdown `#... ` heading down one `#` level (matching `re.sub(r"(?m)^(#+) ", r"#\1 ", text)`).
pub fn indent_md_headings(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    for (idx, chunk) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let hashes = chunk.bytes().take_while(|&b| b == b'#').count();
        if hashes > 0 && chunk.as_bytes().get(hashes) == Some(&b' ') {
            out.push('#');
        }
        out.push_str(chunk);
    }
    out
}

pub fn han() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[\x{3400}-\x{9fff}\x{f900}-\x{faff}\x{20000}-\x{323af}]+").unwrap()
    })
}

/// Space-separate the characters of every Han run, as the `han` columns store them.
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

/// The FTS phrase for the longest Han run in `term`, if any.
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
