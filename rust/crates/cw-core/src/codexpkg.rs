use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::VERSION;

pub const RELEASES_API: &str = "https://api.github.com/repos/openai/codex/releases/latest";
pub const RELEASES_LATEST_URL: &str = "https://github.com/openai/codex/releases/latest";

const MIB: usize = 1024 * 1024;

const CURL_ATTEMPTS: usize = 3;
const CURL_RETRY_DELAY_SECS: u64 = 2;

/// Run curl, retrying curl-level failures (connection resets -- curl 56,
/// "unexpected eof while reading" -- and timeouts). Returns the last
/// attempt's output; callers inspect its status as usual.
///
/// Deliberately not curl's own --retry: curl writes a failed attempt's
/// response body to stdout before retrying, which would corrupt
/// fetch_latest_version's body+http_code parsing, and --retry would also
/// stall the 403/429 fast path to the redirect fallback. HTTP error
/// responses exit 0, so they are never retried here.
fn curl_output_with_retries(build: impl Fn() -> Command) -> std::io::Result<std::process::Output> {
    retry_command(
        build,
        CURL_ATTEMPTS,
        std::time::Duration::from_secs(CURL_RETRY_DELAY_SECS),
    )
}

fn retry_command(
    build: impl Fn() -> Command,
    attempts: usize,
    delay: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    let mut out = build().output()?;
    for attempt in 1..attempts {
        if out.status.success() {
            break;
        }
        eprintln!(
            "  curl failed ({}); retry {attempt}/{attempts} ...",
            out.status
        );
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        out = build().output()?;
    }
    Ok(out)
}

pub fn find_standalone_install() -> Option<(PathBuf, String, String)> {
    find_standalone_install_from_which(crate::zcode::which_on_path("codex").as_deref())
}

pub fn find_standalone_install_from_which(
    which_codex: Option<&Path>,
) -> Option<(PathBuf, String, String)> {
    let exe = which_codex?;
    let exe = fs::canonicalize(exe).ok()?;
    let base = exe.file_name()?.to_str()?;
    if base != "codex" && base != "codex.exe" {
        return None;
    }
    let bin_dir = exe.parent()?;
    let release_dir = bin_dir.parent()?;
    let releases_dir = release_dir.parent()?;
    let standalone = releases_dir.parent()?;
    let packages = standalone.parent()?;
    if bin_dir.file_name()?.to_str()? != "bin"
        || releases_dir.file_name()?.to_str()? != "releases"
        || standalone.file_name()?.to_str()? != "standalone"
        || packages.file_name()?.to_str()? != "packages"
    {
        return None;
    }
    let rel_name = release_dir.file_name()?.to_str()?;
    let (version, target) = rel_name.split_once('-')?;
    if version.is_empty() || target.is_empty() {
        return None;
    }
    let current = standalone.join("current");
    let meta = fs::symlink_metadata(&current).ok()?;
    if !meta.file_type().is_symlink() && !meta.is_dir() {
        return None;
    }
    Some((
        standalone.to_path_buf(),
        version.to_string(),
        target.to_string(),
    ))
}

pub fn parse_release_tag(tag: &str) -> &str {
    match tag.rsplit_once('v') {
        Some((_, ver)) => ver,
        None => tag,
    }
}

