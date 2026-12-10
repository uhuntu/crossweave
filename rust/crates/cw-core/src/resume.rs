use std::env;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::cache::{listing_age_warning, read_list_cache};
use crate::common::{same_path, StorePaths, TOOLS};
use crate::machines::resume_remote;
use crate::stores::{agy, codex, resolve_tool, session_cwd};
use crate::zcode::{
    zcode_cli_on_path, zcode_remember_tui_missing, zcode_stderr_says_no_tui,
    zcode_tui_known_missing, zcode_workspace_link,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeAction {
    Done(i32),
    Exec(Vec<String>),
    DelegateToPython,
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn extract_cwd_override(args: &[String]) -> Result<(Vec<String>, Option<String>), String> {
    let mut out = Vec::with_capacity(args.len());
    let mut forced_cwd: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--cwd" {
            let Some(dir) = args.get(i + 1) else {
                return Err("cw resume: --cwd requires a directory argument".to_string());
            };
            if !Path::new(dir).is_dir() {
                return Err(format!("cw resume: --cwd '{dir}' is not a directory"));
            }
            forced_cwd = Some(dir.clone());
            i += 2;
        } else {
            out.push(a.clone());
            i += 1;
        }
    }
    Ok((out, forced_cwd))
}

fn zcode_next_instruction(extra: &[String]) -> Option<String> {
    if extra.is_empty() || extra.iter().any(|w| w.starts_with('-')) {
        return None;
    }
    let joined = extra.join(" ").trim().to_string();
    (!joined.is_empty()).then_some(joined)
}

fn zcode_resume_goes_desktop(paths: &StorePaths, extra: &[String]) -> bool {
    if !zcode_cli_on_path() {
        return true;
    }
    zcode_tui_known_missing(&paths.zcode_tui_memo) && zcode_next_instruction(extra).is_none()
}

fn zcode_tui_failure_hint(full_id: &str, rc: Option<i32>, remembered: bool, opening_desktop: bool) {
    let lead = if remembered {
        "cw resume: this zcode install has no TUI -- its @zcode/tui package is missing (remembered from an earlier attempt, so the TUI was not tried again)".to_string()
    } else {
        format!(
            "cw resume: the zcode TUI exited with status {} -- an install without @zcode/tui has no TUI",
            rc.unwrap_or(1)
        )
    };
    let instruction = format!(
        "Continue headlessly with `zcode --resume {full_id} -p \"<next instruction>\"` (through cw: `cw resume zcode {full_id} \"<next instruction>\"`)"
    );
    if opening_desktop {
        eprintln!(
            "{lead}. Opening the desktop app on the session's workspace -- its task list is the session picker. {instruction}."
        );
    } else {
        eprintln!("{lead}. {instruction}, or resume in the desktop app's task list.");
    }
}

fn zcode_open_desktop(paths: &StorePaths, full_id: &str) -> i32 {
    let dir = session_cwd(paths, "zcode", full_id).unwrap_or_default();
    let link = zcode_workspace_link(&dir);
    match Command::new("zcode").arg(&link).spawn() {
        Ok(_) => 0,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(windows)]
            {
                if Command::new("cmd")
                    .args(["/c", "start", "", &link])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .is_ok()
                {
                    return 0;
                }
            }
            eprintln!("cw: 'zcode' not found on PATH");
            127
        }
        Err(err) => {
            eprintln!("cw resume: could not run zcode: {err}");
            1
        }
    }
}

