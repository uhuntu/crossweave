use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

pub const ZCODE_WORKSPACE_LINK_PREFIX: &str = "zcode://workspace/open?path=";

const TUI_MISSING_MARKERS: &[&str] = &[
    "Cannot find package '@zcode/tui'",
    "Cannot find module '@zcode/tui'",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExeIdentity {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TuiMemo {
    no_tui: bool,
    identity: ExeIdentity,
}

/// Encode a path component identically to Python's `urllib.parse.quote(s, safe="")`.
pub fn percent_encode_all(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input.as_bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => unreachable!(),
    }
}

pub fn zcode_workspace_link(directory: &str) -> String {
    format!(
        "{ZCODE_WORKSPACE_LINK_PREFIX}{}",
        percent_encode_all(directory)
    )
}

/// Find `program` on `PATH` (similar to `shutil.which` for basic executable lookup).
pub fn which_on_path(program: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            if let Some(pathext) = env::var_os("PATHEXT") {
                for ext in env::split_paths(&pathext) {
                    let ext_str = ext.to_string_lossy();
                    let with_ext = dir.join(format!("{program}{ext_str}"));
                    if is_executable_file(&with_ext) {
                        return Some(with_ext);
                    }
                }
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// True when the `zcode` on PATH is the terminal CLI (script wrapper `#!` or `.cmd`/`.bat`)
/// rather than the native desktop binary.
pub fn zcode_cli_on_path() -> bool {
    let Some(exe) = which_on_path("zcode") else {
        return false;
    };
    let lower = exe.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        return true;
    }
    let Ok(mut fh) = File::open(exe) else {
        return false;
    };
    let mut header = [0u8; 2];
    matches!(fh.read_exact(&mut header), Ok(()) if &header == b"#!")
}

pub fn zcode_exe_identity() -> Option<ExeIdentity> {
    let exe = which_on_path("zcode")?;
    let meta = fs::metadata(&exe).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some(ExeIdentity {
        path: exe.to_string_lossy().into_owned(),
        size: meta.len(),
        mtime,
    })
}

pub fn zcode_tui_known_missing(memo_path: &Path) -> bool {
    let Some(identity) = zcode_exe_identity() else {
        return false;
    };
    let Ok(bytes) = fs::read(memo_path) else {
        return false;
    };
    let Ok(memo) = serde_json::from_slice::<TuiMemo>(&bytes) else {
        return false;
    };
    memo.no_tui && memo.identity == identity
}

pub fn zcode_remember_tui_missing(memo_path: &Path) {
    let Some(identity) = zcode_exe_identity() else {
        return;
    };
    let memo = TuiMemo {
        no_tui: true,
        identity,
    };
    let Some(parent) = memo_path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp = memo_path.with_extension(format!("json.{}.tmp", std::process::id()));
    let Ok(bytes) = serde_json::to_vec(&memo) else {
        return;
    };
    if let Ok(mut fh) = File::create(&tmp) {
        if fh.write_all(&bytes).is_ok() && fh.flush().is_ok() {
            let _ = fs::rename(&tmp, memo_path);
            return;
        }
    }
    let _ = fs::remove_file(&tmp);
}

pub fn zcode_stderr_says_no_tui(text: &str) -> bool {
    TUI_MISSING_MARKERS.iter().any(|m| text.contains(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_link_matches_python_quote() {
        assert_eq!(
            zcode_workspace_link("/home/hunt/work/my project"),
            "zcode://workspace/open?path=%2Fhome%2Fhunt%2Fwork%2Fmy%20project"
        );
        assert_eq!(
            zcode_workspace_link("C:\\Users\\hunt\\repo_1-a.b~c"),
            "zcode://workspace/open?path=C%3A%5CUsers%5Chunt%5Crepo_1-a.b~c"
        );
    }

    #[test]
    fn stderr_no_tui_detection() {
        assert!(zcode_stderr_says_no_tui(
            "Error: Cannot find package '@zcode/tui' imported from ..."
        ));
        assert!(zcode_stderr_says_no_tui(
            "Error: Cannot find module '@zcode/tui'"
        ));
        assert!(!zcode_stderr_says_no_tui("some other error"));
    }
}
