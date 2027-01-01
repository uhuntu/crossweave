use std::env;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::Command;

use cw_core::common::plural_word;
use cw_core::common::spawnable;
use cw_core::common::StorePaths;
use cw_core::stores::{resolve_tool, session_handoff_details, zcode as store_zcode};
use cw_core::zcode::{which_on_path, zcode_cli_on_path};

pub const CHAT_TOOLS: &[&str] = &[
    "claude", "codex", "kimi", "step", "pi", "zcode", "agy", "mcode",
];

pub fn available(tool: &str) -> bool {
    if tool == "zcode" {
        return zcode_cli_on_path();
    }
    CHAT_TOOLS.contains(&tool) && which_on_path(tool).is_some()
}

pub fn turn_command(tool: &str, sid: &str, text: &str) -> Result<Vec<String>, &'static str> {
    match tool {
        "zcode" => Ok(vec![
            "zcode".into(),
            "--resume".into(),
            sid.into(),
            "-p".into(),
            text.into(),
        ]),
        "agy" => Ok(vec![
            "agy".into(),
            "--conversation".into(),
            sid.into(),
            "-p".into(),
            text.into(),
        ]),
        "mcode" => Ok(vec![
            // mcode exec --session <id> continues that session headlessly.
            // Verified 2026-12-09 against an idle session: the run own result
            // named the same session id, no new session directory appeared,
            // and the turn landed in that session transcript.
            "mcode".into(),
            "exec".into(),
            "--session".into(),
            sid.into(),
            text.into(),
        ]),
        "kimi" => Ok(vec![
            "kimi".into(),
            "-S".into(),
            sid.into(),
            "-p".into(),
            text.into(),
        ]),
        "codex" => Ok(vec![
            "codex".into(),
            "exec".into(),
            "resume".into(),
            "--skip-git-repo-check".into(),
            sid.into(),
            "--".into(),
            text.into(),
        ]),
        "claude" | "step" => Ok(vec![
            tool.into(),
            "--resume".into(),
            sid.into(),
            "-p".into(),
            "--".into(),
            text.into(),
        ]),
        "pi" => Ok(vec![
            "pi".into(),
            "--session".into(),
            sid.into(),
            "-p".into(),
            "--".into(),
            text.into(),
        ]),
        _ => Err("该工具暂不支持连续聊天"),
    }
}

pub fn run_chat_loop<R, W, E, F>(
    tool: &str,
    sid: &str,
    cwd: Option<&str>,
    mut reader: R,
    mut out: W,
    mut err: E,
    mut run_cmd: F,
) -> i32
where
    R: BufRead,
    W: Write,
    E: Write,
    F: FnMut(&[String], Option<&Path>) -> Result<i32, io::Error>,
{
    let display_dir = match cwd {
        Some(d) if !d.is_empty() => d.to_string(),
        _ => env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| ".".to_string()),
    };
    let _ = writeln!(out, "{tool} session: {sid}");
    let _ = writeln!(out, "Directory: {display_dir}");
    let _ = writeln!(
        out,
        "Type a message; /quit exits. Ctrl-D or Ctrl-C at the prompt also exits."
    );
    let _ = out.flush();

    let cwd_path = cwd.filter(|s| !s.is_empty()).map(Path::new);
    let mut line = String::new();
    loop {
        let _ = write!(out, "\nYou> ");
        let _ = out.flush();
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                let _ = writeln!(out);
                return 0;
            }
            Ok(_) => {}
            Err(_) => {
                let _ = writeln!(out);
                return 0;
            }
        }
        let text = line.trim();
        if text == "/quit" || text == "/exit" {
            return 0;
        }
        if text.is_empty() {
            continue;
        }
        let Ok(raw_cmd) = turn_command(tool, sid, text) else {
            return 1;
        };
        let argv = spawnable(&raw_cmd);
        match run_cmd(&argv, cwd_path) {
            Ok(0) => {}
            Ok(rc) => {
                let _ = writeln!(
                    err,
                    "cw chat: {tool} exited with status {rc}; enter another message to retry"
                );
            }
            Err(exc) => {
                let _ = writeln!(err, "cw chat: could not start {tool}: {exc}");
                return 1;
            }
        }
    }
}