fn run_zcode_tui(argv: &[String]) -> (i32, String) {
    let tmp_path = env::temp_dir().join(format!("cw_zcode_err_{}.log", std::process::id()));
    let Ok(err_file) = File::options()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&tmp_path)
    else {
        return (1, String::new());
    };
    let err_stdio = match err_file.try_clone() {
        Ok(f) => Stdio::from(f),
        Err(_) => {
            let _ = std::fs::remove_file(&tmp_path);
            return (1, String::new());
        }
    };

    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .stderr(err_stdio)
        .status();

    let mut err_text = String::new();
    if let Ok(mut f) = File::open(&tmp_path) {
        let _ = f.seek(SeekFrom::Start(0));
        let mut buf = Vec::new();
        if f.read_to_end(&mut buf).is_ok() {
            err_text = String::from_utf8_lossy(&buf).into_owned();
        }
    }
    let _ = std::fs::remove_file(&tmp_path);

    match status {
        Ok(st) => {
            if !err_text.trim().is_empty() {
                if err_text.ends_with('\n') {
                    eprint!("{err_text}");
                } else {
                    eprintln!("{err_text}");
                }
                let _ = std::io::stderr().flush();
            }
            (st.code().unwrap_or(1), err_text)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("cw: 'zcode' not found on PATH");
            (127, String::new())
        }
        Err(err) => {
            eprintln!("cw: failed to execute 'zcode': {err}");
            (1, String::new())
        }
    }
}

pub fn cmd_resume(paths: &StorePaths, args: &[String]) -> ResumeAction {
    let (args, forced_cwd) = match extract_cwd_override(args) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("{msg}");
            return ResumeAction::Done(1);
        }
    };

    if let Some((first, rest)) = args.split_first() {
        if is_ascii_digits(first) {
            let n = match first.parse::<usize>() {
                Ok(n) => n,
                Err(_) => {
                    eprintln!("cw resume: invalid row number '{first}'");
                    return ResumeAction::Done(1);
                }
            };
            let cache = read_list_cache(&paths.list_cache_file);
            if cache.is_empty() {
                eprintln!("cw resume: no session list cached yet -- run `cw sessions` first");
                return ResumeAction::Done(1);
            }
            listing_age_warning(&paths.list_cache_file);
            if n < 1 || n > cache.len() {
                eprintln!(
                    "cw resume: {n} is out of range (last listing had {} rows)",
                    cache.len()
                );
                return ResumeAction::Done(1);
            }
            let entry = &cache[n - 1];
            if !TOOLS.contains(&entry.tool.as_str()) {
                eprintln!(
                    "cw: {} is no longer supported -- run `cw sessions` to refresh",
                    entry.tool
                );
                return ResumeAction::Done(1);
            }
            if let Some(first_extra) = rest.first() {
                if matches!(first_extra.as_str(), "codebuddy" | "workbuddy") {
                    eprintln!("cw: {first_extra} is no longer supported");
                    return ResumeAction::Done(1);
                }
            }
            if let Some(ref machine) = entry.machine {
                let rc = resume_remote(
                    machine,
                    entry.ssh.as_deref(),
                    &entry.tool,
                    &entry.id,
                    rest,
                    forced_cwd.as_deref(),
                );
                return ResumeAction::Done(rc);
            }
            if entry.extra_home.is_some() {
                return ResumeAction::DelegateToPython;
            }
            let mut forwarded_extra = rest;
            if let Some(first_extra) = rest.first() {
                if TOOLS.contains(&first_extra.as_str()) {
                    if first_extra != &entry.tool {
                        // Cross-tool handoff delegates cleanly to Python
                        return ResumeAction::DelegateToPython;
                    }
                    forwarded_extra = &rest[1..];
                }
            }
            return resume_tool_session(
                paths,
                &entry.tool,
                Some(&entry.id),
                forwarded_extra,
                forced_cwd.as_deref(),
            );
        }
    }

    let Some((tool, rest)) = args.split_first() else {
        eprintln!(
            "Usage: cw resume <{}|N> [session-id-or-prefix] [--cwd <dir>]",
            TOOLS.join("|")
        );
        return ResumeAction::Done(1);
    };
    if !TOOLS.contains(&tool.as_str()) {
        eprintln!(
            "Usage: cw resume <{}|N> [session-id-or-prefix] [--cwd <dir>]",
            TOOLS.join("|")
        );
        return ResumeAction::Done(1);
    }

    if rest.is_empty() {
        return resume_tool_picker(paths, tool);
    }

    let prefix = &rest[0];
    let extra = &rest[1..];
    resume_tool_session(paths, tool, Some(prefix), extra, forced_cwd.as_deref())
}

