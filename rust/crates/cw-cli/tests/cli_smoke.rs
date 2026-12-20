use std::fs;
use std::process::Command;

fn cw_bin() -> &'static str {
    env!("CARGO_BIN_EXE_cw")
}


#[test]
fn version_is_handled_natively() {
    let out = Command::new(cw_bin()).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("crossweave {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn help_is_handled_natively_without_python() {
    let out = Command::new(cw_bin())
        .arg("--help")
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

    let out = Command::new(cw_bin())
        .args(["claude", "-p", "-y", "hello"])
        .env("PATH", &tmp)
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
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.starts_with("Usage: cw ui"), "stdout: {help_out}");

    let bad = Command::new(cw_bin())
        .args(["ui", "extra"])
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
        .output()
        .unwrap();
    assert!(tray_help.status.success());
    assert!(
        String::from_utf8_lossy(&tray_help.stdout).starts_with("Usage: cw tray"),
        "stdout: {}",
        String::from_utf8_lossy(&tray_help.stdout)
    );
}

/// Legacy command names are links (or launchers) to the one binary; `ai-sessions` behaves
/// like `cw sessions`, as the Python `ai-sessions` entry point did.
#[cfg(unix)]
#[test]
fn legacy_names_and_ai_sessions() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let tmp = std::env::temp_dir().join(format!("cw_legacy_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (home, bin, work) = (tmp.join("home"), tmp.join("bin"), tmp.join("work"));
    for d in [&home, &bin, &work] {
        fs::create_dir_all(d).unwrap();
    }
    let proj = home.join(".claude/projects/-work");
    fs::create_dir_all(&proj).unwrap();
    fs::write(
        proj.join("11111111-1111-4111-8111-111111111111.jsonl"),
        format!(
            "{}\n",
            r#"{"type":"user","cwd":"/work","message":{"content":"legacy name check"}}"#
        ),
    )
    .unwrap();
    for name in ["ai-sessions", "ai", "aim", "aimux", "clisweave", "crossweave", "cx"] {
        symlink(cw_bin(), bin.join(name)).unwrap();
    }
    let fake_claude = bin.join("claude");
    fs::write(&fake_claude, "#!/bin/sh\necho \"CW_PROG=${CW_PROG-unset}\"\n").unwrap();
    fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();

    let run = |exe: &std::path::Path, args: &[&str], prog: Option<&str>| {
        let mut cmd = Command::new(exe);
        cmd.args(args)
            .current_dir(&work)
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("NO_COLOR", "1")
            .env("COLUMNS", "120")
            .env("CW_AUTO", "off")
            .env("CW_CONTEXT", "off")
            .env("TZ", "UTC")
            .env_remove("CW_PROG")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME");
        if let Some(p) = prog {
            cmd.env("CW_PROG", p);
        }
        let out = cmd.output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let cw = std::path::Path::new(cw_bin());
    let ai_sessions = bin.join("ai-sessions");

    let listed = run(cw, &["sessions"], None);
    assert_eq!(listed.0, Some(0));
    assert!(listed.1.contains("legacy name check"), "{}", listed.1);
    assert_eq!(run(&ai_sessions, &[], None), listed);
    assert_eq!(run(&ai_sessions, &["list"], None), listed);
    assert_eq!(
        run(&ai_sessions, &["list", "--tool", "claude"], None),
        run(cw, &["sessions", "--tool", "claude"], None)
    );
    assert_eq!(run(&ai_sessions, &["stats"], None), run(cw, &["stats"], None));
    let help = run(&ai_sessions, &["--help"], None);
    assert!(help.1.starts_with("Usage: ai-sessions [list|resume|stats]"), "{}", help.1);
    // A launcher that cannot be a symlink names the command in CW_PROG instead.
    assert_eq!(run(cw, &[], Some("ai-sessions")), listed);

    for name in ["ai", "aim", "aimux", "clisweave", "crossweave", "cx"] {
        let (code, out) = run(&bin.join(name), &["--version"], None);
        assert_eq!(code, Some(0));
        assert!(out.starts_with("crossweave "), "{name}: {out}");
        let (_, usage) = run(&bin.join(name), &["--help"], None);
        assert!(usage.starts_with(&format!("Usage: {name} <")), "{name}: {usage}");
    }
    // CW_PROG is not passed on to the tools cw starts.
    let (_, out) = run(cw, &["claude", "-p", "-y", "hi"], Some("aimux"));
    assert_eq!(out.trim(), "CW_PROG=unset");

    let _ = fs::remove_dir_all(&tmp);
}

/// A cw that is neither the prebuilt binary nor in a git checkout says how to reinstall and
/// exits 1; there is no pip fallback any more.
#[test]
fn update_outside_prebuilt_and_checkout_asks_to_reinstall() {
    let tmp = std::env::temp_dir().join(format!("cw_update_copy_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("home")).unwrap();
    let exe = tmp.join(if cfg!(windows) { "cw.exe" } else { "cw" });
    fs::copy(cw_bin(), &exe).unwrap();
    let run = || {
        Command::new(&exe)
            .arg("update")
            .env("HOME", tmp.join("home"))
            .env("USERPROFILE", tmp.join("home"))
            .env_remove("CROSSWEAVE_REPO_DIR")
            .env_remove("CLISWEAVE_REPO_DIR")
            .env_remove("AIMUX_REPO_DIR")
            .env("PATH", &tmp)
            .output()
    };
    // A test thread forking at the moment fs::copy held the copy open for
    // writing leaves that fd in its child, so exec can briefly see ETXTBSY.
    let mut out = run();
    for _ in 0..50 {
        match &out {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20));
                out = run();
            }
            _ => break,
        }
    }
    let out = out.unwrap();
    let _ = fs::remove_dir_all(&tmp);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("install.sh | bash"), "{stderr}");
    assert!(stderr.contains("install.ps1 | iex"), "{stderr}");
    assert!(!stderr.to_ascii_lowercase().contains("pip"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn closed_stdout_pipe_exits_quietly() {
    // `cw stats | head` and `cw doctor | head`: the reader is gone before cw writes.
    let tmp = std::env::temp_dir().join(format!("cw_closed_pipe_{}", std::process::id()));
    fs::create_dir_all(&tmp).unwrap();
    for cmd in ["stats", "doctor"] {
        let mut child = Command::new(cw_bin())
            .arg(cmd)
            .env("HOME", &tmp)
            .env("CW_AUTO", "off")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("panicked"), "{cmd}: {stderr}");
        assert_eq!(out.status.code(), Some(0), "{cmd}: {stderr}");
    }
    let _ = fs::remove_dir_all(&tmp);
}
