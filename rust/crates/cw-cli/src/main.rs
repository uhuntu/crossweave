use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use cw_core::alias::cmd_alias;
use cw_core::ask::cmd_ask;
use cw_core::color::ColorConfig;
use cw_core::common::{now_epoch_secs, read_json, StorePaths};
use cw_core::delete::cmd_delete;
use cw_core::doctor::cmd_doctor;
use cw_core::list::{default_list_limit, parse_list_args, run_list};
use cw_core::note::{cmd_context, cmd_note};
use cw_core::rename::cmd_rename;
use cw_core::resume::{cmd_resume, ResumeAction};
use cw_core::search::cmd_search;
use cw_core::show::cmd_show;
use cw_core::stats::cmd_stats;
use cw_core::stores::resolve_any_id;
use cw_core::wiki::cmd_wiki;
use cw_core::{cli, VERSION};

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn contains_id_char(s: &str) -> bool {
    s.chars()
        .any(|c| c.is_ascii_digit() || c == '_' || c == '-')
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let argv = if args.len() > 1 { &args[1..] } else { &[] };

    if let Some(first) = argv.first().map(String::as_str) {
        if first == "-v" || first == "--version" {
            println!("crossweave {VERSION}");
            return ExitCode::SUCCESS;
        }
        if first == "-h" || first == "--help" {
            let prog = args
                .first()
                .and_then(|p| Path::new(p).file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("");
            println!("{}", cli::usage(prog));
            return ExitCode::SUCCESS;
        }
    }

    let paths = StorePaths::from_env();

    if argv.is_empty() {
        let limit = default_list_limit();
        let list_argv = vec!["--limit".to_string(), limit];
        return handle_list(&paths, &list_argv, argv);
    }

    let (first, rest) = (&argv[0], &argv[1..]);

    match first.as_str() {
        "sessions" => return handle_list(&paths, rest, argv),
        "--home" => {
            let mut full = vec!["--limit".to_string(), default_list_limit()];
            full.extend(argv.iter().cloned());
            return handle_list(&paths, &full, argv);
        }
        "full" => {
            let mut full = vec!["--limit".to_string(), "all".to_string()];
            full.extend(rest.iter().cloned());
            return handle_list(&paths, &full, argv);
        }
        "search" => return ExitCode::from(cmd_search(&paths, rest) as u8),
        "show" => return ExitCode::from(cmd_show(&paths, rest) as u8),
        "stats" => return ExitCode::from(cmd_stats(&paths, rest) as u8),
        "doctor" => return ExitCode::from(cmd_doctor(&paths, rest) as u8),
        "delete" => return ExitCode::from(cmd_delete(&paths, rest) as u8),
        "rename" => return ExitCode::from(cmd_rename(&paths, rest) as u8),
        "alias" => return ExitCode::from(cmd_alias(&paths, rest) as u8),
        "note" => return ExitCode::from(cmd_note(&paths, rest) as u8),
        "context" => return ExitCode::from(cmd_context(&paths, rest) as u8),
        "wiki" => return ExitCode::from(cmd_wiki(&paths, rest) as u8),
        "ask" => return ExitCode::from(cmd_ask(&paths, rest) as u8),
        "resume" => match cmd_resume(&paths, rest) {
            ResumeAction::Done(rc) => return ExitCode::from(rc as u8),
            ResumeAction::Exec(cmd) => return exec_or_die(&cmd),
            ResumeAction::DelegateToPython => return delegate_to_python(argv),
        },
        _ => {}
    }

    if is_ascii_digits(first) {
        if let Some(sub) = rest.first().map(String::as_str) {
            if sub == "delete" {
                let mut dargs = vec![first.clone()];
                dargs.extend(rest[1..].iter().cloned());
                return ExitCode::from(cmd_delete(&paths, &dargs) as u8);
            }
            if sub == "rename" {
                let mut rargs = vec![first.clone()];
                rargs.extend(rest[1..].iter().cloned());
                return ExitCode::from(cmd_rename(&paths, &rargs) as u8);
            }
            if sub == "note" {
                let mut nargs = vec![first.clone()];
                nargs.extend(rest[1..].iter().cloned());
                return ExitCode::from(cmd_note(&paths, &nargs) as u8);
            }
        }
        match cmd_resume(&paths, argv) {
            ResumeAction::Done(rc) => return ExitCode::from(rc as u8),
            ResumeAction::Exec(cmd) => return exec_or_die(&cmd),
            ResumeAction::DelegateToPython => return delegate_to_python(argv),
        }
    }

    if cli::SUBCOMMANDS.contains(&first.as_str()) {
        return delegate_to_python(argv);
    }

    if !cli::is_tool(first) && contains_id_char(first) {
        let hits = resolve_any_id(&paths, first);
        if hits.len() == 1 {
            let mut rargs = vec![hits[0].0.clone(), hits[0].1.clone()];
            rargs.extend(rest.iter().cloned());
            match cmd_resume(&paths, &rargs) {
                ResumeAction::Done(rc) => return ExitCode::from(rc as u8),
                ResumeAction::Exec(cmd) => return exec_or_die(&cmd),
                ResumeAction::DelegateToPython => return delegate_to_python(argv),
            }
        }
        if hits.len() > 1 {
            eprintln!(
                "cw: ambiguous id '{first}' -- {} sessions start with it:",
                hits.len()
            );
            for (t, sid) in hits.iter().take(10) {
                eprintln!("  {t} {sid}");
            }
            if hits.len() > 10 {
                eprintln!(
                    "  ... and {} more; narrow it with `cw resume <tool> {first}`",
                    hits.len() - 10
                );
            }
            return ExitCode::from(1);
        }
    }

    if cli::is_tool(first) {
        let (cleaned, no_context) = cli::strip_no_context(rest);
        let cw_context_env = env::var("CW_CONTEXT").ok();
        let needs_context =
            !no_context && cli::wants_context(first, &cleaned, cw_context_env.as_deref());
        let starts_session = cli::starts_session(first, &cleaned);
        let force_native = env::var("CW_RUST_EXEC")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);

        if force_native || (!needs_context && !starts_session) {
            match cli::build_command(first, &cleaned) {
                Ok(cmd) => return exec_or_die(&cmd),
                Err(err) => {
                    eprintln!("cw: {err}");
                    return ExitCode::from(1);
                }
            }
        }
        return delegate_to_python(argv);
    }

    // Unknown tool / non-matching id-like arg: mirror Python's build_command UsageError.
    match cli::build_command(first, rest) {
        Ok(cmd) => exec_or_die(&cmd),
        Err(err) => {
            eprintln!("cw: {err}");
            ExitCode::from(1)
        }
    }
}

