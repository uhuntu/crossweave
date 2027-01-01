use std::collections::{BTreeSet, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub const TOOLS: &[&str] = &[
    "claude", "codex", "kimi", "step", "pi", "opencode", "zcode", "agy", "kiro", "mcode",
];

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

const WINDOWS_SKIP_USERS: &[&str] = &[
    "all users",
    "default",
    "default user",
    "public",
    "codexsandboxoffline",
];

const HOME_STORE_MARKERS: &[&str] = &[
    ".claude",
    ".codex",
    ".kimi-code",
    ".stepcode",
    ".pi",
    ".zcode",
    ".gemini",
    ".codebuddy",
    ".workbuddy",
    ".workbuddy-ai",
];

#[derive(Debug, Clone)]
pub struct StorePaths {
    pub home: PathBuf,
    pub claude_projects: PathBuf,
    pub codex_home: PathBuf,
    pub kimi_home: PathBuf,
    pub kiro_home: PathBuf,
    pub step_sessions: PathBuf,
    pub pi_sessions: PathBuf,
    pub opencode_db: PathBuf,
    pub zcode_db: PathBuf,
    pub zcode_tui_memo: PathBuf,
    pub agy_dir: PathBuf,
    pub agy_cli_dir: PathBuf,
    pub agy_acp_dir: PathBuf,
    pub agy_titles_file: PathBuf,
    pub extra_homes_file: PathBuf,
    pub list_cache_file: PathBuf,
    pub deleted_dir: PathBuf,
    pub handoff_dir: PathBuf,
    pub machines_dir: PathBuf,
    pub vault_dir: Option<PathBuf>,
    pub extra_homes: Vec<PathBuf>,
}

impl StorePaths {
    pub fn from_env() -> Self {
        let home = resolve_home_dir();
        let xdg_data_home = env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        let step_sessions = env::var_os("STEP_CODING_AGENT_SESSION_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".stepcode").join("agent").join("sessions"));

        let pi_sessions = env::var_os("PI_CODING_AGENT_SESSION_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let agent_dir = env::var_os("PI_CODING_AGENT_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".pi").join("agent"));
                agent_dir.join("sessions")
            });

        let data_share = xdg_data_home
            .clone()
            .unwrap_or_else(|| home.join(".local").join("share"));

        let opencode_db = data_share.join("opencode").join("opencode.db");

        let machines_dir = env::var_os("CROSSWEAVE_MACHINES_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config").join("crossweave").join("machines"));

        let default_vault_base = xdg_data_home
            .or_else(|| {
                if cfg!(windows) {
                    env::var_os("LOCALAPPDATA")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| home.join(".local").join("share"));
        let default_vault = default_vault_base.join("crossweave").join("notes");

        let vault_candidate = match env::var("CW_VAULT") {
            Ok(raw) if !raw.trim().is_empty() => expand_user_path(raw.trim(), &home),
            _ => default_vault,
        };
        let vault_dir = if vault_candidate.is_dir() {
            Some(vault_candidate)
        } else {
            None
        };

        let extra_homes_file = home.join(".config").join("crossweave").join("homes");
        let extra_homes = resolve_extra_homes(
            &home,
            env::var_os("CROSSWEAVE_EXTRA_HOMES").as_deref(),
            &extra_homes_file,
        );

        let cache_root = home.join(".cache").join("crossweave");
        Self {
            claude_projects: home.join(".claude").join("projects"),
            codex_home: home.join(".codex"),
            kimi_home: home.join(".kimi-code"),
            kiro_home: home.join(".kiro"),
            step_sessions,
            pi_sessions,
            opencode_db,
            zcode_db: home.join(".zcode").join("cli").join("db").join("db.sqlite"),
            zcode_tui_memo: cache_root.join("zcode-no-tui.json"),
            agy_dir: home.join(".gemini").join("antigravity"),
            agy_cli_dir: home.join(".gemini").join("antigravity-cli"),
            agy_acp_dir: home.join(".gemini").join("antigravity-acp"),
            agy_titles_file: home
                .join(".config")
                .join("crossweave")
                .join("agy_titles.json"),
            extra_homes_file,
            list_cache_file: cache_root.join("last_list.json"),
            deleted_dir: cache_root.join("deleted"),
            handoff_dir: cache_root.join("handoffs"),
            machines_dir,
            vault_dir,
            extra_homes,
            home,
        }
    }

    /// Build a default `StorePaths` rooted at a synthetic `home` (useful in tests).
    pub fn for_home(home: impl AsRef<Path>) -> Self {
        let home = home.as_ref().to_path_buf();
        let data_share = home.join(".local").join("share");
        let cache_root = home.join(".cache").join("crossweave");
        let default_vault = data_share.join("crossweave").join("notes");
        let vault_dir = if default_vault.is_dir() {
            Some(default_vault)
        } else {
            None
        };
        let extra_homes_file = home.join(".config").join("crossweave").join("homes");
        let extra_homes = resolve_extra_homes(&home, None, &extra_homes_file);
        Self {
            claude_projects: home.join(".claude").join("projects"),
            codex_home: home.join(".codex"),
            kimi_home: home.join(".kimi-code"),
            kiro_home: home.join(".kiro"),
            step_sessions: home.join(".stepcode").join("agent").join("sessions"),
            pi_sessions: home.join(".pi").join("agent").join("sessions"),
            opencode_db: data_share.join("opencode").join("opencode.db"),
            zcode_db: home.join(".zcode").join("cli").join("db").join("db.sqlite"),
            zcode_tui_memo: cache_root.join("zcode-no-tui.json"),
            agy_dir: home.join(".gemini").join("antigravity"),
            agy_cli_dir: home.join(".gemini").join("antigravity-cli"),
            agy_acp_dir: home.join(".gemini").join("antigravity-acp"),
            agy_titles_file: home
                .join(".config")
                .join("crossweave")
                .join("agy_titles.json"),
            extra_homes_file,
            list_cache_file: cache_root.join("last_list.json"),
            deleted_dir: cache_root.join("deleted"),
            handoff_dir: cache_root.join("handoffs"),
            machines_dir: home.join(".config").join("crossweave").join("machines"),
            vault_dir,
            extra_homes,
            home,
        }
    }

    /// Return a cloned `StorePaths` with `extra` ensured in `extra_homes`.
    pub fn with_extra_home(&self, extra: Option<&str>) -> Self {
        let Some(raw) = extra.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.clone();
        };
        let expanded = expand_user_path(raw, &self.home);
        if !expanded.is_dir() {
            return self.clone();
        }
        let home_real = fs::canonicalize(&self.home).unwrap_or_else(|_| self.home.clone());
        let target_real = fs::canonicalize(&expanded).unwrap_or_else(|_| expanded.clone());
        if target_real == home_real {
            return self.clone();
        }
        if self.extra_homes.iter().any(|h| {
            let h_real = fs::canonicalize(h).unwrap_or_else(|_| h.clone());
            h_real == target_real || h_real.starts_with(&target_real)
        }) {
            return self.clone();
        }
        let mut cloned = self.clone();
        cloned.extra_homes.push(expanded);
        cloned
    }
}