fn github_token() -> Option<String> {
    for name in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(tok) = env::var(name) {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn is_valid_semver_prefix(v: &str) -> bool {
    let mut parts = v.split('.');
    let (Some(a), Some(b), Some(c)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !a.is_empty()
        && a.bytes().all(|x| x.is_ascii_digit())
        && !b.is_empty()
        && b.bytes().all(|x| x.is_ascii_digit())
        && !c.is_empty()
        && c.bytes()
            .take_while(|x| *x != b'-' && *x != b'+')
            .all(|x| x.is_ascii_digit())
}

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn fetch_latest_version(proxy: Option<&str>) -> Result<(String, String), String> {
    let ua = format!("crossweave/{VERSION}");
    let out = curl_output_with_retries(|| {
        let mut cmd = Command::new("curl");
        cmd.args([
            "-sS",
            "--max-time",
            "30",
            "-H",
            &format!("User-Agent: {ua}"),
            "-H",
            "Accept: application/vnd.github+json",
            "-w",
            "\n%{http_code}",
        ]);
        if let Some(p) = proxy.filter(|s| !s.is_empty()) {
            cmd.args(["-x", p]);
        }
        if let Some(tok) = github_token() {
            cmd.args(["-H", &format!("Authorization: Bearer {tok}")]);
        }
        cmd.arg(RELEASES_API);
        cmd
    })
    .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "curl failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let (body, code_str) = raw.rsplit_once('\n').unwrap_or(("", ""));
    let code: u16 = code_str.trim().parse().unwrap_or(0);
    let tag = if code == 403 || code == 429 {
        fetch_latest_tag_from_redirect(proxy, &ua)?
    } else if (200..300).contains(&code) {
        let payload: Value =
            serde_json::from_str(body).map_err(|e| format!("invalid GitHub JSON: {e}"))?;
        payload
            .get("tag_name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "GitHub response missing tag_name".to_string())?
            .to_string()
    } else {
        return Err(format!("GitHub API returned HTTP {code}"));
    };

    let version = parse_release_tag(&tag).to_string();
    if !is_valid_semver_prefix(&version) {
        return Err(format!("unexpected codex release tag {tag:?}"));
    }
    Ok((version, tag))
}

fn fetch_latest_tag_from_redirect(proxy: Option<&str>, ua: &str) -> Result<String, String> {
    let out = curl_output_with_retries(|| {
        let mut cmd = Command::new("curl");
        cmd.args([
            "-sSLI",
            "--max-time",
            "30",
            "-H",
            &format!("User-Agent: {ua}"),
            "-o",
            "/dev/null",
            "-w",
            "%{url_effective}",
        ]);
        if let Some(p) = proxy.filter(|s| !s.is_empty()) {
            cmd.args(["-x", p]);
        }
        cmd.arg(RELEASES_LATEST_URL);
        cmd
    })
    .map_err(|e| format!("failed to run curl redirect check: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "redirect check failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let final_url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if let Some((_, rest)) = final_url.split_once("/releases/tag/") {
        let raw_tag = rest.split(['/', '?', '#']).next().unwrap_or("");
        if !raw_tag.is_empty() {
            return Ok(pct_decode(raw_tag));
        }
    }
    Err(format!(
        "unexpected codex release redirect URL {final_url:?}"
    ))
}

pub fn download_package(
    tag: &str,
    target: &str,
    dest: &Path,
    proxy: Option<&str>,
) -> Result<(), String> {
    let url = format!(
        "https://github.com/openai/codex/releases/download/{tag}/codex-package-{target}.tar.gz"
    );
    let ua = format!("crossweave/{VERSION}");
    // Each attempt is a fresh curl with -o, so a retried download restarts
    // into a truncated dest file rather than appending to a partial one.
    let out = curl_output_with_retries(|| {
        let mut cmd = Command::new("curl");
        cmd.args(["-fsSL", "--connect-timeout", "60", "-A", &ua, "-o"])
            .arg(dest);
        if let Some(p) = proxy.filter(|s| !s.is_empty()) {
            cmd.args(["-x", p]);
        }
        cmd.arg(&url);
        cmd
    })
    .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "download failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    if let Ok(meta) = fs::metadata(dest) {
        let mib = (meta.len() as usize) / MIB;
        println!("  downloaded {mib} MiB");
    }
    Ok(())
}

fn parse_octal(field: &[u8]) -> usize {
    let s = std::str::from_utf8(field)
        .unwrap_or("")
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if s.is_empty() {
        return 0;
    }
    usize::from_str_radix(s, 8).unwrap_or(0)
}

fn cstr_field(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn parse_pax_path(data: &[u8]) -> Option<String> {
    let mut pos = 0usize;
    while pos < data.len() {
        let Some(sp) = data[pos..].iter().position(|&b| b == b' ') else {
            break;
        };
        let len_str = std::str::from_utf8(&data[pos..pos + sp]).ok()?;
        let rec_len: usize = len_str.parse().ok()?;
        if rec_len == 0 || pos + rec_len > data.len() {
            break;
        }
        let rec = std::str::from_utf8(&data[pos + sp + 1..pos + rec_len]).ok()?;
        let rec = rec.trim_end_matches('\n');
        if let Some(val) = rec.strip_prefix("path=") {
            return Some(val.to_string());
        }
        pos += rec_len;
    }
    None
}

fn is_safe_archive_rel(name: &str) -> Option<PathBuf> {
    let norm = name.replace('\\', "/");
    if norm.starts_with('/') {
        return None;
    }
    // Check Windows drive prefix like C:...
    let bytes = norm.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return None;
    }
    let mut rel = PathBuf::new();
    for seg in norm.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        rel.push(seg);
    }
    if rel.as_os_str().is_empty() {
        return None;
    }
    for comp in rel.components() {
        if !matches!(comp, Component::Normal(_)) {
            return None;
        }
    }
    Some(rel)
}

pub fn safe_extract(archive: &Path, dest: &Path) -> Result<(), String> {
    let dest_real = fs::canonicalize(dest).map_err(|e| format!("invalid extract dest: {e}"))?;
    let mut child = Command::new("gzip")
        .arg("-dc")
        .arg(archive)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run gzip: {e}"))?;
    let mut tar_stream = child
        .stdout
        .take()
        .ok_or_else(|| "missing gzip stdout".to_string())?;

    let mut pax_path: Option<String> = None;
    let mut gnu_longname: Option<String> = None;
    let mut header = [0u8; 512];

    loop {
        match tar_stream.read_exact(&mut header) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("tar read error: {e}")),
        }
        if header.iter().all(|&b| b == 0) {
            break;
        }

        let size = parse_octal(&header[124..136]);
        #[cfg_attr(not(unix), allow(unused_variables))]
        let mode = parse_octal(&header[100..108]);
        let typeflag = header[156];
        let mut raw_name = cstr_field(&header[0..100]);
        let prefix = cstr_field(&header[345..500]);
        if !prefix.is_empty() {
            raw_name = format!("{prefix}/{raw_name}");
        }

        let padded = size.div_ceil(512) * 512;
        let mut payload = vec![0u8; padded];
        if padded > 0 {
            tar_stream
                .read_exact(&mut payload)
                .map_err(|e| format!("tar payload read error: {e}"))?;
        }
        let content = &payload[..size];

        if typeflag == b'x' {
            pax_path = parse_pax_path(content);
            continue;
        }
        if typeflag == b'L' {
            gnu_longname = Some(cstr_field(content));
            continue;
        }

        let effective_name = pax_path
            .take()
            .or_else(|| gnu_longname.take())
            .unwrap_or(raw_name);

        if typeflag == b'g' {
            continue;
        }

        let Some(rel) = is_safe_archive_rel(&effective_name) else {
            continue;
        };
        let target = dest_real.join(&rel);
        if !target.starts_with(&dest_real) {
            continue;
        }

        match typeflag {
            b'5' => {
                fs::create_dir_all(&target).map_err(|e| format!("mkdir failed: {e}"))?;
            }
            b'0' | 0 => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
                }
                let mut f =
                    File::create(&target).map_err(|e| format!("create file failed: {e}"))?;
                f.write_all(content)
                    .map_err(|e| format!("write file failed: {e}"))?;
                #[cfg(unix)]
                if mode != 0 {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(
                        &target,
                        fs::Permissions::from_mode((mode as u32) & 0o777),
                    );
                }
            }
            _ => {
                // Deliberately ignore symlinks, hardlinks, FIFOs, devices
            }
        }
    }

    let status = child.wait().map_err(|e| format!("gzip wait failed: {e}"))?;
    if !status.success() {
        return Err(format!("gzip exited with {status}"));
    }
    Ok(())
}

