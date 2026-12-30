use std::env;
use std::io::Write;
#[cfg(feature = "vault")]
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use cw_core::alias::cmd_alias;
#[cfg(feature = "vault")]
use cw_core::ask::cmd_ask;
#[cfg(feature = "vault")]
use cw_core::autoexport;
use cw_core::cache::read_list_cache;
#[cfg(feature = "web")]
use cw_core::chat::cmd_chat;
use cw_core::color::ColorConfig;
use cw_core::common::{now_epoch_secs, same_path, StorePaths};
use cw_core::delete::cmd_delete;
use cw_core::doctor::cmd_doctor;
#[cfg(feature = "vault")]
use cw_core::exporter::cmd_export;
use cw_core::herdr::cmd_herdr;
use cw_core::list::{default_list_limit, parse_list_args, run_list};
#[cfg(feature = "vault")]
use cw_core::llmwiki;
#[cfg(feature = "machines")]
use cw_core::machines::cmd_machines;
#[cfg(feature = "web")]
use cw_core::mcp_server::cmd_mcp;
use cw_core::model::ResolvedRow;
#[cfg(feature = "vault")]
use cw_core::note::{self, cmd_context, cmd_note, CONTEXT_LIMIT};
use cw_core::rename::cmd_rename;
use cw_core::render::py_repr;
use cw_core::resume::{cmd_resume, ResumeAction};
use cw_core::search::cmd_search;
use cw_core::show::cmd_show;
use cw_core::stats::cmd_stats;
use cw_core::stores::{resolve_any_id, without_inherited_mark};
#[cfg(feature = "web")]
use cw_core::tray::cmd_tray;
use cw_core::ui::cmd_ui;
use cw_core::update::cmd_update;
#[cfg(feature = "web")]
use cw_core::web::cmd_web;
#[cfg(feature = "vault")]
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

/// `println!` panics when stdout is a pipe the reader closed (`cw stats | head`).
/// Treat that as the reader being done, the way the listing already does: exit 0
/// quietly. Other panics, and other stdout errors such as a full disk, still report.
fn exit_quietly_on_closed_stdout() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("");
        if is_closed_stdout_panic(msg) {
            std::process::exit(0);
        }
        default(info);
    }));
}

fn is_closed_stdout_panic(msg: &str) -> bool {
    // EPIPE on Unix; ERROR_BROKEN_PIPE (109) and ERROR_NO_DATA (232) on Windows.
    msg.starts_with("failed printing to stdout")
        && ["(os error 32)", "(os error 109)", "(os error 232)"]
            .iter()
            .any(|code| msg.ends_with(code))
}

#[allow(dead_code)]
fn missing_extension(cmd: &str, feature: &str) -> ExitCode {
    eprintln!(
        "cw: `{cmd}` requires the '{feature}' extension; this binary was built without it"
    );
    ExitCode::from(1)
}