pub fn resolve_home_dir() -> PathBuf {
    if let Some(h) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    #[cfg(windows)]
    if let Some(h) = env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    PathBuf::from(".")
}

pub fn expand_user_path(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn expand_extra_home(raw: &str, home: &Path) -> Vec<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let expanded = expand_user_path(trimmed, home);
    if !expanded.is_dir() {
        return Vec::new();
    }
    let has_store = HOME_STORE_MARKERS.iter().any(|m| expanded.join(m).is_dir());
    let users_dir = expanded.join("Users");
    if !has_store && users_dir.is_dir() {
        let Ok(entries) = fs::read_dir(&users_dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        let mut found = Vec::new();
        for name in names {
            if WINDOWS_SKIP_USERS.contains(&name.to_ascii_lowercase().as_str()) {
                continue;
            }
            let cand = users_dir.join(&name);
            let Ok(meta) = fs::symlink_metadata(&cand) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            found.push(cand);
        }
        return found;
    }
    vec![expanded]
}

fn resolve_extra_homes(
    home: &Path,
    env_val: Option<&std::ffi::OsStr>,
    extra_homes_file: &Path,
) -> Vec<PathBuf> {
    let raw_entries: Vec<String> = if let Some(val) = env_val {
        env::split_paths(val)
            .filter_map(|p| p.into_os_string().into_string().ok())
            .filter(|s| !s.trim().is_empty())
            .collect()
    } else if extra_homes_file.is_file() {
        match fs::read(extra_homes_file) {
            Ok(bytes) => String::from_utf8_lossy(&bytes)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect(),
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };

    if raw_entries.is_empty() {
        return Vec::new();
    }

    let primary_real = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let mut seen: HashSet<PathBuf> = HashSet::new();
    seen.insert(primary_real);
    let mut result = Vec::new();
    for raw in raw_entries {
        for cand in expand_extra_home(&raw, home) {
            let real = fs::canonicalize(&cand).unwrap_or_else(|_| cand.clone());
            if seen.insert(real) {
                result.push(cand);
            }
        }
    }
    result
}

pub fn now_epoch_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn spawnable(argv: &[String]) -> Vec<String> {
    #[cfg(not(windows))]
    {
        argv.to_vec()
    }
    #[cfg(windows)]
    {
        if argv.is_empty() {
            return Vec::new();
        }
        let Some(found) = find_on_path_win(&argv[0]) else {
            return argv.to_vec();
        };
        let lower = found.to_string_lossy().to_ascii_lowercase();
        if !lower.ends_with(".cmd") && !lower.ends_with(".bat") {
            return argv.to_vec();
        }
        if let Ok(text) = fs::read_to_string(&found) {
            if let Some(rel) = extract_npm_shim_target(&text) {
                if let Some(here) = found.parent() {
                    let mut target = here.to_path_buf();
                    for seg in rel.split('\\') {
                        target.push(seg);
                    }
                    if target.is_file() {
                        let target_str = target.to_string_lossy().into_owned();
                        if target_str.to_ascii_lowercase().ends_with(".exe") {
                            let mut out = vec![target_str];
                            out.extend(argv[1..].iter().cloned());
                            return out;
                        }
                        let local_node = here.join("node.exe");
                        let node = if local_node.is_file() {
                            local_node.to_string_lossy().into_owned()
                        } else {
                            "node".to_string()
                        };
                        let mut out = vec![node, target_str];
                        out.extend(argv[1..].iter().cloned());
                        return out;
                    }
                }
            }
        }
        let comspec = env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
        let mut out = vec![
            comspec,
            "/c".to_string(),
            found.to_string_lossy().into_owned(),
        ];
        out.extend(argv[1..].iter().cloned());
        out
    }
}

#[cfg(windows)]
fn find_on_path_win(cmd: &str) -> Option<PathBuf> {
    let p = Path::new(cmd);
    if p.components().count() > 1 {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_env = env::var_os("PATH")?;
    let pathext = env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let exts: Vec<String> = pathext.split(';').map(|s| s.to_string()).collect();
    for dir in env::split_paths(&path_env) {
        let direct = dir.join(cmd);
        if direct.is_file() {
            return Some(direct);
        }
        for ext in &exts {
            let cand = dir.join(format!("{cmd}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[cfg(windows)]
fn extract_npm_shim_target(content: &str) -> Option<String> {
    let marker = "\"%dp0%\\";
    let start = content.find(marker)? + marker.len();
    let end_quote = content[start..].find('"')?;
    let rel = &content[start..start + end_quote];
    let after = content[start + end_quote + 1..].trim_start();
    if after.starts_with("%*") {
        Some(rel.to_string())
    } else {
        None
    }
}

/// Read lines from a plain file or `.zst` compressed file, tolerating invalid UTF-8
/// (replaced with U+FFFD) and truncated/missing files.
pub fn for_each_line_lossy<F>(path: &Path, mut cb: F)
where
    F: FnMut(usize, &str) -> bool,
{
    let is_zst = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("zst"))
        .unwrap_or(false);

    let Ok(file) = File::open(path) else {
        return;
    };

    if is_zst {
        let Ok(decoder) = zstd::stream::read::Decoder::new(file) else {
            return;
        };
        read_buf_lines_lossy(BufReader::new(decoder), &mut cb);
    } else {
        read_buf_lines_lossy(BufReader::new(file), &mut cb);
    }
}

fn read_buf_lines_lossy<R: BufRead, F>(mut reader: R, cb: &mut F)
where
    F: FnMut(usize, &str) -> bool,
{
    let mut buf = Vec::with_capacity(4096);
    let mut idx = 0usize;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                let s = String::from_utf8_lossy(&buf);
                let line = if idx == 0 {
                    s.trim_start_matches('\u{feff}')
                } else {
                    s.as_ref()
                };
                if !cb(idx, line) {
                    break;
                }
                idx += 1;
            }
            Err(_) => break,
        }
    }
}

pub fn read_json(path: &Path) -> Option<Value> {
    let mut file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok()
}

pub fn read_jsonl(path: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    for_each_line_lossy(path, |_idx, line| {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                out.push(val);
            }
        }
        true
    });
    out
}

pub fn dict_field<'a>(obj: &'a Value, key: &str) -> Option<&'a serde_json::Map<String, Value>> {
    obj.get(key).and_then(|v| v.as_object())
}