pub fn validate_package(extract_dir: &Path) -> Result<Value, String> {
    let manifest_path = extract_dir.join("codex-package.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("missing codex-package.json: {e}"))?;
    let manifest: Value =
        serde_json::from_str(&raw).map_err(|e| format!("invalid codex-package.json: {e}"))?;
    let layout = manifest.get("layoutVersion").and_then(|v| v.as_i64());
    if layout != Some(1) {
        return Err(format!(
            "unsupported codex package layoutVersion {:?}",
            layout
        ));
    }
    let entrypoint = manifest
        .get("entrypoint")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if entrypoint.is_empty() || !extract_dir.join(entrypoint).is_file() {
        return Err(format!(
            "codex package entrypoint {:?} missing from archive",
            entrypoint
        ));
    }
    Ok(manifest)
}

fn create_dir_symlink(link: &Path, target: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).map_err(|e| format!("symlink failed: {e}"))
    }
    #[cfg(not(unix))]
    {
        let _ = target;
        Err(format!(
            "unsupported platform for symlink {}",
            link.display()
        ))
    }
}

pub fn repoint_current(standalone: &Path, release_dir: &Path) -> Result<(), String> {
    let current = standalone.join("current");
    if let Ok(meta) = fs::symlink_metadata(&current) {
        if !meta.file_type().is_symlink() {
            return Err(format!(
                "{} is not a link; refusing to replace it",
                current.display()
            ));
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staging = standalone.join(format!(".cw-current-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&staging).map_err(|e| format!("staging dir failed: {e}"))?;
    let candidate = staging.join("next");
    let backup = staging.join("previous");
    let mut preserve_backup = false;

    let res = (|| -> Result<(), String> {
        create_dir_symlink(&candidate, release_dir)?;
        if fs::symlink_metadata(&current).is_ok() {
            fs::rename(&current, &backup).map_err(|e| format!("backup rename failed: {e}"))?;
        }
        if let Err(err) = fs::rename(&candidate, &current) {
            if fs::symlink_metadata(&backup).is_ok() {
                if let Err(restore_err) = fs::rename(&backup, &current) {
                    preserve_backup = true;
                    return Err(format!(
                        "could not restore {}; the original link is preserved at {} ({restore_err})",
                        current.display(),
                        backup.display()
                    ));
                }
            }
            return Err(format!("activate link failed: {err}"));
        }
        Ok(())
    })();

    if !preserve_backup {
        let _ = fs::remove_file(&candidate);
        let _ = fs::remove_file(&backup);
        let _ = fs::remove_dir(&staging);
    }
    res
}

pub fn install_latest(proxy: Option<&str>) -> i32 {
    let Some((standalone, version, target)) = find_standalone_install() else {
        eprintln!(
            "codex is not a standalone install (no packages/standalone next to the codex binary); cannot fall back to a direct install"
        );
        return 1;
    };
    let (latest, tag) = match fetch_latest_version(proxy) {
        Ok(v) => v,
        Err(exc) => {
            eprintln!("could not query the latest codex release from GitHub: {exc}");
            return 1;
        }
    };
    if latest == version {
        println!("codex {latest} is already installed; nothing to do");
        return 0;
    }
    let releases_dir = standalone.join("releases");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let workdir = releases_dir.join(format!("cw-codex-{}-{nanos}", std::process::id()));
    if let Err(e) = fs::create_dir_all(&workdir) {
        eprintln!("codex install from GitHub Releases failed: {e}");
        return 1;
    }

    let res = (|| -> Result<(), String> {
        let archive = workdir.join("package.tar.gz");
        println!("  installing codex {latest} ({target}) from GitHub Releases ...");
        download_package(&tag, &target, &archive, proxy)?;
        let extract_dir = workdir.join("pkg");
        fs::create_dir_all(&extract_dir).map_err(|e| format!("mkdir failed: {e}"))?;
        safe_extract(&archive, &extract_dir)?;
        let manifest = validate_package(&extract_dir)?;
        if let Some(ver) = manifest.get("version").and_then(|v| v.as_str()) {
            if ver != latest {
                return Err(format!("package says version {ver}, expected {latest}"));
            }
        }
        let dest = releases_dir.join(format!("{latest}-{target}"));
        if dest.exists() {
            fs::remove_dir_all(&dest).map_err(|e| format!("remove old dest failed: {e}"))?;
        }
        fs::rename(&extract_dir, &dest).map_err(|e| format!("move release failed: {e}"))?;
        repoint_current(&standalone, &dest)?;
        fs::write(
            standalone.join("auto-update-version"),
            format!("{latest}-{target}"),
        )
        .map_err(|e| format!("write auto-update-version failed: {e}"))?;
        println!(
            "codex {latest} installed from GitHub Releases; the previous release ({version}) is kept under releases/ -- point 'current' back at it to roll back"
        );
        Ok(())
    })();

    let _ = fs::remove_dir_all(&workdir);
    match res {
        Ok(()) => 0,
        Err(exc) => {
            eprintln!("codex install from GitHub Releases failed: {exc}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_release_tag_strips_prefix() {
        assert_eq!(parse_release_tag("rust-v0.164.0"), "0.164.0");
        assert_eq!(parse_release_tag("v0.160.1"), "0.160.1");
    }

    #[test]
    #[cfg(unix)] // the standalone layout's `current` is a symlink; unsupported elsewhere
    fn standalone_layout_detected_from_path() {
        let root = std::env::temp_dir().join(format!("cw_codexpkg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let rel = root.join("packages/standalone/releases/0.163.0-x86_64-unknown-linux-gnu/bin");
        fs::create_dir_all(&rel).unwrap();
        let exe = rel.join("codex");
        fs::write(&exe, "").unwrap();
        let cur = root.join("packages/standalone/current");
        create_dir_symlink(&cur, rel.parent().unwrap()).unwrap();

        let (st, ver, tgt) = find_standalone_install_from_which(Some(&exe)).unwrap();
        assert_eq!(
            st,
            fs::canonicalize(root.join("packages/standalone")).unwrap()
        );
        assert_eq!(ver, "0.163.0");
        assert_eq!(tgt, "x86_64-unknown-linux-gnu");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(unix)]
    fn retry_command_retries_until_success() {
        let calls = std::cell::Cell::new(0);
        let out = retry_command(
            || {
                let n = calls.get();
                calls.set(n + 1);
                let mut cmd = Command::new("sh");
                cmd.arg("-c").arg(if n == 0 {
                    "echo first attempt fails >&2; exit 56"
                } else {
                    "echo recovered"
                });
                cmd
            },
            3,
            std::time::Duration::ZERO,
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(calls.get(), 2);
        assert!(String::from_utf8_lossy(&out.stdout).contains("recovered"));
    }

    #[test]
    #[cfg(unix)]
    fn retry_command_gives_up_after_last_attempt() {
        let calls = std::cell::Cell::new(0);
        let out = retry_command(
            || {
                calls.set(calls.get() + 1);
                let mut cmd = Command::new("sh");
                cmd.arg("-c").arg("exit 56");
                cmd
            },
            3,
            std::time::Duration::ZERO,
        )
        .unwrap();
        assert!(!out.status.success());
        assert_eq!(calls.get(), 3);
    }
}
