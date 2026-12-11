use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn version_is_handled_natively() {
    let out = Command::new(cw_bin()).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "crossweave 0.4.0"
    );
}

#[test]
fn help_is_handled_natively_without_python() {
    let out = Command::new(cw_bin())
        .arg("--help")
        .env("CW_PY_BIN", "/nonexistent/python")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.starts_with("Usage: cw <"),
        "unexpected stdout: {stdout}"
    );
    assert!(stdout.contains("cw stats [--tool T]"));
}

#[test]
fn unknown_command_is_reported_natively() {
    let out = Command::new(cw_bin())
        .arg("bogus")
        .env("CW_PY_REPO", repo_root())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unknown tool 'bogus'"),
        "unexpected stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn print_mode_executes_tool_natively_without_python() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = std::env::temp_dir().join(format!("cw_smoke_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let fake_claude = tmp.join("claude");
    fs::write(&fake_claude, "#!/bin/sh\necho \"FAKE_CLAUDE:$*\"\n").unwrap();
    let mut perms = fs::metadata(&fake_claude).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_claude, perms).unwrap();

    // Point CW_PY_BIN to a nonexistent binary to prove Python was NOT invoked.
    let out = Command::new(cw_bin())
        .args(["claude", "-p", "-y", "hello"])
        .env("PATH", &tmp)
        .env("CW_PY_BIN", "/nonexistent/python")
        .output()
        .unwrap();

    let _ = fs::remove_dir_all(&tmp);

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "FAKE_CLAUDE:-p --dangerously-skip-permissions hello"
    );
}

#[test]
fn ui_help_and_non_tty_are_handled_natively_without_python() {
    let help = Command::new(cw_bin())
        .args(["ui", "--help"])
        .env("CW_PY_BIN", "/nonexistent/python")
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.starts_with("Usage: cw ui"), "stdout: {help_out}");

    let bad = Command::new(cw_bin())
        .args(["ui", "extra"])
        .env("CW_PY_BIN", "/nonexistent/python")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("unexpected argument 'extra'"),
        "stderr: {}",
        String::from_utf8_lossy(&bad.stderr)
    );

    let non_tty = Command::new(cw_bin())
        .arg("ui")
        .env("CW_PY_BIN", "/nonexistent/python")
        .output()
        .unwrap();
    assert_eq!(non_tty.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&non_tty.stderr).contains("interactive terminal"),
        "stderr: {}",
        String::from_utf8_lossy(&non_tty.stderr)
    );
}

#[test]
fn web_and_gui_help_are_handled_natively_without_python() {
    for sub in ["web", "gui"] {
        let help = Command::new(cw_bin())
            .args([sub, "--help"])
            .env("CW_PY_BIN", "/nonexistent/python")
            .output()
            .unwrap();
        assert!(
            help.status.success(),
            "sub={sub} stderr={}",
            String::from_utf8_lossy(&help.stderr)
        );
        let stdout = String::from_utf8_lossy(&help.stdout);
        assert!(
            stdout.starts_with("Usage: cw web"),
            "sub={sub} stdout={stdout}"
        );
    }

    let bad = Command::new(cw_bin())
        .args(["web", "--port", "99999"])
        .env("CW_PY_BIN", "/nonexistent/python")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("between 0 and 65535"),
        "stderr: {}",
        String::from_utf8_lossy(&bad.stderr)
    );

    let tray_help = Command::new(cw_bin())
        .args(["tray", "--help"])
        .env("CW_PY_BIN", "/nonexistent/python")
        .output()
        .unwrap();
    assert!(tray_help.status.success());
    assert!(
        String::from_utf8_lossy(&tray_help.stdout).starts_with("Usage: cw tray"),
        "stdout: {}",
        String::from_utf8_lossy(&tray_help.stdout)
    );
}
