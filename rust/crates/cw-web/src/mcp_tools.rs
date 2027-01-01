use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use regex::Regex;

use cw_core::common::{plural_word, StorePaths, TOOLS};
use crate::mcp_auth::token_urlsafe;
use cw_core::search;
use cw_core::stores;

pub const MAX_GIT_OUTPUT_BYTES: usize = 64 * 1024;

pub const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    "dist",
    "build",
    ".dart_tool",
];

pub const SENSITIVE_FILENAMES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    ".env.development",
    "id_rsa",
    "id_ed25519",
];

pub const SENSITIVE_SUFFIXES: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"];

pub const MAX_FILE_BYTES: u64 = 512 * 1024;
pub const MAX_LINES_PER_READ: usize = 400;

pub fn is_sensitive_path(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if SENSITIVE_FILENAMES.contains(&name.as_str()) || name.starts_with(".env.") {
        return true;
    }
    if SENSITIVE_SUFFIXES.iter().any(|suf| name.ends_with(suf)) {
        return true;
    }
    path.components()
        .any(|c| matches!(c, Component::Normal(s) if s == ".ssh"))
}

pub fn resolve_safe_path(root: &Path, user_path: &str) -> Result<PathBuf, String> {
    let root_real = fs::canonicalize(root)
        .map_err(|e| format!("Failed to resolve root {}: {e}", root.display()))?;
    let joined = root_real.join(user_path);
    let candidate = fs::canonicalize(&joined)
        .map_err(|_| format!("Access denied or path not found: {user_path}"))?;
    if !candidate.starts_with(&root_real) {
        return Err(format!(
            "Access denied: path escapes root directory ({user_path})"
        ));
    }
    if is_sensitive_path(&candidate) {
        let name = candidate
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Err(format!(
            "Access denied: sensitive credential file ({name})"
        ));
    }
    Ok(candidate)
}

pub fn resolve_safe_write_path(
    root: &Path,
    user_path: &str,
    create_dirs: bool,
) -> Result<PathBuf, String> {
    let trimmed = user_path.trim();
    if trimmed.is_empty() {
        return Err("Path must not be empty".to_string());
    }
    let root_real = fs::canonicalize(root)
        .map_err(|e| format!("Failed to resolve root {}: {e}", root.display()))?;

    let req = Path::new(trimmed);
    let rel_path: &Path = if req.is_absolute() {
        if let Ok(stripped) = req.strip_prefix(&root_real) {
            stripped
        } else if let Ok(stripped) = req.strip_prefix(root) {
            stripped
        } else {
            return Err(format!(
                "Access denied: path escapes root directory ({user_path})"
            ));
        }
    } else {
        req
    };

    let mut cur = root_real.clone();
    let mut existing_prefix_broken = false;
    for comp in rel_path.components() {
        match comp {
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "Access denied: path escapes root directory ({user_path})"
                ));
            }
            Component::ParentDir => {
                if cur == root_real {
                    return Err(format!(
                        "Access denied: path escapes root directory ({user_path})"
                    ));
                }
                cur.pop();
                if !cur.starts_with(&root_real) {
                    return Err(format!(
                        "Access denied: path escapes root directory ({user_path})"
                    ));
                }
            }
            Component::Normal(seg) => {
                let next = cur.join(seg);
                if !existing_prefix_broken && fs::symlink_metadata(&next).is_ok() {
                    let real = fs::canonicalize(&next).map_err(|_| {
                        format!("Access denied: broken or unreadable symlink ({user_path})")
                    })?;
                    if !real.starts_with(&root_real) {
                        return Err(format!(
                            "Access denied: path escapes root directory ({user_path})"
                        ));
                    }
                    cur = real;
                } else {
                    existing_prefix_broken = true;
                    cur = next;
                }
            }
        }
    }

    if !cur.starts_with(&root_real) {
        return Err(format!(
            "Access denied: path escapes root directory ({user_path})"
        ));
    }
    if cur == root_real {
        return Err(format!("Target path is a directory, not a file: {user_path}"));
    }
    if cur.is_dir() {
        return Err(format!("Target path is a directory, not a file: {user_path}"));
    }
    if contains_git_component(&cur) {
        return Err("Access denied: modifying .git internals is forbidden".to_string());
    }
    if is_sensitive_path(&cur) {
        let name = cur
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Err(format!(
            "Access denied: sensitive credential file ({name})"
        ));
    }

    let parent = cur
        .parent()
        .ok_or_else(|| format!("Invalid target path: {user_path}"))?;
    if parent.exists() {
        let parent_real = fs::canonicalize(parent)
            .map_err(|e| format!("Failed to resolve parent directory for {user_path}: {e}"))?;
        if !parent_real.starts_with(&root_real) {
            return Err(format!(
                "Access denied: path escapes root directory ({user_path})"
            ));
        }
        if !parent_real.is_dir() {
            return Err(format!(
                "Parent path is not a directory for {user_path}"
            ));
        }
        if contains_git_component(&parent_real) {
            return Err("Access denied: modifying .git internals is forbidden".to_string());
        }
    } else if !create_dirs {
        return Err(format!(
            "Parent directory does not exist for {user_path} (set create_dirs=true to create it)"
        ));
    }

    Ok(cur)
}