fn resume_tool_picker(paths: &StorePaths, tool: &str) -> ResumeAction {
    match tool {
        "claude" => ResumeAction::Exec(vec!["claude".into(), "--resume".into()]),
        "codex" => ResumeAction::Exec(vec!["codex".into(), "resume".into()]),
        "kimi" => ResumeAction::Exec(vec!["kimi".into(), "-S".into()]),
        "pi" => ResumeAction::Exec(vec!["pi".into(), "--resume".into()]),
        "opencode" => ResumeAction::Exec(vec!["opencode".into()]),
        "agy" => ResumeAction::Exec(vec!["agy".into()]),
        "kiro" => ResumeAction::Exec(vec![
            "kiro-cli".into(),
            "chat".into(),
            "--resume-picker".into(),
        ]),
        "step" => ResumeAction::Exec(vec!["step".into(), "--resume".into()]),
        "mcode" => ResumeAction::Exec(vec!["mcode".into(), "--session".into()]),
        "zcode" => {
            if zcode_cli_on_path() {
                if zcode_tui_known_missing(&paths.zcode_tui_memo) {
                    eprintln!(
                        "cw resume: this zcode install has no TUI -- run `cw sessions --tool zcode`, pick a row, and continue it headlessly with `cw resume <N> \"<next instruction>\"`; the desktop app's task list is the interactive route"
                    );
                    return ResumeAction::Done(1);
                }
                ResumeAction::Exec(vec!["zcode".into()])
            } else {
                eprintln!(
                    "cw resume: the zcode CLI is not on PATH (the desktop app alone cannot pick a session) -- open the app and use its task list, or run `cw sessions --tool zcode` for ids"
                );
                ResumeAction::Done(0)
            }
        }
        _ => ResumeAction::Done(1),
    }
}

