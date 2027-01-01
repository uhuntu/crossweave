use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::zcode::which_on_path;

use super::{
    detect_repo_dir, run_with_retries, GIT_FATAL_MARKERS, SELF_UPDATE_RETRIES, UPDATE_PROXY_ENV,
};

pub const PREBUILT_DIR_NAME: &str = "crossweave-bin";
pub const RELEASE_BASE_ENV: &str = "CROSSWEAVE_RELEASE_BASE";
pub const DEFAULT_RELEASE_BASE: &str =
    "https://github.com/uhuntu/crossweave/releases/latest/download";

pub fn is_prebuilt_path(exe: &Path) -> bool {
    exe.parent()
        .and_then(|d| d.file_name())
        .is_some_and(|n| n == PREBUILT_DIR_NAME)
}

/// Release asset name for this build; must match .github/workflows/release.yml.
pub fn release_asset_name() -> Option<&'static str> {
    asset_name_for(env::consts::OS, env::consts::ARCH)
}

/// The Linux assets are static musl binaries but keep the `-unknown-linux-gnu` names, which
/// older installers and `cw update` already download.
pub(super) fn asset_name_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("windows", "x86_64") => Some("cw-x86_64-pc-windows-msvc.exe"),
        ("windows", "aarch64") => Some("cw-aarch64-pc-windows-msvc.exe"),
        ("linux", "x86_64") => Some("cw-x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("cw-aarch64-unknown-linux-gnu"),
        ("macos", "x86_64") => Some("cw-x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("cw-aarch64-apple-darwin"),
        _ => None,
    }
}

pub const INSTALL_SH: &str =
    "curl -fsSL https://raw.githubusercontent.com/uhuntu/crossweave/master/install.sh | bash";
pub const INSTALL_PS1: &str =
    "irm https://raw.githubusercontent.com/uhuntu/crossweave/master/install.ps1 | iex";

/// What `cw update` does when this binary is neither the prebuilt release binary nor part
/// of a git checkout (for example a copy, or a `cargo install`).
pub fn reinstall_message() -> String {
    format!(
        "cw update: this cw is neither the prebuilt release binary (~/.local/share/{PREBUILT_DIR_NAME}) \
         nor built from a git checkout, so it cannot update itself.\n\
         Reinstall the latest release instead:\n  \
         Linux / macOS:       {INSTALL_SH}\n  \
         Windows PowerShell:  {INSTALL_PS1}"
    )
}

/// First token of a `.sha256` file, lowercased, if it looks like a digest.
pub fn parse_sha256_file(content: &str) -> Option<String> {
    let token = content.split_whitespace().next()?.to_ascii_lowercase();
    (token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())).then_some(token)
}