pub fn slice_lines(text: &str, label: &str, start_line: i64, end_line: i64) -> String {
    let all_lines: Vec<&str> = text.lines().collect();
    let total = all_lines.len();
    if total == 0 {
        return format!("{label} (empty)");
    }
    let start = start_line.max(1) as usize;
    if start > total {
        return format!("--- {label} (lines {start}-{start} of {total}) ---");
    }
    let mut end = (end_line.max(start as i64) as usize).min(total);
    if end - start + 1 > MAX_LINES_PER_READ {
        end = start + MAX_LINES_PER_READ - 1;
    }
    let mut numbered = Vec::with_capacity(end - start + 1);
    for idx in start..=end {
        numbered.push(format!("{idx}: {}", all_lines[idx - 1]));
    }
    format!(
        "--- {label} (lines {start}-{end} of {total}) ---\n{}",
        numbered.join("\n")
    )
}

pub fn list_dir(root: &Path, path: &str, max_depth: i64) -> Result<String, String> {
    let root_real = fs::canonicalize(root)
        .map_err(|e| format!("Failed to resolve root {}: {e}", root.display()))?;
    let target = resolve_safe_path(&root_real, path)?;
    if !target.is_dir() {
        return Err(format!("Not a directory: {path}"));
    }

    let depth_limit = max_depth.clamp(1, 4) as usize;
    let max_entries = 300usize;
    let mut lines: Vec<String> = Vec::new();

    let rel = target.strip_prefix(&root_real).unwrap_or(&target);
    let header = if rel.as_os_str().is_empty() {
        ".".to_string()
    } else {
        rel.to_string_lossy().into_owned()
    };
    lines.push(format!("{header}/"));

    #[allow(clippy::too_many_arguments)]
    fn walk(
        current: &Path,
        root_real: &Path,
        prefix: &str,
        depth: usize,
        depth_limit: usize,
        max_entries: usize,
        lines: &mut Vec<String>,
    ) {
        if lines.len() >= max_entries {
            return;
        }
        let read_dir = match fs::read_dir(current) {
            Ok(rd) => rd,
            Err(_) => {
                lines.push(format!("{prefix}[permission denied]"));
                return;
            }
        };
        let mut entries: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
        entries.sort_by(|a, b| {
            let a_dir = a.is_dir();
            let b_dir = b.is_dir();
            let a_name = a
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let b_name = b
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            (!a_dir).cmp(&(!b_dir)).then_with(|| a_name.cmp(&b_name))
        });

        for entry in entries {
            if lines.len() >= max_entries {
                lines.push(format!("{prefix}... (truncated at {max_entries} entries)"));
                return;
            }
            if is_sensitive_path(&entry) {
                continue;
            }
            let meta = match fs::symlink_metadata(&entry) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() {
                match fs::canonicalize(&entry) {
                    Ok(real) if real.starts_with(root_real) => {}
                    _ => continue,
                }
            }
            let name = entry
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if entry.is_dir() {
                if IGNORED_DIRS.contains(&name.as_str()) {
                    continue;
                }
                lines.push(format!("{prefix}{name}/"));
                if depth < depth_limit {
                    walk(
                        &entry,
                        root_real,
                        &format!("{prefix}  "),
                        depth + 1,
                        depth_limit,
                        max_entries,
                        lines,
                    );
                }
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                lines.push(format!("{prefix}{name} ({size} B)"));
            }
        }
    }

    walk(
        &target,
        &root_real,
        "  ",
        1,
        depth_limit,
        max_entries,
        &mut lines,
    );
    Ok(lines.join("\n"))
}