pub fn cmd_chat(paths: &StorePaths, args: &[String]) -> i32 {
    if args.len() != 2 || !CHAT_TOOLS.contains(&args[0].as_str()) {
        eprintln!(
            "Usage: cw chat <{}> <session-id-or-prefix>",
            CHAT_TOOLS.join("|")
        );
        return 1;
    }
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        eprintln!("cw chat: needs an interactive terminal; use the tool’s non-interactive mode");
        return 1;
    }

    let tool = args[0].as_str();
    let hits = resolve_tool(paths, tool, &args[1]);
    if hits.len() != 1 {
        eprintln!(
            "cw chat: {} {} match; use a unique saved session ID",
            hits.len(),
            plural_word(hits.len(), "session", "sessions")
        );
        return 1;
    }
    if !available(tool) {
        eprintln!("cw chat: the {tool} terminal CLI is not on PATH");
        return 1;
    }
    let sid = &hits[0];
    let cwd = if tool == "zcode" {
        store_zcode::session_cwd(paths, sid)
    } else {
        match session_handoff_details(paths, tool, sid) {
            Some((c, _)) => c,
            None => {
                eprintln!("cw chat: session transcript unavailable");
                return 1;
            }
        }
    };
    if let Some(dir) = cwd.as_deref() {
        if !dir.is_empty() && !Path::new(dir).is_dir() {
            eprintln!("cw chat: session directory unavailable: {dir}");
            return 1;
        }
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let stderr = io::stderr();
    run_chat_loop(
        tool,
        sid,
        cwd.as_deref(),
        stdin.lock(),
        stdout.lock(),
        stderr.lock(),
        |argv, dir| {
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..]);
            if let Some(d) = dir {
                cmd.current_dir(d);
            }
            let status = cmd.status()?;
            Ok(status.code().unwrap_or(1))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn turn_command_matches_python() {
        assert_eq!(
            turn_command("zcode", "saved", "-hello").unwrap(),
            vec!["zcode", "--resume", "saved", "-p", "-hello"]
        );
        assert_eq!(
            turn_command("agy", "saved", "-hello").unwrap(),
            vec!["agy", "--conversation", "saved", "-p", "-hello"]
        );
        assert_eq!(
            turn_command("kimi", "saved", "-hello").unwrap(),
            vec!["kimi", "-S", "saved", "-p", "-hello"]
        );
        assert_eq!(
            turn_command("codex", "saved", "-hello").unwrap(),
            vec![
                "codex",
                "exec",
                "resume",
                "--skip-git-repo-check",
                "saved",
                "--",
                "-hello"
            ]
        );
        assert_eq!(
            turn_command("claude", "saved", "-hello").unwrap(),
            vec!["claude", "--resume", "saved", "-p", "--", "-hello"]
        );
        assert_eq!(
            turn_command("pi", "saved", "-hello").unwrap(),
            vec!["pi", "--session", "saved", "-p", "--", "-hello"]
        );
        assert!(turn_command("opencode", "saved", "hi").is_err());
    }

    #[test]
    fn chat_loop_handles_empty_quit_retry_and_eof() {
        let input = Cursor::new("\nhello\nfollow up\n/quit\n");
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut ran = Vec::new();
        let rc = run_chat_loop(
            "zcode",
            "sess_full",
            Some("/tmp"),
            input,
            &mut out,
            &mut err,
            |argv, dir| {
                ran.push((argv.to_vec(), dir.map(|p| p.to_path_buf())));
                if ran.len() == 1 {
                    Ok(2)
                } else {
                    Ok(0)
                }
            },
        );
        assert_eq!(rc, 0);
        assert_eq!(ran.len(), 2);
        assert!(String::from_utf8(err)
            .unwrap()
            .contains("exited with status 2; enter another message to retry"));
    }
}
