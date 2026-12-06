use std::env;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const ZCODE_WORKSPACE_LINK_PREFIX: &str = "zcode://workspace/open?path=";

/// Encode a path component identically to Python's `urllib.parse.quote(s, safe="")`.
pub fn percent_encode_all(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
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
    format!("{ZCODE_WORKSPACE_LINK_PREFIX}{}", percent_encode_all(directory))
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
}
