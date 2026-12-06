use std::env;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::zcode::which_on_path;

pub const HERDR_ENV: &str = "HERDR_ENV";

pub fn inside_herdr() -> bool {
    inside_herdr_value(env::var(HERDR_ENV).ok().as_deref())
}

pub fn inside_herdr_value(val: Option<&str>) -> bool {
    val == Some("1")
}

/// POSIX `shlex.join` parity.
pub fn sh_join(words: &[String]) -> String {
    words
        .iter()
        .map(|w| sh_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

fn sh_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let safe = s.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-')
    });
    if safe {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub fn pane_id_from(stdout: &str) -> Result<String, String> {
    let reply: Value = serde_json::from_str(stdout)
        .map_err(|_| format!("herdr split did not return JSON: {:?}", truncate_str(stdout, 200)))?;
    let pane_id = reply
        .get("result")
        .and_then(|r| r.get("pane"))
        .and_then(|p| p.get("pane_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    pane_id
        .map(str::to_string)
        .ok_or_else(|| format!("herdr split reply had no pane id: {:?}", truncate_str(stdout, 200)))
}

fn root_pane_id_from(stdout: &str) -> Result<String, String> {
    let reply: Value = serde_json::from_str(stdout).map_err(|_| {
        format!(
            "herdr workspace create reply had no root pane: {:?}",
            truncate_str(stdout, 200)
        )
    })?;
    let pane_id = reply
        .get("result")
        .and_then(|r| r.get("root_pane"))
        .and_then(|p| p.get("pane_id"))
        .and_then(|v| v.as_str());
    pane_id.map(str::to_string).ok_or_else(|| {
        format!(
            "herdr workspace create reply had no root pane: {:?}",
            truncate_str(stdout, 200)
        )
    })
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn best_detail(stdout: &str, stderr: &str) -> String {
    let raw = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    truncate_str(raw, 200)
}

#[derive(Debug, Clone)]
pub struct CmdResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait HerdrHost {
    fn which_herdr(&self) -> bool;
    fn run(&mut self, argv: &[String]) -> Result<CmdResult, String>;
    fn spawn_server(&mut self) -> Result<(), String>;
    fn sleep(&self, dur: Duration);
}

struct RealHerdrHost;

impl HerdrHost for RealHerdrHost {
    fn which_herdr(&self) -> bool {
        which_on_path("herdr").is_some()
    }

    fn run(&mut self, argv: &[String]) -> Result<CmdResult, String> {
        let out = Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    "herdr is not on PATH".to_string()
                } else {
                    format!("herdr failed to execute: {err}")
                }
            })?;
        Ok(CmdResult {
            code: out.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn spawn_server(&mut self) -> Result<(), String> {
        let mut cmd = Command::new("herdr");
        cmd.arg("server")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                cmd.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        cmd.spawn().map_err(|_| "herdr is not on PATH".to_string())?;
        Ok(())
    }

    fn sleep(&self, dur: Duration) {
        thread::sleep(dur);
    }
}

pub fn open_in_new_pane<H: HerdrHost>(
    host: &mut H,
    argv: &[String],
    cwd: Option<&Path>,
) -> Result<String, String> {
    let mut split_argv = vec![
        "herdr".into(),
        "pane".into(),
        "split".into(),
        "--current".into(),
        "--direction".into(),
        "right".into(),
    ];
    if let Some(d) = cwd {
        split_argv.push("--cwd".into());
        split_argv.push(d.to_string_lossy().into_owned());
    }
    let split = host.run(&split_argv)?;
    if split.code != 0 {
        return Err(format!(
            "herdr pane split failed ({}): {}",
            split.code,
            best_detail(&split.stdout, &split.stderr)
        ));
    }
    let pane_id = pane_id_from(&split.stdout)?;
    let label_full = format!("cw {}", argv.join(" "));
    let label: String = label_full.trim().chars().take(60).collect();
    let _ = host.run(&[
        "herdr".into(),
        "pane".into(),
        "rename".into(),
        pane_id.clone(),
        label,
    ]);
    let mut cmd_words = Vec::with_capacity(1 + argv.len());
    cmd_words.push("cw".to_string());
    cmd_words.extend(argv.iter().cloned());
    let command = sh_join(&cmd_words);
    let run = host.run(&[
        "herdr".into(),
        "pane".into(),
        "run".into(),
        pane_id.clone(),
        command,
    ])?;
    if run.code != 0 {
        return Err(format!(
            "herdr pane run failed ({}): {}",
            run.code,
            best_detail(&run.stdout, &run.stderr)
        ));
    }
    Ok(pane_id)
}

pub fn server_running<H: HerdrHost>(host: &mut H) -> bool {
    let Ok(status) = host.run(&["herdr".into(), "status".into(), "server".into()]) else {
        return false;
    };
    status.code == 0 && status.stdout.contains("status: running")
}

pub fn start_server<H: HerdrHost>(host: &mut H, timeout: Duration) -> Result<(), String> {
    host.spawn_server()?;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if server_running(host) {
            return Ok(());
        }
        host.sleep(Duration::from_millis(200));
    }
    Err(format!("herdr server did not start within {}s", timeout.as_secs()))
}

pub fn open_workspace<H: HerdrHost>(
    host: &mut H,
    argv: &[String],
    cwd: &Path,
) -> Result<String, String> {
    let create = host.run(&[
        "herdr".into(),
        "workspace".into(),
        "create".into(),
        "--cwd".into(),
        cwd.to_string_lossy().into_owned(),
        "--label".into(),
        "crossweave".into(),
        "--focus".into(),
    ])?;
    if create.code != 0 {
        return Err(format!(
            "herdr workspace create failed ({}): {}",
            create.code,
            best_detail(&create.stdout, &create.stderr)
        ));
    }
    let pane_id = root_pane_id_from(&create.stdout)?;
    let mut cmd_words = Vec::with_capacity(1 + argv.len());
    cmd_words.push("cw".to_string());
    cmd_words.extend(argv.iter().cloned());
    let command = sh_join(&cmd_words);
    let run = host.run(&[
        "herdr".into(),
        "pane".into(),
        "run".into(),
        pane_id.clone(),
        command,
    ])?;
    if run.code != 0 {
        return Err(format!(
            "herdr pane run failed ({}): {}",
            run.code,
            best_detail(&run.stdout, &run.stderr)
        ));
    }
    Ok(pane_id)
}

pub fn cmd_herdr_with<H: HerdrHost, F: FnOnce() -> i32>(
    host: &mut H,
    args: &[String],
    herdr_env: Option<&str>,
    cwd: Option<&Path>,
    attach: F,
) -> i32 {
    if inside_herdr_value(herdr_env) {
        match open_in_new_pane(host, args, cwd) {
            Ok(pane_id) => {
                println!("cw herdr: opened in pane {pane_id}");
                return 0;
            }
            Err(exc) => {
                eprintln!("cw herdr: {exc}");
                return 1;
            }
        }
    }
    if !host.which_herdr() {
        eprintln!("cw herdr: herdr is not on PATH");
        return 1;
    }
    let argv: Vec<String> = if args.is_empty() {
        vec!["ui".into()]
    } else {
        args.to_vec()
    };
    let cwd_owned;
    let effective_cwd = match cwd {
        Some(c) => c,
        None => {
            cwd_owned = env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());
            &cwd_owned
        }
    };
    if !server_running(host) {
        if let Err(exc) = start_server(host, Duration::from_secs(10)) {
            eprintln!("cw herdr: {exc}");
            return 1;
        }
    }
    if let Err(exc) = open_workspace(host, &argv, effective_cwd) {
        eprintln!("cw herdr: {exc}");
        return 1;
    }
    eprintln!("cw herdr: opened a workspace; attaching herdr");
    attach()
}

pub fn cmd_herdr(args: &[String]) -> i32 {
    let mut host = RealHerdrHost;
    let herdr_env = env::var(HERDR_ENV).ok();
    cmd_herdr_with(&mut host, args, herdr_env.as_deref(), None, || {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let err = Command::new("herdr").exec();
            eprintln!("cw herdr: failed to exec herdr: {err}");
            1
        }
        #[cfg(not(unix))]
        {
            match Command::new("herdr").status() {
                Ok(s) => s.code().unwrap_or(1),
                Err(err) => {
                    eprintln!("cw herdr: failed to run herdr: {err}");
                    1
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeHerdr {
        on_path: bool,
        running: bool,
        split_rc: i32,
        split_stdout: String,
        create_rc: i32,
        create_stdout: String,
        calls: Vec<Vec<String>>,
        spawns: usize,
    }

    impl FakeHerdr {
        fn new() -> Self {
            Self {
                on_path: true,
                running: true,
                split_rc: 0,
                split_stdout: r#"{"result":{"pane":{"pane_id":"w1-2"}}}"#.into(),
                create_rc: 0,
                create_stdout: r#"{"result":{"workspace":{"workspace_id":"w9"},"root_pane":{"pane_id":"w9:p1"}}}"#.into(),
                calls: Vec::new(),
                spawns: 0,
            }
        }
    }

    impl HerdrHost for FakeHerdr {
        fn which_herdr(&self) -> bool {
            self.on_path
        }

        fn run(&mut self, argv: &[String]) -> Result<CmdResult, String> {
            self.calls.push(argv.to_vec());
            if argv.len() >= 3 && argv[0] == "herdr" && argv[1] == "status" && argv[2] == "server" {
                return Ok(CmdResult {
                    code: if self.running { 0 } else { 1 },
                    stdout: if self.running {
                        "status: running\n".into()
                    } else {
                        String::new()
                    },
                    stderr: String::new(),
                });
            }
            if argv.len() >= 3 && argv[0] == "herdr" && argv[1] == "pane" && argv[2] == "split" {
                return Ok(CmdResult {
                    code: self.split_rc,
                    stdout: self.split_stdout.clone(),
                    stderr: String::new(),
                });
            }
            if argv.len() >= 3
                && argv[0] == "herdr"
                && argv[1] == "workspace"
                && argv[2] == "create"
            {
                return Ok(CmdResult {
                    code: self.create_rc,
                    stdout: self.create_stdout.clone(),
                    stderr: String::new(),
                });
            }
            Ok(CmdResult {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }

        fn spawn_server(&mut self) -> Result<(), String> {
            self.spawns += 1;
            self.running = true;
            Ok(())
        }

        fn sleep(&self, _dur: Duration) {}
    }

    #[test]
    fn inside_herdr_and_quoting() {
        assert!(inside_herdr_value(Some("1")));
        assert!(!inside_herdr_value(Some("0")));
        assert!(!inside_herdr_value(None));

        let mut host = FakeHerdr::new();
        let rc = cmd_herdr_with(
            &mut host,
            &["show".into(), "kiro".into(), "a b;rm".into()],
            Some("1"),
            Some(Path::new("/tmp/w")),
            || 99,
        );
        assert_eq!(rc, 0);
        assert_eq!(host.calls[2][3], "w1-2");
        assert_eq!(host.calls[2][4], "cw show kiro 'a b;rm'");
    }

    #[test]
    fn outside_herdr_starts_server_creates_workspace_and_attaches() {
        let mut host = FakeHerdr::new();
        host.running = false;
        let mut attached = false;
        let rc = cmd_herdr_with(
            &mut host,
            &[],
            None,
            Some(Path::new("/tmp/proj")),
            || {
                attached = true;
                0
            },
        );
        assert_eq!(rc, 0);
        assert!(attached);
        assert_eq!(host.spawns, 1);
        assert!(host
            .calls
            .contains(&vec!["herdr".into(), "pane".into(), "run".into(), "w9:p1".into(), "cw ui".into()]));
    }
}