pub fn list_field<'a>(obj: &'a Value, key: &str) -> &'a [Value] {
    obj.get(key)
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub fn block_text(block: &Value) -> &str {
    block.get("text").and_then(|v| v.as_str()).unwrap_or("")
}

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

pub fn decode_project_dir_name(proj_dir: &str) -> String {
    let bytes = proj_dir.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b'-' && bytes[2] == b'-' {
        let drive = bytes[0] as char;
        let rest = proj_dir[2..].trim_start_matches('-');
        return format!("{drive}:/{}", collapse_dashes_to_slashes(rest));
    }
    if !proj_dir.starts_with('-') {
        return proj_dir.to_string();
    }
    let mut collapsed = collapse_dashes_to_slashes(proj_dir);
    let cb = collapsed.as_bytes();
    if cb.len() >= 3 && cb[0] == b'/' && cb[1].is_ascii_alphabetic() && cb[2] == b'/' {
        let drive = cb[1] as char;
        collapsed = format!("{drive}:{}", &collapsed[2..]);
    }
    let trimmed = collapsed.trim_end_matches('/');
    if trimmed.is_empty() {
        collapsed
    } else {
        trimmed.to_string()
    }
}

fn collapse_dashes_to_slashes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_dash = false;
    for ch in s.chars() {
        if ch == '-' {
            if !prev_dash {
                out.push('/');
                prev_dash = true;
            }
        } else {
            out.push(ch);
            prev_dash = false;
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

pub fn relative_time(ts: f64, now: f64) -> String {
    if ts.is_nan() || ts <= 0.0 {
        return "?".to_string();
    }
    let mut delta = now - ts;
    if delta < 0.0 {
        delta = 0.0;
    }
    if delta < 60.0 {
        return "just now".to_string();
    }
    if delta < 3600.0 {
        return format!("{}m ago", (delta / 60.0) as i64);
    }
    if delta < 86400.0 {
        return format!("{}h ago", (delta / 3600.0) as i64);
    }
    if delta < 30.0 * 86400.0 {
        return format!("{}d ago", (delta / 86400.0) as i64);
    }
    format!("{}mo ago", (delta / (30.0 * 86400.0)) as i64)
}

pub fn is_win_path(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || b.starts_with(b"\\\\")
}

pub fn windows_path_key(path: &str) -> String {
    let s = path.replace('/', "\\");
    let mut prefix = String::new();
    let rest: &str;
    if let Some(after_unc) = s.strip_prefix("\\\\") {
        let mut parts = after_unc.split('\\').filter(|p| !p.is_empty());
        if let (Some(srv), Some(share)) = (parts.next(), parts.next()) {
            prefix = format!("\\\\{srv}\\{share}");
            let mut stack: Vec<String> = Vec::new();
            for p in after_unc.split('\\').skip(2) {
                match p {
                    "" | "." => {}
                    ".." => {
                        stack.pop();
                    }
                    other => stack.push(other.to_string()),
                }
            }
            if stack.is_empty() {
                return format!("{prefix}\\").to_lowercase();
            }
            return format!("{prefix}\\{}", stack.join("\\")).to_lowercase();
        }
        return s.to_lowercase();
    } else if s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
        prefix = s[..2].to_string();
        rest = &s[2..];
    } else {
        rest = &s;
    }

    let is_abs = rest.starts_with('\\');
    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('\\') {
        match seg {
            "" | "." => {}
            ".." => {
                if !stack.is_empty() && stack.last() != Some(&"..") {
                    stack.pop();
                } else if !is_abs {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    let normalized = if is_abs {
        format!("{prefix}\\{}", stack.join("\\"))
    } else if stack.is_empty() {
        format!("{prefix}.")
    } else {
        format!("{prefix}{}", stack.join("\\"))
    };
    normalized.to_lowercase()
}

fn lexically_normalize_path(p: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            c => stack.push(c),
        }
    }
    if stack.is_empty() {
        PathBuf::from(".")
    } else {
        stack.iter().collect()
    }
}

pub fn same_path(a: Option<&str>, b: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    if !cfg!(windows) && (is_win_path(a) || is_win_path(b)) {
        return windows_path_key(a) == windows_path_key(b);
    }
    let pa = Path::new(a);
    let pb = Path::new(b);
    let left = fs::canonicalize(pa).unwrap_or_else(|_| lexically_normalize_path(pa));
    let right = fs::canonicalize(pb).unwrap_or_else(|_| lexically_normalize_path(pb));
    #[cfg(windows)]
    {
        left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

/// Convert a Gregorian calendar date (year, month 1..12, day 1..31) to days since 1970-01-01.
/// Howard Hinnant's civil-from-days / days-from-civil algorithm.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parse an ISO-8601 timestamp (`YYYY-MM-DD[T ]HH:MM:SS[.frac][Z|±HH[:]MM]`) to UTC epoch seconds.
pub fn parse_iso_ts(value: &str) -> Option<f64> {
    let s = value.trim();
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    if *b.get(4)? != b'-' {
        return None;
    }
    let month: i64 = s.get(5..7)?.parse().ok()?;
    if *b.get(7)? != b'-' {
        return None;
    }
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let sep = *b.get(10)?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    if *b.get(13)? != b':' {
        return None;
    }
    let min: i64 = s.get(14..16)?.parse().ok()?;
    if *b.get(16)? != b':' {
        return None;
    }
    let sec: i64 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=59).contains(&sec)
    {
        return None;
    }

    let mut rest = &s[19..];
    let mut frac = 0.0f64;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits_len > 0 {
            let frac_str = &after_dot[..digits_len.min(9)];
            if let Ok(num) = frac_str.parse::<u64>() {
                frac = (num as f64) / 10f64.powi(frac_str.len() as i32);
            }
            rest = &after_dot[digits_len..];
        }
    }

    let rest = rest.trim_start();
    let mut tz_offset_secs: i64 = 0;
    if rest.starts_with('Z') || rest.starts_with('z') {
        tz_offset_secs = 0;
    } else if rest.starts_with('+') || rest.starts_with('-') {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let tz = &rest[1..];
        let (hh, mm) = if tz.len() >= 5 && tz.as_bytes()[2] == b':' {
            (tz[0..2].parse::<i64>().ok()?, tz[3..5].parse::<i64>().ok()?)
        } else if tz.len() >= 4 && tz.as_bytes()[0..4].iter().all(u8::is_ascii_digit) {
            (tz[0..2].parse::<i64>().ok()?, tz[2..4].parse::<i64>().ok()?)
        } else if tz.len() >= 2 && tz.as_bytes()[0..2].iter().all(u8::is_ascii_digit) {
            (tz[0..2].parse::<i64>().ok()?, 0)
        } else {
            return None;
        };
        tz_offset_secs = sign * (hh * 3600 + mm * 60);
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86400 + hour * 3600 + min * 60 + sec - tz_offset_secs;
    Some(secs as f64 + frac)
}

/// Find the first 8-4-4-4-12 UUID substring inside `name`.
pub fn find_uuid(name: &str) -> Option<&str> {
    let b = name.as_bytes();
    if b.len() < 36 {
        return None;
    }
    for i in 0..=b.len() - 36 {
        let sub = &b[i..i + 36];
        if sub[8] == b'-'
            && sub[13] == b'-'
            && sub[18] == b'-'
            && sub[23] == b'-'
            && sub[0..8].iter().all(u8::is_ascii_hexdigit)
            && sub[9..13].iter().all(u8::is_ascii_hexdigit)
            && sub[14..18].iter().all(u8::is_ascii_hexdigit)
            && sub[19..23].iter().all(u8::is_ascii_hexdigit)
            && sub[24..36].iter().all(u8::is_ascii_hexdigit)
        {
            return std::str::from_utf8(sub).ok();
        }
    }
    None
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalCal {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
}

fn civil_from_days_utc(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

pub fn local_cal_from_epoch(secs: f64) -> Option<LocalCal> {
    if !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    let whole = secs.floor() as i64;
    #[cfg(unix)]
    unsafe {
        let tt = whole as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&tt, &mut tm).is_null() {
            return Some(LocalCal {
                year: tm.tm_year + 1900,
                month: (tm.tm_mon + 1) as u32,
                day: tm.tm_mday as u32,
                hour: tm.tm_hour as u32,
                min: tm.tm_min as u32,
                sec: tm.tm_sec.clamp(0, 59) as u32,
            });
        }
    }
    let days = whole.div_euclid(86400);
    let rem = whole.rem_euclid(86400);
    let (y, m, d) = civil_from_days_utc(days);
    Some(LocalCal {
        year: y as i32,
        month: m,
        day: d,
        hour: (rem / 3600) as u32,
        min: ((rem % 3600) / 60) as u32,
        sec: (rem % 60) as u32,
    })
}

pub fn epoch_to_utc_cal(whole: i64) -> LocalCal {
    let days = whole.div_euclid(86400);
    let rem = whole.rem_euclid(86400);
    let (y, m, d) = civil_from_days_utc(days);
    LocalCal {
        year: y as i32,
        month: m,
        day: d,
        hour: (rem / 3600) as u32,
        min: ((rem % 3600) / 60) as u32,
        sec: (rem % 60) as u32,
    }
}

pub fn local_iso_seconds_now() -> String {
    let secs = now_epoch_secs().floor() as i64;
    #[cfg(unix)]
    unsafe {
        let tt = secs as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&tt, &mut tm).is_null() {
            let off = tm.tm_gmtoff;
            let sign = if off < 0 { '-' } else { '+' };
            let abs_off = off.abs();
            let oh = abs_off / 3600;
            let om = (abs_off % 3600) / 60;
            return format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{oh:02}:{om:02}",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec.clamp(0, 59)
            );
        }
    }
    let c = epoch_to_utc_cal(secs);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        c.year, c.month, c.day, c.hour, c.min, c.sec
    )
}

pub fn local_cal_now() -> LocalCal {
    local_cal_from_epoch(now_epoch_secs()).unwrap_or(LocalCal {
        year: 1970,
        month: 1,
        day: 1,
        hour: 0,
        min: 0,
        sec: 0,
    })
}

pub fn format_local_ymd_hm(cal: &LocalCal) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        cal.year, cal.month, cal.day, cal.hour, cal.min
    )
}

