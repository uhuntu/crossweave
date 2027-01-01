use std::fs;
use std::path::{Component, Path, PathBuf};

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

pub(crate) fn lexically_normalize_path(p: &Path) -> PathBuf {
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

pub fn lexically_normalized_eq(a: &Path, b: &Path) -> bool {
    lexically_normalize_path(a) == lexically_normalize_path(b)
}