pub fn read_file(root: &Path, path: &str, start_line: i64, end_line: i64) -> Result<String, String> {
    let target = resolve_safe_path(root, path)?;
    if !target.is_file() {
        return Err(format!("Not a file: {path}"));
    }
    let size = fs::metadata(&target)
        .map_err(|e| format!("Failed to stat {path}: {e}"))?
        .len();
    if size > MAX_FILE_BYTES {
        return Err(format!(
            "File too large ({size} bytes; max {MAX_FILE_BYTES} bytes)"
        ));
    }
    let raw = fs::read(&target).map_err(|e| format!("Failed to read {path}: {e}"))?;
    let probe_len = raw.len().min(4096);
    if raw[..probe_len].contains(&0) {
        return Err("Binary file cannot be read as text".to_string());
    }
    let text = String::from_utf8_lossy(&raw);
    Ok(slice_lines(&text, path, start_line, end_line))
}

pub fn search_text(
    root: &Path,
    pattern: &str,
    path: &str,
    max_results: i64,
) -> Result<String, String> {
    let root_real = fs::canonicalize(root)
        .map_err(|e| format!("Failed to resolve root {}: {e}", root.display()))?;
    let target = resolve_safe_path(&root_real, path)?;
    let regex = Regex::new(pattern).map_err(|e| format!("Invalid regex pattern: {e}"))?;
    let limit = max_results.clamp(1, 100) as usize;
    let mut matches: Vec<String> = Vec::new();

    fn scan_file(
        file_path: &Path,
        root_real: &Path,
        regex: &Regex,
        limit: usize,
        matches: &mut Vec<String>,
    ) {
        if matches.len() >= limit || is_sensitive_path(file_path) {
            return;
        }
        let Ok(meta) = fs::metadata(file_path) else {
            return;
        };
        if meta.len() > MAX_FILE_BYTES {
            return;
        }
        let Ok(raw) = fs::read(file_path) else {
            return;
        };
        let probe_len = raw.len().min(4096);
        if raw[..probe_len].contains(&0) {
            return;
        }
        let rel = file_path
            .strip_prefix(root_real)
            .unwrap_or(file_path)
            .to_string_lossy();
        let text = String::from_utf8_lossy(&raw);
        for (idx, line) in text.lines().enumerate() {
            if regex.is_match(line) {
                let clipped: String = line.chars().take(240).collect();
                matches.push(format!("{rel}:{}: {clipped}", idx + 1));
                if matches.len() >= limit {
                    return;
                }
            }
        }
    }

    fn walk_dir(
        dir: &Path,
        root_real: &Path,
        regex: &Regex,
        limit: usize,
        matches: &mut Vec<String>,
    ) {
        if matches.len() >= limit {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut files: Vec<PathBuf> = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                match fs::canonicalize(&p) {
                    Ok(real) if real.starts_with(root_real) => {}
                    _ => continue,
                }
            }
            if p.is_dir() {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !IGNORED_DIRS.contains(&name.as_str()) {
                    dirs.push(p);
                }
            } else if p.is_file() {
                files.push(p);
            }
        }
        dirs.sort();
        files.sort();
        for f in files {
            if matches.len() >= limit {
                return;
            }
            scan_file(&f, root_real, regex, limit, matches);
        }
        for d in dirs {
            if matches.len() >= limit {
                return;
            }
            walk_dir(&d, root_real, regex, limit, matches);
        }
    }

    if target.is_file() {
        scan_file(&target, &root_real, &regex, limit, &mut matches);
    } else if target.is_dir() {
        walk_dir(&target, &root_real, &regex, limit, &mut matches);
    } else {
        return Err(format!("Path not found: {path}"));
    }

    if matches.is_empty() {
        return Ok(format!("No matches found for /{pattern}/ in {path}"));
    }
    if matches.len() >= limit {
        matches.push(format!(
            "... (stopped at {limit} {})",
            plural_word(limit, "match", "matches")
        ));
    }
    Ok(matches.join("\n"))
}