fn main() -> ExitCode {
    exit_quietly_on_closed_stdout();
    let mut args: Vec<String> = env::args().collect();
    // Launcher scripts (Windows .cmd, a bash launcher where symlinks are unavailable) name
    // the command in CW_PROG. Drop it so the tools cw starts do not inherit it.
    let cw_prog = env::var("CW_PROG").ok();
    if cw_prog.is_some() {
        env::remove_var("CW_PROG");
    }
    let prog = cli::invoked_name(args.first().map(String::as_str), cw_prog.as_deref());
    if prog.eq_ignore_ascii_case("ai-sessions") {
        match cli::ai_sessions_args(args.get(1..).unwrap_or(&[])) {
            Some(cw_args) => args.splice(1.., cw_args).for_each(drop),
            None => {
                println!("{}", cli::AI_SESSIONS_USAGE);
                return ExitCode::SUCCESS;
            }
        }
    }
    let argv = if args.len() > 1 { &args[1..] } else { &[] };

    if let Some(first) = argv.first().map(String::as_str) {
        if first == "-v" || first == "--version" {
            println!("crossweave {VERSION}");
            return ExitCode::SUCCESS;
        }
        if first == "-h" || first == "--help" {
            println!("{}", cli::usage(&prog));
            return ExitCode::SUCCESS;
        }
    }

    let paths = StorePaths::from_env();

    #[cfg(feature = "vault")]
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
        #[cfg(feature = "web")]
        "chat" => return ExitCode::from(cmd_chat(&paths, rest) as u8),
        #[cfg(not(feature = "web"))]
        "chat" => return missing_extension("chat", "web"),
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
        #[cfg(feature = "vault")]
        "export" => return ExitCode::from(cmd_export(&paths, rest) as u8),
        #[cfg(not(feature = "vault"))]
        "export" => return missing_extension("export", "vault"),
        "stats" => return ExitCode::from(cmd_stats(&paths, rest) as u8),
        #[cfg(feature = "mail")]
        "doctor" if rest == ["--mail"] => {
            return ExitCode::from(cw_core::mail_source::cmd_doctor_mail())
        }
        #[cfg(not(feature = "mail"))]
        "doctor" if rest == ["--mail"] => return missing_extension("doctor --mail", "mail"),
        "doctor" => return ExitCode::from(cmd_doctor(&paths, rest) as u8),
        "delete" => return ExitCode::from(cmd_delete(&paths, rest) as u8),
        "rename" => return ExitCode::from(cmd_rename(&paths, rest) as u8),
        "alias" => return ExitCode::from(cmd_alias(&paths, rest) as u8),
        #[cfg(feature = "machines")]
        "machines" => return ExitCode::from(cmd_machines(&paths, rest) as u8),
        #[cfg(not(feature = "machines"))]
        "machines" => return missing_extension("machines", "machines"),
        #[cfg(feature = "vault")]
        "note" => return ExitCode::from(cmd_note(&paths, rest) as u8),
        #[cfg(not(feature = "vault"))]
        "note" => return missing_extension("note", "vault"),
        #[cfg(feature = "vault")]
        "context" => return ExitCode::from(cmd_context(&paths, rest) as u8),
        #[cfg(not(feature = "vault"))]
        "context" => return missing_extension("context", "vault"),
        #[cfg(feature = "vault")]
        "memory" => return ExitCode::from(cw_core::wiki::cmd_memory(&paths, rest) as u8),
        #[cfg(not(feature = "vault"))]
        "memory" => return missing_extension("memory", "vault"),
        #[cfg(feature = "vault")]
        "wiki" => return ExitCode::from(cmd_wiki(&paths, rest) as u8),
        #[cfg(not(feature = "vault"))]
        "wiki" => return missing_extension("wiki", "vault"),
        #[cfg(feature = "vault")]
        "ask" => return ExitCode::from(cmd_ask(&paths, rest) as u8),
        #[cfg(not(feature = "vault"))]
        "ask" => return missing_extension("ask", "vault"),
        "ui" => return ExitCode::from(cmd_ui(&paths, rest) as u8),
        #[cfg(feature = "web")]
        "web" => return ExitCode::from(cmd_web(&paths, rest) as u8),
        #[cfg(not(feature = "web"))]
        "web" => return missing_extension("web", "web"),
        #[cfg(feature = "web")]
        "gui" => {
            let mut gargs = Vec::with_capacity(1 + rest.len());
            gargs.push("--app".to_string());
            gargs.extend(rest.iter().cloned());
            return ExitCode::from(cmd_web(&paths, &gargs) as u8);
        }
        #[cfg(not(feature = "web"))]
        "gui" => return missing_extension("gui", "web"),
        #[cfg(feature = "web")]
        "tray" => return ExitCode::from(cmd_tray(&paths, rest) as u8),
        #[cfg(not(feature = "web"))]
        "tray" => return missing_extension("tray", "web"),
        #[cfg(feature = "mail")]
        "mail" => return ExitCode::from(cw_core::mail::cmd(rest)),
        #[cfg(not(feature = "mail"))]
        "mail" => return missing_extension("mail", "mail"),
        #[cfg(feature = "web")]
        "mcp" => return ExitCode::from(cmd_mcp(&paths, rest) as u8),
        #[cfg(not(feature = "web"))]
        "mcp" => return missing_extension("mcp", "web"),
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
                #[cfg(feature = "vault")]
                {
                let mut nargs = vec![first.clone()];
                nargs.extend(rest[1..].iter().cloned());
                return ExitCode::from(cmd_note(&paths, &nargs) as u8);
                }
                #[cfg(not(feature = "vault"))]
                return missing_extension("note", "vault");
            }
        }
        match cmd_resume(&paths, argv) {
            ResumeAction::Done(rc) => return ExitCode::from(rc as u8),
            ResumeAction::Exec(cmd) => return exec_or_die(&cmd),
        }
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
    #[allow(unused_mut)]
    let mut cmd = match cli::build_command(first, &cleaned) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("cw: {err}");
            return ExitCode::from(1);
        }
    };

    let cw_context_env = env::var("CW_CONTEXT").ok();
    #[cfg(feature = "vault")]
    if !no_context && cli::wants_context(first, &cleaned, cw_context_env.as_deref()) {
        cmd = attach_context(&paths, first, cmd);
    }
    #[cfg(not(feature = "vault"))]
    let _ = no_context;
    if cli::starts_session(first, &cleaned) {
        steer_hint(&paths, cw_context_env.as_deref());
        #[cfg(feature = "vault")]
        autoexport::maybe_start(&paths);
    }
    exec_or_die(&cmd)
}

#[cfg(feature = "vault")]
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
        #[cfg(feature = "vault")]
        let hint_tail = format!("; distill: `cw note {n}`");
        #[cfg(not(feature = "vault"))]
        let hint_tail = {
            let _ = n;
            String::new()
        };
        eprintln!(
            "cw: {members_len} sessions here continue {}{when} -- continue: `cw resume {} {short}`{hint_tail}",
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

    #[cfg(feature = "vault")]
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
        // npm-installed tools (pi, opencode, ...) are .cmd shims on Windows.
        let argv = cw_core::common::spawnable(cmd);
        match Command::new(&argv[0]).args(&argv[1..]).status() {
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

#[cfg(test)]
mod tests {
    #[test]
    fn closed_stdout_panics_are_recognised() {
        assert!(super::is_closed_stdout_panic(
            "failed printing to stdout: Broken pipe (os error 32)"
        ));
        assert!(super::is_closed_stdout_panic(
            "failed printing to stdout: The pipe is being closed. (os error 232)"
        ));
        assert!(!super::is_closed_stdout_panic(
            "failed printing to stdout: No space left on device (os error 28)"
        ));
        assert!(!super::is_closed_stdout_panic("index out of bounds"));
    }
}