pub fn format_local_space_hm(cal: &LocalCal) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        cal.year, cal.month, cal.day, cal.hour, cal.min
    )
}

pub fn format_local_ymd(cal: &LocalCal) -> String {
    format!("{:04}-{:02}-{:02}", cal.year, cal.month, cal.day)
}

pub fn format_local_hhmm(cal: &LocalCal) -> String {
    format!("{:02}{:02}", cal.hour, cal.min)
}

pub fn format_local_space_hms(cal: &LocalCal) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        cal.year, cal.month, cal.day, cal.hour, cal.min, cal.sec
    )
}

pub fn parse_since(text: &str) -> Option<f64> {
    if text.len() < 2 {
        return None;
    }
    let (num_part, unit) = text.split_at(text.len() - 1);
    if num_part.is_empty() || !num_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: f64 = num_part.parse().ok()?;
    let mult = match unit {
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86400.0,
        "w" => 7.0 * 86400.0,
        _ => return None,
    };
    Some(n * mult)
}

pub fn confirm_prompt(question: &str) -> bool {
    use std::io::{self, BufRead, IsTerminal, Write};
    if !io::stdin().is_terminal() {
        return false;
    }
    print!("{question}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    match io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => false,
        Ok(_) => matches!(
            line.trim().to_ascii_lowercase().as_str(),
            "y" | "yes" | "是" | "好"
        ),
    }
}