pub fn list_sessions(
    paths: &StorePaths,
    tool: Option<&str>,
    query: Option<&str>,
    limit: i64,
    show_all: bool,
) -> Result<String, String> {
    let tool_filter = tool.map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty());
    if let Some(ref tf) = tool_filter {
        if !TOOLS.contains(&tf.as_str()) {
            return Err(format!(
                "Unknown tool '{tf}'; expected one of {}",
                TOOLS.join(", ")
            ));
        }
    }

    let candidates = search::gather_candidates(paths, tool_filter.as_deref(), show_all);
    let q = query.map(|s| s.trim().to_lowercase()).unwrap_or_default();
    let max_rows = limit.clamp(1, 200) as usize;
    let mut rows: Vec<String> = Vec::new();

    for rec in &candidates {
        if !show_all && rec.tool == "claude" {
            if let Some(ref p) = rec.path {
                if stores::claude::is_empty(p) {
                    continue;
                }
            }
        }
        let resolved = stores::resolve_row(paths, rec);
        if !show_all && stores::is_tool_started_row(paths, &resolved, Some(rec)) {
            continue;
        }
        if !q.is_empty() {
            let haystack = format!(
                "{}\n{}\n{}\n{}",
                resolved.tool, resolved.title, resolved.cwd, resolved.full_id
            )
            .to_lowercase();
            if !haystack.contains(&q) {
                let snippet = stores::snippet_for(paths, rec).to_lowercase();
                if !snippet.contains(&q) {
                    continue;
                }
            }
        }
        let cwd_display = if resolved.cwd.is_empty() {
            "-"
        } else {
            &resolved.cwd
        };
        let title_display = if resolved.title.is_empty() {
            "(untitled)"
        } else {
            &resolved.title
        };
        rows.push(format!(
            "[{}] {} | {} | {} | {}",
            resolved.tool, resolved.full_id, resolved.when, cwd_display, title_display
        ));
        if rows.len() >= max_rows {
            break;
        }
    }

    if rows.is_empty() {
        Ok("No matching sessions found.".to_string())
    } else {
        Ok(rows.join("\n"))
    }
}

pub fn read_session(
    paths: &StorePaths,
    tool: &str,
    session_id: &str,
    start_line: i64,
    end_line: i64,
) -> Result<String, String> {
    let t = tool.trim().to_lowercase();
    if !TOOLS.contains(&t.as_str()) {
        return Err(format!(
            "Unknown tool '{tool}'; expected one of {}",
            TOOLS.join(", ")
        ));
    }
    let hits = stores::resolve_tool(paths, &t, session_id.trim());
    if hits.is_empty() {
        return Err(format!("No {t} session matches '{}'", session_id.trim()));
    }
    if hits.len() > 1 {
        let preview = hits.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(format!(
            "Ambiguous {t} session prefix '{}' ({} matches: {preview})",
            session_id.trim(),
            hits.len()
        ));
    }
    let sid = &hits[0];
    let Some((_, transcript)) = stores::session_handoff_details(paths, &t, sid) else {
        return Err(format!("Transcript unavailable for {t} session {sid}"));
    };
    Ok(slice_lines(
        &transcript,
        &format!("{t}:{sid}"),
        start_line,
        end_line,
    ))
}