fn handle_list(paths: &StorePaths, list_argv: &[String], orig_argv: &[String]) -> ExitCode {
    let parsed = match parse_list_args(list_argv) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(1);
        }
    };
    if parsed.with_machines || paths.machines_dir.is_dir() {
        return delegate_to_python(orig_argv);
    }

    let color = ColorConfig::from_env();
    let now = now_epoch_secs();
    let mut stdout = std::io::stdout().lock();
    if let Err(err) = run_list(&mut stdout, paths, &parsed, color, now) {
        if err.kind() != std::io::ErrorKind::BrokenPipe {
            eprintln!("cw: {err}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }
    let _ = stdout.flush();

    maybe_trigger_autoexport(paths, now);
    ExitCode::SUCCESS
}

fn env_is_off(name: &str) -> bool {
    env::var(name)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "no" | "false"
            )
        })
        .unwrap_or(false)
}

fn should_trigger_autoexport(paths: &StorePaths, now: f64) -> bool {
    if env::var_os("CW_AUTO_CHILD").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    if env_is_off("CW_AUTO") {
        return false;
    }
    let has_wiki = !env_is_off("CW_LLM_WIKI_EXPORT")
        && env::var_os("CW_LLM_WIKI")
            .filter(|v| !v.is_empty())
            .is_some_and(|p| Path::new(&p).is_dir());
    if paths.vault_dir.is_none() && !has_wiki {
        return false;
    }

    // If CW_AUTO has a custom span (not empty / default), let Python parse it cleanly.
    if let Ok(raw) = env::var("CW_AUTO") {
        let t = raw.trim().to_ascii_lowercase();
        if !t.is_empty() && t != "1d" {
            return true;
        }
    }

    let Some(state_dir) = paths.handoff_dir.parent() else {
        return false;
    };
    let daily_path = state_dir.join("daily.json");
    let Some(val) = read_json(&daily_path) else {
        return true;
    };
    let Some(mine) = val.get("daily").and_then(|v| v.as_object()) else {
        return true;
    };
    let failed = mine.get("result").and_then(|v| v.as_str()) == Some("failed");
    let notified = mine
        .get("notified")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if failed && !notified {
        return true;
    }
    let started = mine.get("started").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let finished = mine.get("finished").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if started > finished && now - started < 3600.0 {
        return false;
    }
    let wait = if failed { 3600.0 } else { 86400.0 };
    now - started >= wait
}