/// Whether this curl understands `--retry-all-errors` (added in curl 7.71).
/// By default `--retry` only covers "transient" failures (timeouts, 5xx); a
/// mid-transfer TLS reset -- curl 56, "unexpected eof while reading", common
/// on flaky international links -- is not retried at all without this flag.
/// Older curl rejects the unknown option outright, so probe once before use.
fn curl_retry_all_errors_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        Command::new("curl")
            .args(["--retry-all-errors", "--version"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn curl_fetch(url: &str, dest: &Path, proxy: Option<&str>) -> Result<(), String> {
    let ua = format!("crossweave/{}", crate::VERSION);
    let mut cmd = Command::new("curl");
    cmd.args([
        "-fsSL",
        "--retry",
        "3",
        "--retry-delay",
        "2",
        "--connect-timeout",
        "30",
        "-A",
        &ua,
        "-o",
    ])
    .arg(dest);
    if curl_retry_all_errors_supported() {
        cmd.arg("--retry-all-errors");
    }
    if let Some(p) = proxy.filter(|s| !s.is_empty()) {
        cmd.args(["-x", p]);
    }
    cmd.arg(url);
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "download of {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Put `new` in place of the running binary `exe`. Unix can rename over a
/// running executable; Windows can't, but it can rename the running file
/// aside, so the old one moves to `<exe>.old` and is removed next time.
fn replace_exe(new: &Path, exe: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(new, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod failed: {e}"))?;
        #[cfg(target_os = "linux")]
        {
            let probe = Command::new(new)
                .arg("--version")
                .output()
                .map_err(|e| format!("cannot run downloaded cw, keeping current version: {e}"))?;
            if !probe.status.success() {
                return Err(format!(
                    "downloaded cw failed --version ({}), keeping current version: {}",
                    probe.status,
                    String::from_utf8_lossy(&probe.stderr).trim()
                ));
            }
        }
        fs::rename(new, exe).map_err(|e| format!("could not replace {}: {e}", exe.display()))
    }
    #[cfg(not(unix))]
    {
        let old = old_exe_path(exe);
        let _ = fs::remove_file(&old);
        fs::rename(exe, &old)
            .map_err(|e| format!("could not move {} aside: {e}", exe.display()))?;
        if let Err(e) = fs::rename(new, exe) {
            let _ = fs::rename(&old, exe);
            return Err(format!("could not replace {}: {e}", exe.display()));
        }
        Ok(())
    }
}

pub(super) fn old_exe_path(exe: &Path) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    exe.with_file_name(name)
}

/// Ok(true) when `exe` was replaced, Ok(false) when it already matched.
fn fetch_verified_and_replace(
    url: &str,
    tmp: &Path,
    tmp_sha: &Path,
    exe: &Path,
    proxy: Option<&str>,
) -> Result<bool, String> {
    curl_fetch(&format!("{url}.sha256"), tmp_sha, proxy)?;
    let expected = fs::read_to_string(tmp_sha)
        .ok()
        .and_then(|s| parse_sha256_file(&s))
        .ok_or_else(|| "the release checksum file is malformed".to_string())?;
    curl_fetch(url, tmp, proxy)?;
    let data = fs::read(tmp).map_err(|e| e.to_string())?;
    if crate::common::sha256_hex(&data) != expected {
        return Err("checksum mismatch for the downloaded binary; not installed".into());
    }
    if fs::read(exe).is_ok_and(|cur| cur == data) {
        return Ok(false);
    }
    replace_exe(tmp, exe)?;
    Ok(true)
}

pub fn update_prebuilt(exe: &Path, proxy: Option<&str>) -> i32 {
    // canonicalize() yields \\?\C:\... on Windows; show the familiar form.
    let shown = exe.display().to_string();
    println!(
        "Updating prebuilt binary at {} ...",
        shown.trim_start_matches(r"\\?\")
    );
    let _ = std::io::stdout().flush();
    // Left behind by the previous Windows update, once that process exited.
    let _ = fs::remove_file(old_exe_path(exe));
    let Some(asset) = release_asset_name() else {
        eprintln!("cw update: no prebuilt binary is published for this platform");
        return 1;
    };
    let base = env::var(RELEASE_BASE_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_BASE.to_string());
    let base = base.trim_end_matches('/');
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(".cw-update-{}", std::process::id()));
    let tmp_sha = dir.join(format!(".cw-update-{}.sha256", std::process::id()));

    let url = format!("{base}/{asset}");
    let result = fetch_verified_and_replace(&url, &tmp, &tmp_sha, exe, proxy);
    let _ = fs::remove_file(&tmp);
    let _ = fs::remove_file(&tmp_sha);

    match result {
        Ok(false) => {
            println!("cw is already the latest release ({}).", crate::VERSION);
            0
        }
        Ok(true) => {
            let version = Command::new(exe)
                .arg("--version")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            println!("Updated to {version}.");
            0
        }
        Err(e) => {
            eprintln!("cw update: {e}");
            if proxy.unwrap_or("").is_empty() {
                eprintln!(
                    "  hint: if the download could not reach GitHub, set {UPDATE_PROXY_ENV}=<proxy-url> or {RELEASE_BASE_ENV}=<mirror-url> and rerun."
                );
            }
            1
        }
    }
}

fn running_prebuilt_exe() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let resolved = fs::canonicalize(&exe).unwrap_or(exe);
    is_prebuilt_path(&resolved).then_some(resolved)
}

pub fn update_self() -> i32 {
    let proxy = env::var(UPDATE_PROXY_ENV).ok();
    if let Some(exe) = running_prebuilt_exe() {
        return update_prebuilt(&exe, proxy.as_deref());
    }
    let Some(repo) = detect_repo_dir() else {
        eprintln!("{}", reinstall_message());
        return 1;
    };
    println!("Updating git install at {} ...", repo.display());
    let _ = std::io::stdout().flush();
    let argv: Vec<String> = vec![
        "git".into(),
        "-C".into(),
        repo.to_string_lossy().into_owned(),
        "pull".into(),
        "--ff-only".into(),
    ];
    let give_up_markers = GIT_FATAL_MARKERS;

    let (code, gave_up, _) = run_with_retries(
        &argv,
        SELF_UPDATE_RETRIES,
        proxy.as_deref(),
        &[],
        give_up_markers,
        &[],
        false,
        None,
        None,
    );
    if code != 0 && gave_up {
        eprintln!(
            "cw update: this failure isn't transient, so it was not retried -- the message above is the real error"
        );
    } else if code != 0 && proxy.as_deref().unwrap_or("").is_empty() {
        eprintln!(
            "  hint: the update itself could not reach its source. If you have a working proxy, set {UPDATE_PROXY_ENV}=<proxy-url> and rerun -- failed updates retry through it automatically."
        );
    } else if code == 0 {
        let manifest = repo.join("rust").join("Cargo.toml");
        if manifest.is_file() {
            match find_cargo_bin() {
                Some(cargo) => {
                    println!("Rebuilding native Rust binary (release)...");
                    let _ = std::io::stdout().flush();
                    let build_argv = vec![
                        cargo,
                        "build".into(),
                        "--manifest-path".into(),
                        manifest.to_string_lossy().into_owned(),
                        "--release".into(),
                        "--locked".into(),
                    ];
                    let (bcode, _, _) = run_with_retries(
                        &build_argv,
                        1,
                        proxy.as_deref(),
                        &[],
                        &[],
                        &[],
                        false,
                        None,
                        None,
                    );
                    return bcode;
                }
                None => {
                    eprintln!(
                        "cw update: {} was updated, but cargo was not found, so cw was not \
                         rebuilt. Install Rust (https://rustup.rs) and run ./install.sh there.",
                        repo.display()
                    );
                    return 1;
                }
            }
        }
    }
    code
}

fn find_cargo_bin() -> Option<String> {
    if let Some(found) = which_on_path("cargo") {
        return Some(found.to_string_lossy().into_owned());
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    let exe_name = if cfg!(windows) { "cargo.exe" } else { "cargo" };
    let cand = home.join(".cargo").join("bin").join(exe_name);
    cand.is_file().then(|| cand.to_string_lossy().into_owned())
}