pub fn write_file(
    root: &Path,
    path: &str,
    content: &str,
    create_dirs: bool,
) -> Result<String, String> {
    let byte_len = content.len() as u64;
    if byte_len > MAX_FILE_BYTES {
        return Err(format!(
            "Content too large ({byte_len} bytes; max {MAX_FILE_BYTES} bytes)"
        ));
    }
    let root_real = fs::canonicalize(root)
        .map_err(|e| format!("Failed to resolve root {}: {e}", root.display()))?;
    let target = resolve_safe_write_path(&root_real, path, create_dirs)?;
    let parent = target
        .parent()
        .ok_or_else(|| format!("Invalid target path: {path}"))?;

    if !parent.exists() {
        if !create_dirs {
            return Err(format!(
                "Parent directory does not exist for {path} (set create_dirs=true to create it)"
            ));
        }
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create parent directories for {path}: {e}"))?;
    }
    let parent_real = fs::canonicalize(parent)
        .map_err(|e| format!("Failed to resolve parent directory for {path}: {e}"))?;
    if !parent_real.starts_with(&root_real) || contains_git_component(&parent_real) {
        return Err(format!(
            "Access denied: path escapes root directory ({path})"
        ));
    }

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid file name in path: {path}"))?;
    let nonce = token_urlsafe(6);
    let tmp_path = parent_real.join(format!(
        ".{file_name}.{}.{nonce}.cwtmp",
        std::process::id()
    ));

    let existing_perms = fs::metadata(&target).ok().map(|m| m.permissions());

    let write_res = (|| -> std::io::Result<()> {
        let mut fh = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        fh.write_all(content.as_bytes())?;
        fh.flush()?;
        fh.sync_all()?;
        drop(fh);
        if let Some(perms) = existing_perms {
            let _ = fs::set_permissions(&tmp_path, perms);
        }
        #[cfg(windows)]
        {
            if target.exists() {
                let _ = fs::remove_file(&target);
            }
        }
        fs::rename(&tmp_path, &target)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write {path}: {err}"));
    }

    let lines = content.lines().count();
    Ok(format!("Wrote {path} ({byte_len} bytes, {lines} lines)"))
}

pub fn edit_file(root: &Path, path: &str, old_text: &str, new_text: &str) -> Result<String, String> {
    if old_text.is_empty() {
        return Err("old_text must not be empty".to_string());
    }
    let target = resolve_safe_path(root, path)?;
    if target
        .components()
        .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
    {
        return Err("Access denied: modifying .git internals is forbidden".to_string());
    }
    if !target.is_file() {
        return Err(format!("Not a file: {path}"));
    }
    let size = fs::metadata(&target)
        .map_err(|e| format!("Failed to stat {path}: {e}"))?
        .len();
    if size > MAX_FILE_BYTES {
        return Err(format!(
            "File too large ({size} bytes; max {MAX_FILE_BYTES} bytes)"
        ));
    }
    let raw = fs::read(&target).map_err(|e| format!("Failed to read {path}: {e}"))?;
    let probe_len = raw.len().min(4096);
    if raw[..probe_len].contains(&0) {
        return Err("Binary file cannot be edited as text".to_string());
    }
    let content =
        String::from_utf8(raw).map_err(|_| format!("File is not valid UTF-8: {path}"))?;
    let count = content.matches(old_text).count();
    if count == 0 {
        return Err(format!("old_text not found in {path}"));
    }
    if count > 1 {
        return Err(format!(
            "Ambiguous edit: old_text matched {count} times in {path}; provide more context"
        ));
    }
    let updated = content.replacen(old_text, new_text, 1);
    fs::write(&target, updated.as_bytes())
        .map_err(|e| format!("Failed to write {path}: {e}"))?;
    Ok(format!("Updated {path} (replaced 1 occurrence)"))
}

pub(crate) fn contains_git_component(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::Normal(s) if s == ".git"))
}

