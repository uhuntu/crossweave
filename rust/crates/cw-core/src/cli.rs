use std::env;
use std::fmt;
use std::path::Path;

use crate::zcode;

pub const TOOLS: &[&str] = &[
    "claude", "codex", "kimi", "step", "pi", "opencode", "zcode", "agy", "kiro", "mcode",
];

pub const SUBCOMMANDS: &[&str] = &[
    "herdr", "sessions", "full", "search", "resume", "show", "export", "chat", "web", "gui",
    "tray", "mail", "mcp", "update", "stats", "doctor", "alias", "machines", "rename", "delete", "note",
    "context", "wiki", "ask", "ui",
];

const CONTEXT_TOOLS: &[&str] = &["claude", "step", "pi", "codex"];
const NO_CONTEXT_FLAGS: &[&str] = &["-p", "--print", "-c", "--continue"];
const OWN_PROMPT_FLAGS: &[&str] = &[
    "--system-prompt",
    "--append-system-prompt",
    "developer_instructions",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

pub const USAGE: &str = r#"Usage: cw <claude|codex|kimi|step|pi|opencode|zcode|agy|kiro|mcode> [common-options] [prompt] [-- extra native args]
       cw sessions [--tool T] [--limit N|all] [--cwd] [--all]
       cw full [--tool T] [--cwd] [--all]
       cw search <topic> [--tool claude|codex|kimi|step|pi|opencode|zcode|agy|kiro|mcode] [--judge claude|step|pi|agy] [--why] [--all]
       cw resume <claude|codex|kimi|step|pi|opencode|zcode|agy|kiro|mcode|N> [session-id-or-prefix] [--cwd <dir>]
       cw show <N> | cw show <tool> <session-id-or-prefix>
       cw export <N|tool session-id> --llm-wiki DIR [--rescan]
       cw export --all [--since 7d] [--older-than 1d] [--cwd [DIR]] [--dry-run] [-y] --llm-wiki DIR [--rescan]
                  [--content notes|transcript] [--judge TOOL]
       cw chat <tool> <session-id-or-prefix>
       cw kiro [-p "prompt"] [-c] [-m M] [-y]   # Kiro CLI; -y approves tool calls (needed for -p tool use)
       cw kiro --ide            # open the Kiro IDE on this directory
       cw herdr [cw-args...]    # run cw in a new herdr pane beside this one (inside herdr only)
       cw web [--port 8765] [--no-open]   # local browser workspace
       cw tray [--port 8765] [--open]     # system tray host for the local workspace
       cw mail add|index|search|read|thread|status|serve|attachments|timeline|related|contacts|locate|extract  # local Thunderbird index
       cw mcp [--root DIR] [--port 8788] [--public-url URL] [--password PW] [--allow-write] [--mail]  # MCP server
       cw mcp [service] install|status|start|stop|restart|logs|uninstall # manage cw mcp as a user service
       cw <N> <claude|codex|kimi|step|pi|opencode|zcode|agy|kiro|mcode> [native-options]
       cw <N> delete [-y]      # remove session files, keeping a backup
       cw delete <N> [-y]
       cw <N> rename <title>    # row first, the shape `cw <N> <tool>` reads in
       cw <N> rename             # no title: the judge proposes one, and it is applied
       cw rename <tool> <id> <title>   # target one session directly by id prefix
       cw rename <tool> <id>           # no title: the judge proposes one
       cw update [tools|all]
       cw stats [--tool T]
       cw doctor [--tool T | --mail]
       cw alias add <name>... | list | remove <name>...
       cw machines [ssh-destination...]   # overview of this and other machines (--json: the index)
       cw machines --forget <ssh-destination>...   # stop pulling a remembered target
       cw machines update [tools|all]   # cw update here and on every known machine, at once
       cw rename <N> <title> [--judge T]
       cw rename --auto [<N>... | --trivial] [-y] [--judge T]
       cw rename --trivial              # the sweep -- --auto implied
       cw note <N|session-id>... [--vault DIR] [--judge T]
       cw <N> note              # summarize a session into an Obsidian vault (CW_VAULT)
       cw note --all [--since 7d] [-y]   # every session with no note, or a stale one
       cw note --index          # rebuild each project's _index.md from its notes
       cw context [DIR] [--limit N]   # print that project's newest notes, for a new session
       cw memory ingest [PROJECT] [--full] [--enqueue] [--retries N]
       cw memory queue [status | run | retry ID] # inspect or resume ingestion
       cw memory entities|concepts # list knowledge pages
       cw memory embed [--full] # index generated pages with an optional embedding service
       cw memory search QUERY [--depth 0..2] [--no-embedding] # hybrid retrieval
       cw memory graph NAME [--depth 1..2] [--limit N] # trace shared sources
       cw memory review [PROJECT] [--approve] # inspect or approve rejected project updates
       cw memory diff [PROJECT] [--since 7d] # compare saved project knowledge
       cw memory history [PROJECT] [--since 7d] # list project versions
       cw memory rollback PROJECT VERSION [--dry-run | -y] # restore generated knowledge
       cw wiki <topic>          # one page per topic in the vault's _wiki/, from every session about it
       cw wiki --project [NAME] # the project's overview page, kept up to date from its notes
       cw wiki --lint [-y]      # check the vault: pages behind, broken links, contradictions -> _lint.md
       cw ask "<question>"      # answer from the vault, citing its pages; --save files the answer back
       cw ui                  # pick a session: type to filter, Enter resumes, v views, h/n/r/d hand off/note/rename/delete

Core capabilities: wrapper (`cw <tool>`), sessions (`cw sessions`), search (`cw search`),
resume (`cw resume`), and handoff (`cw <N> <tool>`). Everything else is an optional
extension, zero setup unless used: notes/wiki/memory (`cw note|wiki|memory|ask`), LLM Wiki
export (`cw export`), web/MCP/tray (`cw web|chat|mcp|tray`), multi-machine (`cw machines`),
and mail (`cw mail`).

Common options (translated per-tool, all optional):
  -p, --print              Non-interactive: print response and exit
  -c, --continue           Continue the most recent session in this directory
  -m, --model <model>      Model to use
  --add-dir <dir>          Additional workspace directory (repeatable)
  -y, --yolo               Auto-approve tool calls (per-tool semantics differ,
                            see notes below)
  --no-context             Don't attach this project's vault notes (see below)

Anything after a literal `--`, or any flag this wrapper doesn't recognize,
is passed through unchanged to the underlying CLI.

The listing (`cw`, `cw sessions`) marks the rows belonging to the current
directory and shows each session's turn count. Color is used only when the
output is a terminal: NO_COLOR, TERM=dumb and CROSSWEAVE_COLOR=never disable
it, CROSSWEAVE_COLOR=always forces it. A bare `cw` lists the 15 newest
sessions across every directory; `cw sessions` is the same view with the
full option set (pass `--cwd` there to scope the listing to the current
directory). Set CW_LIMIT (a number or `all`) to change the row count.

With a vault (CW_VAULT, else ~/.local/share/crossweave/notes once a note
is written there), a fresh interactive `cw claude|codex|step|pi`
starts with this project's newest notes (what `cw context` prints) appended
to the tool's system prompt -- background, no message sent. Not with -p or
-c, nor before a subcommand; --no-context skips it once, CW_CONTEXT=off
for good. kimi and opencode have no way to take it. With CW_LLM_WIKI
set to an LLM Wiki project folder, its pages about the project follow.

Once a day a listing or a launch starts the vault's upkeep in the
background: notes for quiet sessions, the project pages they put behind,
and with CW_LLM_WIKI the export into it (CW_AUTO=off stops the upkeep,
=12h changes the interval; CW_LLM_WIKI_EXPORT=off skips the LLM Wiki step).

Per-tool --yolo mapping:
  claude    -> --dangerously-skip-permissions
  codex     -> --approve-for-me   (auto-approve, still sandboxed)
  kimi      -> -y/--yolo
  step      -> --approval-mode auto + --non-interactive-approval allow
  pi        -> (nothing to add: pi never asks before a tool call)
  opencode  -> --auto   (approves what isn't explicitly denied)
  zcode     -> (desktop app; no flags apply)
  agy       -> --dangerously-skip-permissions
  kiro      -> --trust-all-tools
  mcode     -> (none: pass mcode's own --permission policy after `--`)

Examples:
  cw claude -p "summarize this repo"
  cw codex -p -m o3 "fix the failing test"
  cw kimi -c
  cw step -p "summarize this repo"
  cw pi -p "summarize this repo"
  cw mcode -p "summarize this repo"    # `mcode exec`
  cw mcode            # its TUI, rooted in this directory; its sessions show
                      #   in `cw sessions` too (cw renames and deletes them)
  cw opencode -p "summarize this repo"   # `opencode run`
  cw zcode            # open the ZCode app on this directory (its sessions
                      #   show in `cw sessions` too)
  cw claude -- --agent reviewer "look at this diff"
  cw sessions --limit 10
  cw sessions --limit all   # same as `cw full`
  cw full                   # everything, no default 15-row cutoff
  CW_LIMIT=30 cw            # bare `cw` shows 30 rows (export it to keep)
  cw sessions --machines    # other machines' sessions too -- each remote
                            #   row names the machine it lives on; the
                            #   switch is the machines dir itself: sync
                            #   ~/.config/crossweave/machines
  cw sessions --machines 241 149   # or pull fresh over ssh -- targets are
                            #   ssh destinations (config aliases work); the
                            #   remote needs this version's cw first
  cw resume 7               # a row on another machine: ssh's there and
                            #   resumes it in this terminal
  cw resume kimi 97946bc7
  cw resume 3         # resume row 3 from the last `cw`/`cw sessions` listing
  cw resume 2 --cwd /path/to/other-project   # can't relocate row 2 in place -- hands off to a fresh session there
  cw 3 codex          # continue row 3 in a new Codex session with context
  cw update           # update crossweave itself
  cw update tools     # update claude, codex, kimi, step, pi, opencode, agy, kiro-cli and mcode
                      #   (whichever are installed; zcode updates itself)
  cw update all       # both of the above
  cw search "the nfc frequency lock issue"   # asks step (the default judge)
  cw search "katago" --judge codex   # judge with a different tool
  cw search "katago" --why           # each hit's reason, in full
  cw stats            # session counts per tool, oldest/newest, top directories
  cw doctor           # per-tool store health: is each store readable, and
                      #   how many sessions is it actually yielding
  cw alias add xx     # personal command names -- launchers pointing at this
                      #   install; `cw alias add` with no names restores every
                      #   name in the manifest (the fresh-machine move)
  cw rename 12 "USB 枚举握手排查"   # rename row 12 in the store itself --
                            #   zcode/agy/codex/claude/step/pi/kimi/kiro/mcode today;
                            #   --auto proposes titles for the trivial ones
                            #   via the judge
  cw 12 rename "USB 枚举握手排查"   # the same command, row first
  CW_VAULT=~/Notes cw note 3   # row 3 as a done/why/open note in the vault,
                            #   one folder per project; again rewrites it
  cw claude "$(cw context) 接着做"   # start a session on top of this project's notes
  cw 327e2ad9-210f-48cd-b    # a session id, not a row number: resumes it
"#;

fn replace_standalone_word_cw(text: &str, name: &str) -> String {
    let bytes = text.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = String::with_capacity(text.len() + 64);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"cw") {
            let left_ok = i == 0 || !is_word(bytes[i - 1]);
            let after = i + 2;
            let right_ok = after == bytes.len() || !is_word(bytes[after]);
            if left_ok && right_ok {
                out.push_str(name);
                i = after;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn usage_text() -> String {
    let mut text = USAGE.to_string();
    if !(cfg!(feature = "mail")
        && cfg!(feature = "vault")
        && cfg!(feature = "web")
        && cfg!(feature = "machines"))
    {
        let mut ext = Vec::new();
        if cfg!(feature = "mail") {
            ext.push("mail");
        }
        if cfg!(feature = "vault") {
            ext.push("vault");
        }
        if cfg!(feature = "web") {
            ext.push("web");
        }
        if cfg!(feature = "machines") {
            ext.push("machines");
        }
        let list = if ext.is_empty() {
            "none".to_string()
        } else {
            ext.join(", ")
        };
        text.push_str(&format!("\nOptional extensions in this build: {list}.\n"));
    }
    text
}

pub fn usage(name: &str) -> String {
    // On Windows the program is `cx.exe`; the command the user typed is `cx`.
    let name = invoked_name(Some(name), None);
    let name = name.as_str();
    if name.is_empty() || name == "cw" || name.contains('.') {
        return usage_text();
    }
    replace_standalone_word_cw(&usage_text(), name)
}

/// The command name a user typed: the `CW_PROG` a launcher script sets, else argv[0]'s file
/// name without a trailing `.exe`.
pub fn invoked_name(argv0: Option<&str>, cw_prog: Option<&str>) -> String {
    if let Some(prog) = cw_prog.map(str::trim).filter(|p| !p.is_empty()) {
        return prog.to_string();
    }
    let name = argv0
        .and_then(|p| std::path::Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("");
    match name.len().checked_sub(4) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(".exe") => {
            name[..at].to_string()
        }
        _ => name.to_string(),
    }
}

pub const AI_SESSIONS_USAGE: &str = "\
Usage: ai-sessions [list|resume|stats] [options]

ai-sessions is the legacy name of `cw sessions`, kept for old scripts:
  ai-sessions [list] [options]   same as `cw sessions [options]`
  ai-sessions resume ...         same as `cw resume ...`
  ai-sessions stats ...          same as `cw stats ...`
Run `cw --help` for everything else.";

/// What `ai-sessions ARGS` means as `cw` arguments, or `None` for its help text. The
/// subcommands are those of the Python `ai-sessions` (list, resume, stats); anything else is
/// handed to `cw sessions`.
pub fn ai_sessions_args(args: &[String]) -> Option<Vec<String>> {
    let (cmd, rest) = match args.first().map(String::as_str) {
        Some("-h" | "--help") => return None,
        Some(v @ ("-v" | "--version")) => (v, &args[1..]),
        Some("list") => ("sessions", &args[1..]),
        Some(sub @ ("resume" | "stats")) => (sub, &args[1..]),
        _ => ("sessions", args),
    };
    let mut out = vec![cmd.to_string()];
    out.extend(rest.iter().cloned());
    Some(out)
}

pub fn is_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

/// Whether `args[i..i+2]` is codex's `-c key=value` config override.
pub fn is_codex_override(tool: &str, args: &[String], i: usize) -> bool {
    if tool != "codex" || args.get(i).map(String::as_str) != Some("-c") {
        return false;
    }
    let Some(val) = args.get(i + 1) else {
        return false;
    };
    matches_codex_override_key(val)
}

fn matches_codex_override_key(val: &str) -> bool {
    let Some(eq_idx) = val.find('=') else {
        return false;
    };
    let key = &val[..eq_idx];
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn matches_subcommand_word(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c == '-')
}

pub fn strip_no_context(rest: &[String]) -> (Vec<String>, bool) {
    let mut out = Vec::with_capacity(rest.len());
    let mut off = false;
    for (i, arg) in rest.iter().enumerate() {
        if arg == "--" {
            out.extend(rest[i..].iter().cloned());
            break;
        }
        if arg == "--no-context" {
            off = true;
        } else {
            out.push(arg.clone());
        }
    }
    (out, off)
}

pub fn wants_context(tool: &str, rest: &[String], cw_context_env: Option<&str>) -> bool {
    if !CONTEXT_TOOLS.contains(&tool) {
        return false;
    }
    if let Some(raw) = cw_context_env {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "0" | "off" | "no" | "false") {
            return false;
        }
    }
    let own = match rest.iter().position(|a| a == "--") {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    for (i, a) in own.iter().enumerate() {
        if NO_CONTEXT_FLAGS.contains(&a.as_str()) && !is_codex_override(tool, own, i) {
            return false;
        }
    }
    for a in rest {
        if OWN_PROMPT_FLAGS.iter().any(|flag| a.contains(flag)) {
            return false;
        }
    }
    let positional = own.iter().find(|a| !a.starts_with('-'));
    if let (Some(pos), Some(first)) = (positional, own.first()) {
        if pos == first && matches_subcommand_word(first) {
            return false;
        }
    }
    true
}

pub fn starts_session(tool: &str, rest: &[String]) -> bool {
    if !is_tool(tool) || tool == "zcode" {
        return false;
    }
    let own = match rest.iter().position(|a| a == "--") {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    if own.iter().any(|a| a == "-p" || a == "--print") {
        return false;
    }
    let positional = own.iter().find(|a| !a.starts_with('-'));
    if let (Some(pos), Some(first)) = (positional, own.first()) {
        if pos == first && matches_subcommand_word(first) {
            return false;
        }
    }
    true
}

pub fn build_command(tool: &str, rest: &[String]) -> Result<Vec<String>, UsageError> {
    let cwd = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let has_zcode_cli = if tool == "zcode" {
        zcode::zcode_cli_on_path()
    } else {
        false
    };
    build_command_with(tool, rest, has_zcode_cli, &cwd, |p| Path::new(p).is_dir())
}

pub fn build_command_with<F>(
    tool: &str,
    rest: &[String],
    zcode_cli_on_path: bool,
    cwd: &str,
    is_dir: F,
) -> Result<Vec<String>, UsageError>
where
    F: Fn(&str) -> bool,
{
    if !is_tool(tool) {
        return Err(UsageError(format!(
            "unknown tool '{}' (expected one of {}, {})",
            tool,
            TOOLS.join(", "),
            SUBCOMMANDS.join(", "),
        )));
    }

    let mut print_mode = false;
    let mut continue_session = false;
    let mut model: Option<String> = None;
    let mut add_dirs: Vec<String> = Vec::new();
    let mut yolo = false;
    let mut ide = false;
    let mut trailing: Vec<String> = Vec::new();

    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if is_codex_override(tool, rest, i) {
            trailing.push(rest[i].clone());
            trailing.push(rest[i + 1].clone());
            i += 2;
        } else if a == "--ide" && tool == "kiro" {
            ide = true;
            i += 1;
        } else if a == "-p" || a == "--print" {
            print_mode = true;
            i += 1;
        } else if a == "-c" || a == "--continue" {
            continue_session = true;
            i += 1;
        } else if a == "-m" || a == "--model" {
            let Some(val) = rest.get(i + 1) else {
                return Err(UsageError("--model requires a value".into()));
            };
            model = Some(val.clone());
            i += 2;
        } else if a == "--add-dir" {
            let Some(val) = rest.get(i + 1) else {
                return Err(UsageError("--add-dir requires a value".into()));
            };
            add_dirs.push(val.clone());
            i += 2;
        } else if a == "-y" || a == "--yolo" {
            yolo = true;
            i += 1;
        } else if a == "--" {
            trailing.extend(rest[i + 1..].iter().cloned());
            break;
        } else {
            trailing.push(a.clone());
            i += 1;
        }
    }

    let mut cmd: Vec<String> = Vec::new();
    match tool {
        "claude" | "agy" => {
            cmd.push(tool.to_string());
            if print_mode {
                cmd.push("-p".into());
            }
            if continue_session {
                cmd.push("--continue".into());
            }
            if let Some(m) = model {
                cmd.push("--model".into());
                cmd.push(m);
            }
            for d in add_dirs {
                cmd.push("--add-dir".into());
                cmd.push(d);
            }
            if yolo {
                cmd.push("--dangerously-skip-permissions".into());
            }
        }
        "codex" => {
            if print_mode {
                cmd.push("codex".into());
                cmd.push("exec".into());
                if continue_session {
                    cmd.push("resume".into());
                    cmd.push("--last".into());
                }
            } else {
                cmd.push("codex".into());
            }
            if let Some(m) = model {
                cmd.push("-m".into());
                cmd.push(m);
            }
            for d in add_dirs {
                cmd.push("--add-dir".into());
                cmd.push(d);
            }
            if yolo {
                cmd.push("--approve-for-me".into());
            }
        }
        "step" => {
            cmd.push("step".into());
            if print_mode {
                cmd.push("-p".into());
            }
            if continue_session {
                cmd.push("-c".into());
            }
            if let Some(m) = model {
                cmd.push("--model".into());
                cmd.push(m);
            }
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for step".into()));
            }
            if yolo {
                cmd.extend([
                    "--approval-mode".into(),
                    "auto".into(),
                    "--non-interactive-approval".into(),
                    "allow".into(),
                ]);
            }
        }
        "pi" => {
            cmd.push("pi".into());
            if print_mode {
                cmd.push("-p".into());
            }
            if continue_session {
                cmd.push("-c".into());
            }
            if let Some(m) = model {
                cmd.push("--model".into());
                cmd.push(m);
            }
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for pi".into()));
            }
        }
        "opencode" => {
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for opencode".into()));
            }
            if print_mode {
                cmd.push("opencode".into());
                cmd.push("run".into());
                if let Some(m) = model {
                    cmd.push("-m".into());
                    cmd.push(m);
                }
            } else {
                if model.is_some() {
                    return Err(UsageError(
                        "opencode takes --model only with -p (`opencode run -m`); pick the model inside the TUI otherwise".into(),
                    ));
                }
                cmd.push("opencode".into());
            }
            if continue_session {
                cmd.push("-c".into());
            }
            if yolo {
                cmd.push("--auto".into());
            }
            let is_prompt = !print_mode
                && !trailing.is_empty()
                && !trailing.iter().any(|a| a.starts_with('-'))
                && !(trailing.len() == 1 && is_dir(&trailing[0]));
            if is_prompt {
                cmd.push("--prompt".into());
                cmd.push(trailing.join(" "));
                trailing.clear();
            }
        }
        "zcode" => {
            if print_mode
                || continue_session
                || model.is_some()
                || !add_dirs.is_empty()
                || yolo
                || !trailing.is_empty()
            {
                return Err(UsageError(
                    "zcode takes no wrapper flags -- run `zcode` directly".into(),
                ));
            }
            if zcode_cli_on_path {
                cmd.push("zcode".into());
            } else {
                cmd.push("zcode".into());
                cmd.push(zcode::zcode_workspace_link(cwd));
            }
        }
        "mcode" => {
            // mcode takes a bare positional prompt in both modes, so the
            // trailing words pass through untouched. A one-shot run is its
            // exec subcommand, which spells --continue in full and takes
            // --model there too. -y has no counterpart: mcode own approval
            // policy is its --permission flag, whose values cw does not
            // guess at -- pass it through after -- instead.
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for mcode".into()));
            }
            if yolo {
                return Err(UsageError(
                    "-y has no mcode equivalent -- pass its own --permission policy after `--` (mcode --help lists the values)".into(),
                ));
            }
            if print_mode {
                cmd.push("mcode".into());
                cmd.push("exec".into());
                if continue_session {
                    cmd.push("--continue".into());
                }
                if let Some(m) = model {
                    cmd.push("--model".into());
                    cmd.push(m);
                }
            } else {
                cmd.push("mcode".into());
                if continue_session {
                    cmd.push("-c".into());
                }
                if let Some(m) = model {
                    cmd.push("-m".into());
                    cmd.push(m);
                }
            }
        }
        "kiro" => {
            if ide {
                if print_mode
                    || continue_session
                    || model.is_some()
                    || !add_dirs.is_empty()
                    || yolo
                    || !trailing.is_empty()
                {
                    return Err(UsageError(
                        "kiro --ide opens the IDE on this directory and takes no session flags or prompt".into(),
                    ));
                }
                return Ok(vec!["kiro".into(), cwd.to_string()]);
            }
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for kiro".into()));
            }
            cmd.push("kiro-cli".into());
            cmd.push("chat".into());
            if print_mode {
                if trailing.is_empty() {
                    return Err(UsageError("-p requires a prompt for kiro".into()));
                }
                cmd.push("--no-interactive".into());
            }
            if continue_session {
                cmd.push("--resume".into());
            }
            if let Some(m) = model {
                cmd.push("--model".into());
                cmd.push(m);
            }
            if yolo {
                cmd.push("--trust-all-tools".into());
            }
        }
        "kimi" => {
            cmd.push("kimi".into());
            if print_mode {
                if trailing.is_empty() {
                    return Err(UsageError(
                        "-p requires a prompt (kimi's -p does not read stdin)".into(),
                    ));
                }
                cmd.push("-p".into());
            }
            if continue_session {
                cmd.push("-c".into());
            }
            if let Some(m) = model {
                cmd.push("-m".into());
                cmd.push(m);
            }
            for d in add_dirs {
                cmd.push("--add-dir".into());
                cmd.push(d);
            }
            if yolo {
                cmd.push("-y".into());
            }
        }
        _ => unreachable!(),
    }

    cmd.extend(trailing);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn translation_matches_python_build_command() {
        // Expected values recorded from Python's `cli.build_command` before it was removed.
        let ok: &[(&str, &[&str], &[&str])] = &[
            ("codex", &["-p", "-c", "model_reasoning_effort=high", "fix it"],
             &["codex", "exec", "-c", "model_reasoning_effort=high", "fix it"]),
            ("codex", &["-p", "-c", "-c", "model=o3", "fix it"],
             &["codex", "exec", "resume", "--last", "-c", "model=o3", "fix it"]),
            ("codex", &["-p", "-c", "fix the flaky test"],
             &["codex", "exec", "resume", "--last", "fix the flaky test"]),
            ("codex", &["-c"], &["codex"]),
            ("codex", &["-c", "model=o3"], &["codex", "-c", "model=o3"]),
            ("claude", &["-c", "model=o3"], &["claude", "--continue", "model=o3"]),
            ("kiro", &["hello"], &["kiro-cli", "chat", "hello"]),
            ("kiro", &[], &["kiro-cli", "chat"]),
            ("kiro", &["-p", "x"], &["kiro-cli", "chat", "--no-interactive", "x"]),
            ("kiro", &["-c"], &["kiro-cli", "chat", "--resume"]),
            ("kiro", &["-y", "hi"], &["kiro-cli", "chat", "--trust-all-tools", "hi"]),
            ("kiro", &["-m", "claude-sonnet-4", "hi"],
             &["kiro-cli", "chat", "--model", "claude-sonnet-4", "hi"]),
            ("kiro", &["-p", "-y", "q"],
             &["kiro-cli", "chat", "--no-interactive", "--trust-all-tools", "q"]),
            ("kiro", &["-c", "-p", "q"], &["kiro-cli", "chat", "--no-interactive", "--resume", "q"]),
            ("pi", &["-p", "-m", "step-5", "hi"], &["pi", "-p", "--model", "step-5", "hi"]),
            ("pi", &["-c", "-y"], &["pi", "-c"]),
            ("opencode", &["-c", "-y"], &["opencode", "-c", "--auto"]),
            ("opencode", &["-p", "-m", "a/b", "hi"], &["opencode", "run", "-m", "a/b", "hi"]),
        ];
        for (tool, args, want) in ok {
            let got = build_command_with(tool, &s(args), false, "/w", |_| false);
            assert_eq!(got.ok(), Some(s(want)), "{tool} {args:?}");
        }
        let ide = "kiro --ide opens the IDE on this directory and takes no session flags or prompt";
        let err: &[(&str, &[&str], &str)] = &[
            ("kiro", &["-p"], "-p requires a prompt for kiro"),
            ("kiro", &["--add-dir", "/x"], "--add-dir is not supported for kiro"),
            ("kiro", &["--ide", "-p", "x"], ide),
            ("kiro", &["--ide", "hello"], ide),
            ("kiro", &["--ide", "-y"], ide),
            ("kiro", &["--ide", "-m", "m"], ide),
            ("pi", &["--add-dir", "/x"], "--add-dir is not supported for pi"),
            ("opencode", &["-m"], "--model requires a value"),
        ];
        for (tool, args, want) in err {
            let got = build_command_with(tool, &s(args), false, "/w", |_| false);
            assert_eq!(got.err().map(|e| e.0), Some(want.to_string()), "{tool} {args:?}");
        }
    }

    #[test]
    fn claude_codex_step_kimi_translation() {
        assert_eq!(
            build_command_with(
                "claude",
                &s(&["-p", "-m", "sonnet", "-y", "hi"]),
                false,
                "/w",
                |_| false
            )
            .unwrap(),
            s(&[
                "claude",
                "-p",
                "--model",
                "sonnet",
                "--dangerously-skip-permissions",
                "hi"
            ])
        );
        assert_eq!(
            build_command_with(
                "claude",
                &s(&["--", "--agent", "reviewer", "-p"]),
                false,
                "/w",
                |_| false
            )
            .unwrap(),
            s(&["claude", "--agent", "reviewer", "-p"])
        );
        assert_eq!(
            build_command_with("claude", &s(&["--ide"]), false, "/w", |_| false).unwrap(),
            s(&["claude", "--ide"])
        );
        assert_eq!(
            build_command_with("codex", &s(&["-p", "-c", "-y", "fix"]), false, "/w", |_| {
                false
            })
            .unwrap(),
            s(&[
                "codex",
                "exec",
                "resume",
                "--last",
                "--approve-for-me",
                "fix"
            ])
        );
        assert_eq!(
            build_command_with(
                "codex",
                &s(&["-c", "mcp_servers.x.command=\"npx\"", "hello"]),
                false,
                "/w",
                |_| false
            )
            .unwrap(),
            s(&["codex", "-c", "mcp_servers.x.command=\"npx\"", "hello"])
        );
        assert_eq!(
            build_command_with(
                "step",
                &s(&["-p", "-c", "-m", "step-5", "-y", "fix"]),
                false,
                "/w",
                |_| false
            )
            .unwrap(),
            s(&[
                "step",
                "-p",
                "-c",
                "--model",
                "step-5",
                "--approval-mode",
                "auto",
                "--non-interactive-approval",
                "allow",
                "fix"
            ])
        );
        assert!(build_command_with(
            "step",
            &s(&["--add-dir", "/tmp", "go"]),
            false,
            "/w",
            |_| false
        )
        .is_err());
        assert!(build_command_with("kimi", &s(&["-p", "-c"]), false, "/w", |_| false).is_err());
        assert!(build_command_with("bogus", &[], false, "/w", |_| false).is_err());
    }

    #[test]
    fn opencode_and_kiro_and_zcode() {
        assert_eq!(
            build_command_with("opencode", &s(&["summarize", "this"]), false, "/w", |_| {
                false
            })
            .unwrap(),
            s(&["opencode", "--prompt", "summarize this"])
        );
        assert_eq!(
            build_command_with("opencode", &s(&["/some/dir"]), false, "/w", |p| p
                == "/some/dir")
            .unwrap(),
            s(&["opencode", "/some/dir"])
        );
        assert_eq!(
            build_command_with("kiro", &s(&["--ide"]), false, "/work/demo", |_| false).unwrap(),
            s(&["kiro", "/work/demo"])
        );
        assert!(
            build_command_with("kiro", &s(&["--ide", "-c"]), false, "/work/demo", |_| false)
                .is_err()
        );
        assert_eq!(
            build_command_with("kiro", &s(&["-p", "-y", "hi"]), false, "/work/demo", |_| {
                false
            })
            .unwrap(),
            s(&[
                "kiro-cli",
                "chat",
                "--no-interactive",
                "--trust-all-tools",
                "hi"
            ])
        );
        assert_eq!(
            build_command_with("zcode", &[], true, "/work/demo", |_| false).unwrap(),
            s(&["zcode"])
        );
        assert_eq!(
            build_command_with("zcode", &[], false, "/work/demo", |_| false).unwrap(),
            s(&["zcode", "zcode://workspace/open?path=%2Fwork%2Fdemo"])
        );
    }

    #[test]
    fn usage_substitutes_alias_word_only() {
        let base = usage("cw");
        assert!(base.starts_with("Usage: cw <"));
        let aliased = usage("xx");
        assert!(aliased.starts_with("Usage: xx <"));
        assert!(aliased.contains("`xx`"));
        assert!(aliased.contains("This version's xx") || aliased.contains("version's xx"));
        assert!(aliased.contains("cwd"));
        assert!(aliased.contains("crossweave"));
        assert_eq!(usage("__main__.py"), base);
        assert!(usage("cx.exe").starts_with("Usage: cx <"));
        assert!(usage("AIMUX.EXE").starts_with("Usage: AIMUX <"));
        assert_eq!(usage("cw.exe"), base);
        assert_eq!(usage(".exe"), base);
    }

    #[test]
    fn invoked_name_and_ai_sessions() {
        assert_eq!(invoked_name(Some("/usr/local/bin/ai-sessions"), None), "ai-sessions");
        assert_eq!(invoked_name(Some("cw.EXE"), None), "cw");
        assert_eq!(invoked_name(Some("cw"), Some("ai-sessions")), "ai-sessions");
        assert_eq!(invoked_name(Some("cw"), Some(" ")), "cw");
        assert_eq!(invoked_name(None, None), "");

        assert_eq!(ai_sessions_args(&s(&["--help"])), None);
        assert_eq!(ai_sessions_args(&s(&[])), Some(s(&["sessions"])));
        assert_eq!(
            ai_sessions_args(&s(&["list", "--tool", "kiro"])),
            Some(s(&["sessions", "--tool", "kiro"]))
        );
        assert_eq!(ai_sessions_args(&s(&["resume", "2"])), Some(s(&["resume", "2"])));
        assert_eq!(ai_sessions_args(&s(&["stats"])), Some(s(&["stats"])));
        assert_eq!(ai_sessions_args(&s(&["--version"])), Some(s(&["--version"])));
        assert_eq!(ai_sessions_args(&s(&["--limit", "3"])), Some(s(&["sessions", "--limit", "3"])));
    }

    #[test]
    fn context_and_session_detection() {
        let (cleaned, off) =
            strip_no_context(&s(&["--no-context", "-p", "hi", "--", "--no-context"]));
        assert!(off);
        assert_eq!(cleaned, s(&["-p", "hi", "--", "--no-context"]));

        assert!(!wants_context("claude", &s(&["-p", "hi"]), None));
        assert!(!wants_context("claude", &s(&["doctor"]), None));
        assert!(!wants_context("claude", &s(&["hello world"]), Some("off")));
        assert!(wants_context("claude", &s(&["hello world"]), None));
        assert!(wants_context("claude", &[], None));
        assert!(wants_context("codex", &s(&["-c", "model=o3"]), None));
        assert!(!wants_context("codex", &s(&["-c", "fix it"]), None));

        assert!(!starts_session("claude", &s(&["-p", "hi"])));
        assert!(!starts_session("claude", &s(&["doctor"])));
        assert!(!starts_session("zcode", &[]));
        assert!(starts_session("claude", &s(&["hello world"])));
        assert!(starts_session("claude", &[]));
    }
}