fn maybe_trigger_autoexport(paths: &StorePaths, now: f64) -> bool {
    if !should_trigger_autoexport(paths, now) {
        return false;
    }
    let py = python_bin();
    configure_pythonpath();
    let _ = Command::new(py)
        .args([
            "-c",
            "from crossweave import autoexport; autoexport.maybe_start()",
        ])
        .status();
    true
}

fn exec_or_die(cmd: &[String]) -> ExitCode {
    if cmd.is_empty() {
        return ExitCode::from(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = Command::new(&cmd[0]).args(&cmd[1..]).exec();
        if err.kind() == std::io::ErrorKind::NotFound {
            eprintln!("cw: '{}' not found on PATH", cmd[0]);
            return ExitCode::from(127);
        }
        eprintln!("cw: failed to execute '{}': {err}", cmd[0]);
        ExitCode::from(1)
    }
    #[cfg(not(unix))]
    {
        match Command::new(&cmd[0]).args(&cmd[1..]).status() {
            Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("cw: '{}' not found on PATH", cmd[0]);
                ExitCode::from(127)
            }
            Err(err) => {
                eprintln!("cw: failed to execute '{}': {err}", cmd[0]);
                ExitCode::from(1)
            }
        }
    }
}

fn find_python_repo() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("CW_PY_REPO") {
        let p = PathBuf::from(explicit);
        if p.join("src").join("crossweave").is_dir() {
            return Some(p);
        }
    }

    if let Ok(exe) = env::current_exe() {
        let resolved = exe.canonicalize().unwrap_or(exe);
        for ancestor in resolved.ancestors() {
            if ancestor.join("src").join("crossweave").is_dir() {
                return Some(ancestor.to_path_buf());
            }
        }
    }

    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors() {
            if ancestor.join("src").join("crossweave").is_dir() {
                return Some(ancestor.to_path_buf());
            }
        }
    }

    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        let shared = home.join(".local").join("share").join("crossweave");
        if shared.join("src").join("crossweave").is_dir() {
            return Some(shared);
        }
    }

    None
}

fn python_bin() -> String {
    env::var("CW_PY_BIN").unwrap_or_else(|_| {
        if cfg!(windows) {
            "python".to_string()
        } else {
            "python3".to_string()
        }
    })
}

fn configure_pythonpath() {
    if let Some(repo) = find_python_repo() {
        let src = repo.join("src");
        if src.is_dir() {
            let existing = env::var_os("PYTHONPATH");
            let mut paths = vec![src];
            if let Some(ex) = existing {
                paths.extend(env::split_paths(&ex));
            }
            if let Ok(joined) = env::join_paths(paths) {
                env::set_var("PYTHONPATH", joined);
            }
        }
    }
}

fn delegate_to_python(argv: &[String]) -> ExitCode {
    let py = python_bin();

    if let Some(repo) = find_python_repo() {
        let shim = repo.join("bin").join("cw");
        if shim.is_file() {
            let mut cmd = vec![py, shim.to_string_lossy().into_owned()];
            cmd.extend(argv.iter().cloned());
            return exec_or_die(&cmd);
        }
        configure_pythonpath();
    }

    let mut cmd = vec![
        py,
        "-c".to_string(),
        "from crossweave.cli import main; main()".to_string(),
    ];
    cmd.extend(argv.iter().cloned());
    exec_or_die(&cmd)
}