fn truncate_git_output(text: String) -> String {
    if text.len() <= MAX_GIT_OUTPUT_BYTES {
        return text;
    }
    let mut end = MAX_GIT_OUTPUT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].to_string();
    out.push_str("\n... (output truncated at 64 KiB)");
    out
}

fn run_git_cmd(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("Failed to execute git: {e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim_end().to_string();
    if !out.status.success() {
        let detail = if !stderr.is_empty() && !stdout.is_empty() {
            format!("{stderr}\n{stdout}")
        } else if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("exit status {}", out.status)
        };
        return Err(format!("git {} failed: {detail}", args.first().copied().unwrap_or("")));
    }
    let combined = if stdout.is_empty() {
        stderr
    } else if stderr.is_empty() {
        stdout
    } else {
        format!("{stdout}\n{stderr}")
    };
    Ok(truncate_git_output(combined))
}

fn resolve_git_repo(root: &Path, repo_path: &str) -> Result<PathBuf, String> {
    let root_real = fs::canonicalize(root)
        .map_err(|e| format!("Failed to resolve root {}: {e}", root.display()))?;
    let rel = if repo_path.trim().is_empty() {
        "."
    } else {
        repo_path.trim()
    };
    let target = resolve_safe_path(&root_real, rel)?;
    if contains_git_component(&target) {
        return Err("Access denied: .git internals are forbidden".to_string());
    }
    let dir = if target.is_dir() {
        target
    } else if target.is_file() {
        target
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| format!("Invalid repository path: {repo_path}"))?
    } else {
        return Err(format!("Repository path not found: {repo_path}"));
    };

    let top_raw = run_git_cmd(&dir, &["rev-parse", "--show-toplevel"])?;
    let top_real = fs::canonicalize(top_raw.trim())
        .map_err(|e| format!("Failed to resolve git toplevel: {e}"))?;
    if !top_real.starts_with(&root_real) {
        return Err(format!(
            "Access denied: git repository root escapes allowed root ({repo_path})"
        ));
    }
    if contains_git_component(&top_real) {
        return Err("Access denied: .git internals are forbidden".to_string());
    }
    Ok(top_real)
}

fn resolve_repo_file_arg(root_real: &Path, repo_root: &Path, user_path: &str) -> Result<String, String> {
    let trimmed = user_path.trim();
    if trimmed.is_empty() {
        return Err("Path must not be empty".to_string());
    }
    if trimmed.starts_with('-') {
        return Err(format!("Invalid path argument: {user_path}"));
    }
    // Try relative to repo_root first, then relative to workspace root_real.
    let rel_to_repo_candidate = repo_root.join(trimmed);
    let candidate = if let Ok(c) = fs::canonicalize(&rel_to_repo_candidate) {
        if !c.starts_with(root_real) {
            return Err(format!(
                "Access denied: path escapes root directory ({user_path})"
            ));
        }
        if is_sensitive_path(&c) {
            let name = c
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Err(format!(
                "Access denied: sensitive credential file ({name})"
            ));
        }
        c
    } else if let Ok(c) = resolve_safe_path(root_real, trimmed) {
        c
    } else {
        // Allow deleted tracked files whose parent directory exists inside repo_root.
        let parent = rel_to_repo_candidate
            .parent()
            .ok_or_else(|| format!("Access denied or path not found: {user_path}"))?;
        let file_name = rel_to_repo_candidate
            .file_name()
            .ok_or_else(|| format!("Invalid file path: {user_path}"))?;
        let parent_real = fs::canonicalize(parent)
            .map_err(|_| format!("Access denied or path not found: {user_path}"))?;
        let reconstructed = parent_real.join(file_name);
        if !reconstructed.starts_with(root_real) {
            return Err(format!(
                "Access denied: path escapes root directory ({user_path})"
            ));
        }
        if is_sensitive_path(&reconstructed) {
            let name = reconstructed
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Err(format!(
                "Access denied: sensitive credential file ({name})"
            ));
        }
        reconstructed
    };

    if contains_git_component(&candidate) {
        return Err("Access denied: .git internals are forbidden".to_string());
    }
    let rel_in_repo = candidate
        .strip_prefix(repo_root)
        .map_err(|_| format!("Path '{user_path}' is outside repository {}", repo_root.display()))?;
    if rel_in_repo.as_os_str().is_empty() {
        return Ok(".".to_string());
    }
    Ok(rel_in_repo.to_string_lossy().into_owned())
}

