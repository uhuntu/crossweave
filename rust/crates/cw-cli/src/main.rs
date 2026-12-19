use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use cw_core::alias::cmd_alias;
use cw_core::ask::cmd_ask;
use cw_core::autoexport;
use cw_core::cache::read_list_cache;
use cw_core::chat::cmd_chat;
use cw_core::color::ColorConfig;
use cw_core::common::{now_epoch_secs, same_path, StorePaths};
use cw_core::delete::cmd_delete;
use cw_core::doctor::cmd_doctor;
use cw_core::exporter::cmd_export;
use cw_core::herdr::cmd_herdr;
use cw_core::list::{default_list_limit, parse_list_args, run_list};
use cw_core::llmwiki;
use cw_core::machines::cmd_machines;
use cw_core::mcp_server::cmd_mcp;
use cw_core::model::ResolvedRow;
use cw_core::note::{self, cmd_context, cmd_note, CONTEXT_LIMIT};
use cw_core::rename::cmd_rename;
use cw_core::render::py_repr;
use cw_core::resume::{cmd_resume, ResumeAction};
use cw_core::search::cmd_search;
use cw_core::show::cmd_show;
use cw_core::stats::cmd_stats;
use cw_core::stores::{resolve_any_id, without_inherited_mark};
use cw_core::tray::cmd_tray;
use cw_core::ui::cmd_ui;
use cw_core::update::cmd_update;
use cw_core::web::cmd_web;
use cw_core::wiki::cmd_wiki;
use cw_core::{cli, VERSION};

const TOPIC_HINT_MIN: usize = 3;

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

    if argv.first().map(String::as_str) == Some(autoexport::INTERNAL_CMD)
        && env::var_os(autoexport::CHILD_ENV).is_some_and(|v| !v.is_empty())
    {
        return ExitCode::from(autoexport::run(&paths) as u8);
    }

    if argv.is_empty() {
        let limit = default_list_limit();
        let list_argv = vec!["--limit".to_string(), limit];
        return handle_list(&paths, &list_argv);
    }

    let (first, rest) = (&argv[0], &argv[1..]);

    match first.as_str() {
        "herdr" => return ExitCode::from(cmd_herdr(rest) as u8),
        "chat" => return ExitCode::from(cmd_chat(&paths, rest) as u8),
        "update" => return ExitCode::from(cmd_update(rest) as u8),
        "sessions" => return handle_list(&paths, rest),
        "--home" => {
            let mut full = vec!["--limit".to_string(), default_list_limit()];
            full.extend(argv.iter().cloned());
            return handle_list(&paths, &full);
        }
        "full" => {
            let mut full = vec!["--limit".to_string(), "all".to_string()];
            full.extend(rest.iter().cloned());
            return handle_list(&paths, &full);
        }
        "search" => return ExitCode::from(cmd_search(&paths, rest) as u8),
        "show" => return ExitCode::from(cmd_show(&paths, rest) as u8),
        "export" => return ExitCode::from(cmd_export(&paths, rest) as u8),
        "stats" => return ExitCode::from(cmd_stats(&paths, rest) as u8),
        "doctor" if rest == ["--mail"] => return mail_backend(argv),
        "doctor" => return ExitCode::from(cmd_doctor(&paths, rest) as u8),
        "delete" => return ExitCode::from(cmd_delete(&paths, rest) as u8),
        "rename" => return ExitCode::from(cmd_rename(&paths, rest) as u8),
        "alias" => return ExitCode::from(cmd_alias(&paths, rest) as u8),
        "machines" => return ExitCode::from(cmd_machines(&paths, rest) as u8),
        "note" => return ExitCode::from(cmd_note(&paths, rest) as u8),
        "context" => return ExitCode::from(cmd_context(&paths, rest) as u8),
        "wiki" => return ExitCode::from(cmd_wiki(&paths, rest) as u8),
        "ask" => return ExitCode::from(cmd_ask(&paths, rest) as u8),
        "ui" => return ExitCode::from(cmd_ui(&paths, rest) as u8),
        "web" => return ExitCode::from(cmd_web(&paths, rest) as u8),
        "gui" => {
            let mut gargs = Vec::with_capacity(1 + rest.len());
            gargs.push("--app".to_string());
            gargs.extend(rest.iter().cloned());
            return ExitCode::from(cmd_web(&paths, &gargs) as u8);
        }
        "tray" => return ExitCode::from(cmd_tray(&paths, rest) as u8),
        "mail"
            if matches!(
                rest.first().map(String::as_str),
                Some("index" | "add" | "serve" | "related" | "locate" | "extract")
            ) =>
        {
            return mail_backend(argv)
        }
        "mail" => return ExitCode::from(cw_core::mail::cmd(rest)),
        // The mail tools exist only in the Python MCP server.
        "mcp" if rest.iter().any(|a| a == "--mail") => return mail_backend(argv),
        "mcp" => return ExitCode::from(cmd_mcp(&paths, rest) as u8),
        "resume" => match cmd_resume(&paths, rest) {
            ResumeAction::Done(rc) => return ExitCode::from(rc as u8),
            ResumeAction::Exec(cmd) => return exec_or_die(&cmd),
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

    let (cleaned, no_context) = cli::strip_no_context(rest);
    let mut cmd = match cli::build_command(first, &cleaned) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("cw: {err}");
            return ExitCode::from(1);
        }
    };

    let cw_context_env = env::var("CW_CONTEXT").ok();
    if !no_context && cli::wants_context(first, &cleaned, cw_context_env.as_deref()) {
        cmd = attach_context(&paths, first, cmd);
    }
    if cli::starts_session(first, &cleaned) {
        steer_hint(&paths, cw_context_env.as_deref());
        autoexport::maybe_start(&paths);
    }
    exec_or_die(&cmd)
}