pub fn resume_tool_session(
    paths: &StorePaths,
    tool: &str,
    prefix_opt: Option<&str>,
    extra: &[String],
    forced_cwd: Option<&str>,
) -> ResumeAction {
    let Some(prefix) = prefix_opt else {
        return resume_tool_picker(paths, tool);
    };

    let matches = resolve_tool(paths, tool, prefix);
    let full_id = if matches.len() == 1 {
        matches[0].clone()
    } else if matches.is_empty() {
        prefix.to_string()
    } else {
        eprintln!("cw resume: ambiguous id '{prefix}', matches:");
        for m in matches {
            eprintln!("  {m}");
        }
        return ResumeAction::Done(1);
    };

    let rec = crate::stores::find_record(paths, tool, &full_id);
    if rec.as_ref().is_some_and(|r| r.extra_home.is_some()) {
        return ResumeAction::DelegateToPython;
    }

    let here = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    if let Some(forced) = forced_cwd {
        if !Path::new(forced).is_dir() {
            eprintln!("cw resume: --cwd '{forced}' is not a directory");
            return ResumeAction::Done(1);
        }
        let real_cwd = session_cwd(paths, tool, &full_id);
        if real_cwd
            .as_deref()
            .is_some_and(|rc| same_path(Some(rc), Some(forced)))
        {
            if !same_path(Some(forced), Some(&here)) {
                let _ = env::set_current_dir(forced);
            }
        } else {
            return ResumeAction::DelegateToPython;
        }
    } else if let Some(target_cwd) = session_cwd(paths, tool, &full_id) {
        if Path::new(&target_cwd).is_dir() && !same_path(Some(&target_cwd), Some(&here)) {
            let goes_desktop = tool == "zcode" && zcode_resume_goes_desktop(paths, extra);
            if !goes_desktop {
                eprintln!(
                    "cw resume: this {tool} session was created in {target_cwd}, switching there first"
                );
                let _ = env::set_current_dir(&target_cwd);
            }
        }
    }

    match tool {
        "claude" => {
            let mut cmd = vec!["claude".into(), "--resume".into(), full_id];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
        "codex" => {
            let path = rec
                .and_then(|r| r.path)
                .or_else(|| codex::rollout_path(paths, &full_id));
            if let Some(ref p) = path {
                if codex::is_subagent(p) {
                    let parent = codex::parent_thread_id(p, &full_id);
                    if let Some(par) = parent {
                        eprintln!(
                            "cw resume: this Codex session is a subagent; resume its parent first with `cw resume codex {par}`"
                        );
                    } else {
                        eprintln!(
                            "cw resume: this Codex session is a subagent; resume its parent first"
                        );
                    }
                    return ResumeAction::Done(1);
                }
            }
            let mut cmd = vec!["codex".into(), "resume".into(), full_id];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
        "step" => {
            let mut cmd = vec!["step".into(), "--resume".into(), full_id];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
        "pi" => {
            let mut cmd = vec!["pi".into(), "--session".into(), full_id];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
        "opencode" => {
            let mut cmd = vec!["opencode".into(), "--session".into(), full_id];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
        "agy" => {
            if !agy::is_cli_session(paths, &full_id) {
                return ResumeAction::DelegateToPython;
            }
            let mut cmd = vec!["agy".into(), "--conversation".into(), full_id];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
        "kiro" => {
            let mut cmd = vec![
                "kiro-cli".into(),
                "chat".into(),
                "--resume-id".into(),
                full_id,
            ];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
        "mcode" => {
            // "mcode --session <id>" reopens that session in the TUI; words
            // after the id ride along as mcode's own positional prompt.
            let mut cmd = vec!["mcode".into(), "--session".into(), full_id];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
        "zcode" => {
            if zcode_cli_on_path() {
                if let Some(instruction) = zcode_next_instruction(extra) {
                    eprintln!(
                        "cw resume: continuing this zcode session headlessly with your instruction"
                    );
                    let status = Command::new("zcode")
                        .args(["--resume", &full_id, "-p", &instruction])
                        .status();
                    return match status {
                        Ok(st) => ResumeAction::Done(st.code().unwrap_or(1)),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            eprintln!("cw: 'zcode' not found on PATH");
                            ResumeAction::Done(127)
                        }
                        Err(e) => {
                            eprintln!("cw: failed to execute 'zcode': {e}");
                            ResumeAction::Done(1)
                        }
                    };
                }
                if zcode_tui_known_missing(&paths.zcode_tui_memo) {
                    zcode_tui_failure_hint(&full_id, None, true, true);
                    return ResumeAction::Done(zcode_open_desktop(paths, &full_id));
                }
                let mut argv = vec!["zcode".into(), "--resume".into(), full_id.clone()];
                argv.extend(extra.iter().cloned());
                let (rc, err) = run_zcode_tui(&argv);
                if zcode_stderr_says_no_tui(&err) {
                    zcode_remember_tui_missing(&paths.zcode_tui_memo);
                    zcode_tui_failure_hint(&full_id, None, true, true);
                    return ResumeAction::Done(zcode_open_desktop(paths, &full_id));
                }
                if rc != 0 {
                    zcode_tui_failure_hint(&full_id, Some(rc), false, false);
                    return ResumeAction::Done(rc);
                }
                return ResumeAction::Done(0);
            }
            eprintln!("cw resume: the zcode CLI is not on PATH -- opening the desktop app on the session's workspace");
            eprintln!("cw resume: the desktop app has no command that opens one conversation -- pick the session in its task list");
            ResumeAction::Done(zcode_open_desktop(paths, &full_id))
        }
        _ => {
            let mut cmd = vec!["kimi".into(), "-S".into(), full_id];
            cmd.extend(extra.iter().cloned());
            ResumeAction::Exec(cmd)
        }
    }
}