fn validate_git_ref_arg(value: &str, kind: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{kind} must not be empty"));
    }
    if trimmed.starts_with('-') {
        return Err(format!("Invalid {kind} '{value}': leading '-' is forbidden"));
    }
    if trimmed.contains("..")
        || trimmed.contains(':')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("Invalid {kind} '{value}'"));
    }
    Ok(trimmed.to_string())
}

pub fn git_status(root: &Path, repo_path: &str) -> Result<String, String> {
    let repo_root = resolve_git_repo(root, repo_path)?;
    let out = run_git_cmd(&repo_root, &["status", "--short", "--branch"])?;
    if out.is_empty() {
        Ok("Clean working tree".to_string())
    } else {
        Ok(out)
    }
}

pub fn git_diff(
    root: &Path,
    repo_path: &str,
    path: Option<&str>,
    staged: bool,
) -> Result<String, String> {
    let root_real = fs::canonicalize(root)
        .map_err(|e| format!("Failed to resolve root {}: {e}", root.display()))?;
    let repo_root = resolve_git_repo(&root_real, repo_path)?;
    let mut args: Vec<String> = vec!["diff".to_string()];
    if staged {
        args.push("--cached".to_string());
    }
    if let Some(p) = path.map(str::trim).filter(|s| !s.is_empty()) {
        let rel = resolve_repo_file_arg(&root_real, &repo_root, p)?;
        args.push("--".to_string());
        args.push(rel);
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run_git_cmd(&repo_root, &arg_refs)?;
    if out.is_empty() {
        Ok("No differences.".to_string())
    } else {
        Ok(out)
    }
}

pub fn git_commit(
    root: &Path,
    repo_path: &str,
    paths: &[String],
    message: &str,
) -> Result<String, String> {
    let msg = message.trim();
    if msg.is_empty() {
        return Err("Commit message must not be empty".to_string());
    }
    if paths.is_empty() {
        return Err("paths must not be empty; specify explicit file paths to stage".to_string());
    }
    let root_real = fs::canonicalize(root)
        .map_err(|e| format!("Failed to resolve root {}: {e}", root.display()))?;
    let repo_root = resolve_git_repo(&root_real, repo_path)?;

    let mut resolved_paths = Vec::with_capacity(paths.len());
    for raw_p in paths {
        let rel = resolve_repo_file_arg(&root_real, &repo_root, raw_p)?;
        if rel == "." {
            return Err("Staging the entire repository root '.' is forbidden; list specific file paths".to_string());
        }
        resolved_paths.push(rel);
    }

    let mut add_args: Vec<&str> = vec!["add", "--"];
    for p in &resolved_paths {
        add_args.push(p.as_str());
    }
    run_git_cmd(&repo_root, &add_args)?;

    let staged_check = run_git_cmd(&repo_root, &["diff", "--cached", "--name-only"])?;
    if staged_check.trim().is_empty() {
        return Err("Nothing staged to commit for the specified paths".to_string());
    }

    run_git_cmd(&repo_root, &["commit", "-m", msg])
}

pub fn git_push(
    root: &Path,
    repo_path: &str,
    remote: Option<&str>,
    branch: Option<&str>,
) -> Result<String, String> {
    let repo_root = resolve_git_repo(root, repo_path)?;
    let remote_name = match remote.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => validate_git_ref_arg(r, "remote")?,
        None => "origin".to_string(),
    };
    let branch_name = match branch.map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => validate_git_ref_arg(b, "branch")?,
        None => {
            let current = run_git_cmd(&repo_root, &["symbolic-ref", "--short", "HEAD"])
                .map_err(|_| "Detached HEAD; specify a target branch explicitly".to_string())?;
            validate_git_ref_arg(current.trim(), "branch")?
        }
    };

    run_git_cmd(&repo_root, &["push", &remote_name, &branch_name])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ws(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cw_mcp_tools_{tag}_{}_{}",
            std::process::id(),
            token_urlsafe(4)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn edit_file_keeps_crlf_line_endings() {
        // Windows regression (Python fix 67763b7): text-mode IO turned \r\n into \r\r\n.
        let root = temp_ws("edit_crlf");
        fs::write(root.join("f.txt"), b"a\r\nb\r\nc\r\n").unwrap();
        edit_file(&root, "f.txt", "b", "B").unwrap();
        assert_eq!(fs::read(root.join("f.txt")).unwrap(), b"a\r\nB\r\nc\r\n");

        edit_file(&root, "f.txt", "a\r\nB", "x\r\ny").unwrap();
        assert_eq!(fs::read(root.join("f.txt")).unwrap(), b"x\r\ny\r\nc\r\n");

        // A \n in old_text does not match \r\n content, and the file is left alone.
        assert!(edit_file(&root, "f.txt", "x\ny", "z").is_err());
        assert_eq!(fs::read(root.join("f.txt")).unwrap(), b"x\r\ny\r\nc\r\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_file_creates_overwrites_and_handles_create_dirs() {
        let root = temp_ws("write_ok");

        // Parent does not exist -> rejected when create_dirs=false
        let err = write_file(&root, "nested/sub/hello.txt", "a\nb\n", false).unwrap_err();
        assert!(err.contains("create_dirs"));

        // create_dirs=true creates nested directories and writes atomically
        let ok = write_file(&root, "nested/sub/hello.txt", "line1\nline2\n", true).unwrap();
        assert!(ok.contains("12 bytes"));
        assert!(ok.contains("2 lines"));
        assert_eq!(
            fs::read_to_string(root.join("nested/sub/hello.txt")).unwrap(),
            "line1\nline2\n"
        );

        // Overwrite existing file cleanly
        let ok2 = write_file(&root, "nested/sub/hello.txt", "replaced\n", false).unwrap();
        assert!(ok2.contains("9 bytes"));
        assert_eq!(
            fs::read_to_string(root.join("nested/sub/hello.txt")).unwrap(),
            "replaced\n"
        );

        // Ensure no leftover temp files remain
        let entries: Vec<_> = fs::read_dir(root.join("nested/sub"))
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_file_blocks_escapes_sensitive_git_and_oversize() {
        let tmp = temp_ws("write_guards");
        let root = tmp.join("root");
        let outside = tmp.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();

        // Escapes via ..
        assert!(write_file(&root, "../outside/evil.txt", "x", true).is_err());
        assert!(write_file(&root, "a/../../outside/evil.txt", "x", true).is_err());

        // Sensitive files & directories
        for bad in [
            ".env",
            ".env.local",
            "sub/.env.prod",
            "certs/server.pem",
            "private.key",
            ".ssh/authorized_keys",
            ".git/HEAD",
            ".git/hooks/pre-commit",
        ] {
            assert!(
                write_file(&root, bad, "secret", true).is_err(),
                "expected error for {bad}"
            );
        }

        // Symlink escaping root
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("link_out")).unwrap();
            assert!(write_file(&root, "link_out/new.txt", "x", true).is_err());
            assert!(write_file(&root, "link_out/deep/new.txt", "x", true).is_err());
        }

        // Size limit (512 KB + 1)
        let big = "a".repeat(MAX_FILE_BYTES as usize + 1);
        let err = write_file(&root, "big.txt", &big, false).unwrap_err();
        assert!(err.contains("Content too large"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
