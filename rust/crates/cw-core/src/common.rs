mod paths;
mod time;
mod titles;

pub use paths::*;
pub use time::*;
pub use titles::*;

use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const TOOLS: &[&str] = &[
    "claude", "codex", "kimi", "step", "pi", "opencode", "zcode", "agy", "kiro", "mcode",
];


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