impl StorePaths {
    pub fn default_vault_path(&self) -> PathBuf {
        let base = self
            .opencode_db
            .parent()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.home.join(".local").join("share"));
        base.join("crossweave").join("notes")
    }

    pub fn resolve_vault_dir(&self, flag: Option<&str>, prog: &str) -> Result<PathBuf, String> {
        let raw_env = env::var("CW_VAULT").ok().unwrap_or_default();
        let raw = flag
            .filter(|s| !s.is_empty())
            .unwrap_or(raw_env.trim());
        if raw.is_empty() {
            let path = self.default_vault_path();
            if !path.is_dir() {
                fs::create_dir_all(&path)
                    .map_err(|e| format!("{prog}: could not create vault {}: {e}", path.display()))?;
                eprintln!(
                    "{prog}: no CW_VAULT set -- notes go to {} (set CW_VAULT to put them in an Obsidian vault)",
                    path.display()
                );
            }
            return Ok(path);
        }
        let expanded = expand_user_path(raw, &self.home);
        let abs = if expanded.is_absolute() {
            expanded
        } else {
            env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(expanded)
        };
        let norm = lexically_normalize_path(&abs);
        if !norm.is_dir() {
            return Err(format!(
                "{prog}: vault {} does not exist -- create it first (or open it in Obsidian once)",
                norm.display()
            ));
        }
        Ok(norm)
    }
}