fn attach_context(paths: &StorePaths, tool: &str, cmd: Vec<String>) -> Vec<String> {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let got = note::project_context(paths, &cwd, CONTEXT_LIMIT);
    let wiki = llmwiki::project_wiki_context(paths, &cwd, None, None, false);
    if got.is_none() && wiki.is_none() {
        return cmd;
    }
    let mut what: Vec<String> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    if let Some((project, count, text)) = got {
        let plural = if count != 1 { "s" } else { "" };
        what.push(format!("{count} note{plural} from {project}"));
        texts.push(text);
    }
    if let Some((count, text)) = wiki {
        let plural = if count != 1 { "s" } else { "" };
        what.push(format!("{count} LLM Wiki page{plural}"));
        texts.push(text);
    }
    eprintln!(
        "cw: {} attached as background (--no-context skips, CW_CONTEXT=off for good)",
        what.join(" and ")
    );

    let joined = texts.join("\n");
    let context_args: Vec<String> = match tool {
        "claude" | "step" | "pi" => vec!["--append-system-prompt".to_string(), joined],
        "codex" => vec![
            "-c".to_string(),
            format!(
                "developer_instructions={}",
                cw_core::note::py_json_str(&joined)
            ),
        ],
        _ => Vec::new(),
    };
    let mut out = Vec::with_capacity(cmd.len() + context_args.len());
    if let Some((head, tail)) = cmd.split_first() {
        out.push(head.clone());
        out.extend(context_args);
        out.extend(tail.iter().cloned());
    }
    out
}

fn steer_hint(paths: &StorePaths, cw_context_env: Option<&str>) {
    if let Some(raw) = cw_context_env {
        let low = raw.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "0" | "off" | "no" | "false") {
            return;
        }
    }
    let here = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut printed = 0usize;
    for (idx, entry) in read_list_cache(&paths.list_cache_file).iter().enumerate() {
        let n = idx + 1;
        let members_len = entry.topic_members.as_ref().map(|m| m.len()).unwrap_or(0);
        if entry.machine.is_some() || entry.cwd.is_none() || members_len < TOPIC_HINT_MIN {
            continue;
        }
        if !same_path(entry.cwd.as_deref(), Some(&here)) {
            continue;
        }
        if printed >= 2 {
            break;
        }
        printed += 1;
        let name = without_inherited_mark(entry.title.as_deref().unwrap_or(""));
        let when = entry
            .when
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|w| format!(", newest {w}"))
            .unwrap_or_default();
        let short = ResolvedRow::short_id_for(&entry.id);
        eprintln!(
            "cw: {members_len} sessions here continue {}{when} -- continue: `cw resume {} {short}`; distill: `cw note {n}`",
            py_repr(name),
            entry.tool
        );
    }
}

fn handle_list(paths: &StorePaths, list_argv: &[String]) -> ExitCode {
    let parsed = match parse_list_args(list_argv) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(1);
        }
    };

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

    autoexport::maybe_start(paths);
    ExitCode::SUCCESS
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

fn mail_backend(argv: &[String]) -> ExitCode {
    let home = cw_core::common::resolve_home_dir();
    let repo = env::var_os("CW_PY_REPO")
        .map(PathBuf::from)
        .or_else(|| {
            env::current_exe()
                .ok()?
                .ancestors()
                .find(|p| p.join("src/crossweave/mail.py").is_file())
                .map(Path::to_path_buf)
        })
        .or_else(|| {
            [
                home.join(".local/share/crossweave-mail"),
                home.join(".local/share/crossweave"),
            ]
            .into_iter()
            .find(|p| p.join("src/crossweave/mail.py").is_file())
        });
    let Some(repo) = repo else {
        eprintln!("Set CW_PY_REPO to a Crossweave checkout with Thunderbird support.");
        return ExitCode::FAILURE;
    };
    let py = repo.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    });
    let mut cmd = vec![
        env::var("CW_PY_BIN").unwrap_or_else(|_| {
            if py.is_file() {
                py.to_string_lossy().into_owned()
            } else {
                python_bin()
            }
        }),
        repo.join("bin/cw").to_string_lossy().into_owned(),
    ];
    cmd.extend_from_slice(argv);
    exec_or_die(&cmd)
}