pub fn lexically_normalized_eq(a: &Path, b: &Path) -> bool {
    lexically_normalize_path(a) == lexically_normalize_path(b)
}

pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("note.md");
    let tmp = path.with_file_name(format!("{file_name}.{}.{seq}.tmp", std::process::id()));
    let res = (|| -> std::io::Result<()> {
        let mut fh = File::create(&tmp)?;
        fh.write_all(text.as_bytes())?;
        fh.flush()?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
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

pub fn sha256_digest(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let delta = [a, b, c, d, e, f, g, hh];
        for (slot, dval) in h.iter_mut().zip(delta) {
            *slot = slot.wrapping_add(dval);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256_digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_project_dir_matches_python() {
        assert_eq!(
            decode_project_dir_name("-home-hunt--openclaw-workspace"),
            "/home/hunt/openclaw/workspace"
        );
        assert_eq!(
            decode_project_dir_name("C--Users-hunt-work-proj"),
            "C:/Users/hunt/work/proj"
        );
        assert_eq!(
            decode_project_dir_name("--C--Users-hunt-work-proj--"),
            "C:/Users/hunt/work/proj"
        );
        assert_eq!(decode_project_dir_name("plain"), "plain");
    }

    #[test]
    fn unwrap_helpers_work() {
        let msg = "Conversation info: ⟦openclaw:ctx⟧ ```json {\"chat_id\":\"stepfun:1\"} ``` 哈哈";
        assert_eq!(unwrap_openclaw_ctx(msg), "哈哈");
        assert_eq!(
            unwrap_openclaw_ctx("Conversation info: ⟦openclaw:ctx⟧ ```json {\"a\":1}"),
            ""
        );

        let wb = "<system-reminder data-role=\"user-context\">ctx</system-reminder>\n<user_query>排查报错</user_query>";
        assert_eq!(unwrap_user_query(wb), "排查报错");

        assert_eq!(
            strip_leading_system_reminders(
                "<system-reminder>\n<agent-context>\n  sessionId: mvs_1\n</agent-context>\n</system-reminder>\n\nContinue the work"
            ),
            "Continue the work"
        );
        assert_eq!(
            strip_leading_system_reminders(
                "<system-reminder>a</system-reminder>\n<system-reminder data-x=\"1\">b</system-reminder>  hi"
            ),
            "hi"
        );
        assert_eq!(
            strip_leading_system_reminders("<system-reminder>only</system-reminder>"),
            ""
        );
        assert_eq!(
            strip_leading_system_reminders("<system-reminders>keep</system-reminders>"),
            "<system-reminders>keep</system-reminders>"
        );
        assert_eq!(
            strip_leading_system_reminders("<system-reminder>unclosed"),
            "<system-reminder>unclosed"
        );
    }

    #[test]
    fn sampling_and_fair_budget() {
        let items: Vec<usize> = (0..10).collect();
        assert_eq!(sample_stride(&items, 12), items);
        assert_eq!(sample_stride(&items, 2), vec![0, 1]);
        assert_eq!(sample_stride(&items, 4), vec![0, 2, 5, 7, 9]);

        let texts = vec!["a".repeat(100), "b".repeat(100)];
        let joined = join_with_fair_budget(&texts, 100);
        assert!(joined.starts_with(&"a".repeat(50)));
        assert!(joined.contains(" | b"));
        assert_eq!(joined.chars().count(), 100);

        let cjk = vec!["你好世界测试文本".repeat(10), "结尾内容".into()];
        let joined_cjk = join_with_fair_budget(&cjk, 90);
        assert!(joined_cjk.contains("结尾内容"));
    }

    #[test]
    fn iso_ts_and_uuid() {
        let ts = parse_iso_ts("2026-09-27T03:20:47.723Z").unwrap();
        assert!((ts - 1790479247.723).abs() < 0.01);
        let ts_off = parse_iso_ts("2026-09-27T11:20:47+08:00").unwrap();
        assert!((ts_off - 1790479247.0).abs() < 0.01);

        assert_eq!(
            find_uuid("rollout-2026-01-01-327e2ad9-210f-48cd-b123-0123456789ab.jsonl"),
            Some("327e2ad9-210f-48cd-b123-0123456789ab")
        );
    }

    #[test]
    fn windows_path_equivalence() {
        assert!(same_path(Some("C:\\Work\\Proj\\"), Some("c:/work/proj")));
    }

    #[test]
    fn injected_and_trivial_checks() {
        assert!(is_trivial_title("好的"));
        assert!(is_trivial_title("Yes!"));
        assert!(!is_trivial_title("fix bug"));
        assert!(is_injected_or_pasted(
            "<task-notification>done</task-notification>"
        ));
        assert!(is_injected_or_pasted("(hunt@nuc)-[~]\n$ ls -la"));
        assert!(is_injected_or_pasted("npm warn allow-scripts"));
        assert!(is_seed_restatement("Continue codex session 01a0a7e1"));
        assert!(title_says_nothing("https://example.com/foo"));
        assert!(title_says_nothing(
            "2026-02-06 17:36:29.646 4759-4759 D tag: hi"
        ));
    }

    #[test]
    fn internal_judge_prompts_and_cwds_are_detected() {
        for prefix in JUDGE_PROMPT_PREFIXES {
            assert!(
                prefix.chars().count() <= 70,
                "prefix longer than 70-char title truncation: {prefix}"
            );
            let sample = format!("{prefix} extra trailing text that gets truncated past seventy characters");
            assert!(is_judge_prompt(&sample));
            assert!(is_injected_or_pasted(&sample));
            let truncated = truncate_chars(&sample, 70);
            assert_eq!(
                title_or_placeholder(None, Some(truncated)),
                JUDGE_SESSION_TITLE
            );
        }
        assert!(!is_judge_prompt("Fix cw update OpenSSL EOF error"));
        assert!(is_judge_cwd(Some("/tmp/cw-judge-123_0")));
        assert!(is_judge_cwd(Some("C:\\Temp\\cw-judge-9_1\\")));
        assert!(!is_judge_cwd(Some("/home/hunt/work/crossweave")));
        assert!(!is_judge_cwd(None));
    }
}
