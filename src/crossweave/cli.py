"""Unified wrapper and session manager for supported coding-agent CLIs."""
import json
import os
import re
import sys

from . import __version__, alias, autoexport, chat, common, delete, doctor, exporter, machines, note, rename, search, sessions, show, tray, ui, update, web, wiki

TOOLS = ("claude", "codex", "kimi", "step", "pi", "opencode", "zcode", "agy", "kiro", "mcode")

# USAGE is an f-string built from TOOLS, search.JUDGE_CMD and
# search.DEFAULT_JUDGE for the same reason SUBCOMMANDS exists below: the
# search line hardcoded [--judge claude|codex|kimi] and so advertised a judge
# list that was wrong for the two commits after step joined it, the yolo table
# and the examples named three tools when there were four, and "asks claude"
# kept naming a judge that was no longer the default. Nothing here spells out
# something the code can say.
USAGE = f"""Usage: cw <{'|'.join(TOOLS)}> [common-options] [prompt] [-- extra native args]
       cw sessions [--tool T] [--limit N|all] [--cwd] [--all]
       cw full [--tool T] [--cwd] [--all]
       cw search <topic> [--tool {'|'.join(TOOLS)}] [--judge {'|'.join(search.JUDGE_CMD)}] [--why] [--all]
       cw resume <{'|'.join(TOOLS)}|N> [session-id-or-prefix] [--cwd <dir>]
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
       cw mcp [--root DIR] [--port 8788] [--public-url URL] [--password PW] [--allow-write] [--mail]  # MCP server (crossweave[mcp])
       cw mcp [service] install|status|start|stop|restart|logs|uninstall # manage cw mcp as a user service
       cw <N> <{'|'.join(TOOLS)}> [native-options]
       cw <N> delete [-y]      # remove session files, keeping a backup
       cw delete <N> [-y]
       cw <N> rename <title>    # row first, the shape `cw <N> <tool>` reads in
       cw <N> rename             # no title: the judge proposes one, and it is applied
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
       cw wiki <topic>          # one page per topic in the vault's _wiki/, from every session about it
       cw wiki --project [NAME] # the project's overview page, kept up to date from its notes
       cw wiki --lint [-y]      # check the vault: pages behind, broken links, contradictions -> _lint.md
       cw ask "<question>"      # answer from the vault, citing its pages; --save files the answer back
       cw ui                  # pick a session: type to filter, Enter resumes, v views, h/n/r/d hand off/note/rename/delete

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
is written there), a fresh interactive `cw claude|codex|step|pi|mcode`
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
  mcode     -> (none: pass mcode's own --permission policy after `--`)

Examples:
  cw claude -p "summarize this repo"
  cw codex -p -m o3 "fix the failing test"
  cw kimi -c
  cw step -p "summarize this repo"
  cw pi -p "summarize this repo"
  cw mcode -p "summarize this repo"    # `mcode exec`
  cw mcode            # its TUI, rooted in this directory; its sessions show
                      #   in `cw sessions` too (read-only: no rename/delete)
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
  cw search "the nfc frequency lock issue"   # asks {search.DEFAULT_JUDGE} (the default judge)
  cw search "katago" --judge codex   # judge with a different tool
  cw search "katago" --why           # each hit's reason, in full
  cw stats            # session counts per tool, oldest/newest, top directories
  cw doctor           # per-tool store health: is each store readable, and
                      #   how many sessions is it actually yielding
  cw alias add xx     # personal command names -- launchers pointing at this
                      #   install; `cw alias add` with no names restores every
                      #   name in the manifest (the fresh-machine move)
  cw rename 12 "USB 枚举握手排查"   # rename row 12 in the store itself --
                            #   zcode/codex/claude/step/pi/kimi today; --auto
                            #   proposes titles for the trivial ones via the judge
                            #   (mcode rows are read-only -- rename them in the app)
  cw 12 rename "USB 枚举握手排查"   # the same command, row first
  CW_VAULT=~/Notes cw note 3   # row 3 as a done/why/open note in the vault,
                            #   one folder per project; again rewrites it
  cw claude "$(cw context) 接着做"   # start a session on top of this project's notes
  cw 327e2ad9-210f-48cd-b    # a session id, not a row number: resumes it
"""

# Everything `cw <x>` accepts that is not a tool. The unknown-tool error names
# this list, and the test asserts it matches what main() actually dispatches,
# so adding a subcommand cannot leave the message stale the way it was when
# `stats` and `step` were both missing from it.
SUBCOMMANDS = ("herdr", "sessions", "full", "search", "resume", "show", "export", "chat", "web", "gui", "tray", "mail", "mcp", "update", "stats", "doctor", "alias", "machines", "rename", "delete", "note", "context", "wiki", "ask", "ui")


def usage(name="cw"):
    """USAGE, naming the command it was invoked as.

    `cw` is what the project ships and what every message says, but it is not
    the only way in: `cx` is the mark's own name, the ai/aim/aimux/clisweave
    links are the earlier names' trail, and `cw alias add` mints personal
    names -- all of them the same main(). `cx --help` answering "Usage: cw
    ..." reads as though the command does not exist, so the word is swapped
    for the one that was typed. Only the standalone word is touched, never a
    substring of one, and a name that is not a command at all (`__main__.py`
    when the package is run directly) falls back to cw.
    """
    if not name or name == "cw" or "." in name:
        return USAGE
    return re.sub(r"\bcw\b", name, USAGE)


class UsageError(Exception):
    """Bad arguments to `cw <tool> ...`. Caught by main() and reported
    cleanly; kept separate from sys.exit so build_command stays a pure,
    testable function."""


_CODEX_OVERRIDE_RE = re.compile(r"^[A-Za-z_][\w.-]*=")


def _is_codex_override(tool, args, i):
    """Whether args[i:i+2] is codex's own `-c key=value` config override.
    For codex, -c otherwise belongs to cw's --continue; a dotted key followed
    by `=` can only be a config setting, so it goes to codex unchanged."""
    return (tool == "codex" and args[i] == "-c" and i + 1 < len(args)
            and bool(_CODEX_OVERRIDE_RE.match(args[i + 1])))


def build_command(tool, rest):
    """Normalize `rest` (the args after the tool name) into the native
    command to run. Pure function, no I/O — raises UsageError on bad
    input instead of exiting, so it's easy to unit test."""
    if tool not in TOOLS:
        raise UsageError(f"unknown tool '{tool}' (expected one of {', '.join(TOOLS)}, "
                        f"{', '.join(SUBCOMMANDS)})")

    print_ = False
    continue_session = False
    model = None
    add_dirs = []
    yolo = False
    ide = False
    trailing = []

    i = 0
    while i < len(rest):
        a = rest[i]
        if _is_codex_override(tool, rest, i):
            trailing.extend(rest[i:i + 2])
            i += 2
        elif a == "--ide" and tool == "kiro":
            ide = True
            i += 1
        elif a in ("-p", "--print"):
            print_ = True
            i += 1
        elif a in ("-c", "--continue"):
            continue_session = True
            i += 1
        elif a in ("-m", "--model"):
            if i + 1 >= len(rest):
                raise UsageError("--model requires a value")
            model = rest[i + 1]
            i += 2
        elif a == "--add-dir":
            if i + 1 >= len(rest):
                raise UsageError("--add-dir requires a value")
            add_dirs.append(rest[i + 1])
            i += 2
        elif a in ("-y", "--yolo"):
            yolo = True
            i += 1
        elif a == "--":
            trailing.extend(rest[i + 1:])
            break
        else:
            trailing.append(a)
            i += 1

    cmd = []
    if tool == "claude":
        cmd = ["claude"]
        if print_:
            cmd.append("-p")
        if continue_session:
            cmd.append("--continue")
        if model:
            cmd += ["--model", model]
        for d in add_dirs:
            cmd += ["--add-dir", d]
        if yolo:
            cmd.append("--dangerously-skip-permissions")
    elif tool == "agy":
        cmd = ["agy"]
        if print_:
            cmd.append("-p")
        if continue_session:
            cmd.append("--continue")
        if model:
            cmd += ["--model", model]
        for d in add_dirs:
            cmd += ["--add-dir", d]
        if yolo:
            cmd.append("--dangerously-skip-permissions")
    elif tool == "codex":
        if print_:
            cmd = ["codex", "exec"]
            if continue_session:
                cmd += ["resume", "--last"]
        else:
            cmd = ["codex"]
        if model:
            cmd += ["-m", model]
        for d in add_dirs:
            cmd += ["--add-dir", d]
        if yolo:
            cmd.append("--approve-for-me")
    elif tool == "step":
        cmd = ["step"]
        if print_:
            cmd.append("-p")
        if continue_session:
            cmd.append("-c")
        if model:
            cmd += ["--model", model]
        if add_dirs:
            # step has no per-workspace directory flag of its own; the closest
            # it has is --session-dir, which is where sessions live rather
            # than what to work on.
            raise UsageError("--add-dir is not supported for step")
        if yolo:
            # step's approval modes are confirm/auto/strict, and "auto" is the
            # auto-approve one. With no approval UI (a -p run) approval falls
            # back to --non-interactive-approval, which denies by default, so
            # -y has to cover both.
            cmd += ["--approval-mode", "auto", "--non-interactive-approval", "allow"]
    elif tool == "pi":
        cmd = ["pi"]
        if print_:
            cmd.append("-p")
        if continue_session:
            cmd.append("-c")
        if model:
            cmd += ["--model", model]
        if add_dirs:
            raise UsageError("--add-dir is not supported for pi")
        # --yolo adds nothing: pi never asks before a tool call (its
        # security doc says so), so there is no approval to skip.
    elif tool == "opencode":
        # opencode's bare positional is a *directory* to start in, not a
        # prompt; a one-shot run is its `run` subcommand, which is also the
        # only place it takes --model.
        if add_dirs:
            raise UsageError("--add-dir is not supported for opencode")
        if print_:
            cmd = ["opencode", "run"]
            if model:
                cmd += ["-m", model]
        else:
            if model:
                raise UsageError("opencode takes --model only with -p (`opencode run -m`); "
                                 "pick the model inside the TUI otherwise")
            cmd = ["opencode"]
        if continue_session:
            cmd.append("-c")
        if yolo:
            cmd.append("--auto")
        if (not print_ and trailing and not any(a.startswith("-") for a in trailing)
                and not (len(trailing) == 1 and os.path.isdir(trailing[0]))):
            # words are an opening prompt, which the TUI takes as --prompt;
            # a lone existing directory is still the positional it means
            cmd += ["--prompt", " ".join(trailing)]
            trailing = []
    elif tool == "zcode":
        # A desktop app plus a terminal CLI answer to the name `zcode`. With
        # the CLI on PATH, `cw zcode` opens its TUI rooted in the directory
        # you are standing in (its /resume picker lists this directory's
        # sessions); with only the desktop app, it goes through the
        # workspace deep link -- the only route that names a directory.
        # Either way no wrapper flag applies.
        if print_ or continue_session or model or add_dirs or yolo or trailing:
            raise UsageError("zcode takes no wrapper flags -- run `zcode` directly")
        if sessions.zcode_cli_on_path():
            cmd = ["zcode"]
        else:
            cmd = ["zcode", sessions.zcode_workspace_link(os.getcwd())]
    elif tool == "kiro":
        # `--ide` opens the Kiro IDE on this directory. The IDE has no way to
        # open one session from a terminal, so it takes no session flags.
        if ide:
            if print_ or continue_session or model or add_dirs or yolo or trailing:
                raise UsageError("kiro --ide opens the IDE on this directory and takes no "
                                 "session flags or prompt")
            return ["kiro", os.getcwd()]
        if add_dirs:
            raise UsageError("--add-dir is not supported for kiro")
        cmd = ["kiro-cli", "chat"]
        if print_:
            # the prompt is the positional INPUT; --no-interactive needs one
            if not trailing:
                raise UsageError("-p requires a prompt for kiro")
            cmd.append("--no-interactive")
        if continue_session:
            cmd.append("--resume")
        if model:
            cmd += ["--model", model]
        if yolo:
            cmd.append("--trust-all-tools")
    elif tool == "mcode":
        # mcode takes a bare positional prompt in both modes, so the trailing
        # words pass through untouched. A one-shot run is its `exec`
        # subcommand, which spells --continue in full and takes --model there
        # too. -y has no counterpart: mcode's approval policy is its own
        # --permission flag, whose values cw does not guess at -- pass it
        # through after `--` instead.
        if add_dirs:
            raise UsageError("--add-dir is not supported for mcode")
        if yolo:
            raise UsageError("-y has no mcode equivalent -- pass its own --permission "
                             "policy after `--` (mcode --help lists the values)")
        if print_:
            cmd = ["mcode", "exec"]
            if continue_session:
                cmd.append("--continue")
            if model:
                cmd += ["--model", model]
        else:
            cmd = ["mcode"]
            if continue_session:
                cmd.append("-c")
            if model:
                cmd += ["-m", model]
    else:  # kimi
        cmd = ["kimi"]
        if print_:
            if not trailing:
                # claude and codex both accept `-p` with the prompt on
                # stdin; kimi's -p does not read stdin at all, so a bare
                # `-p` here can only be a mistake (it used to reach kimi as
                # a value-less option, and in a handoff it collided with the
                # seed's own -p). --model/--add-dir already reject a missing
                # value the same way.
                raise UsageError("-p requires a prompt (kimi's -p does not read stdin)")
            cmd.append("-p")
        if continue_session:
            cmd.append("-c")
        if model:
            cmd += ["-m", model]
        for d in add_dirs:
            cmd += ["--add-dir", d]
        if yolo:
            cmd.append("-y")

    cmd += trailing
    return cmd


# How each tool takes background it should know without being asked
# anything: appended to its system prompt, so starting a session sends no
# message and costs no turn. kimi has only --agent-file, which replaces the
# whole agent, opencode has no system-prompt flag at all, and zcode/workbuddy
# take no flags -- none of them get it.
CONTEXT_FLAGS = {
    "claude": lambda text: ["--append-system-prompt", text],
    "step": lambda text: ["--append-system-prompt", text],
    "pi": lambda text: ["--append-system-prompt", text],
    "mcode": lambda text: ["--append-system-prompt", text],
    # -c values are TOML; a JSON string is a valid TOML basic string
    "codex": lambda text: ["-c", "developer_instructions=" + json.dumps(text, ensure_ascii=False)],
}
# Flags after which a launch is not a fresh interactive session: a script's
# one-shot run should not change with the vault, and a continued session
# already holds what it knew.
_NO_CONTEXT_FLAGS = ("-p", "--print", "-c", "--continue")
# The user's own system-prompt flags: theirs win, ours stay out.
_OWN_PROMPT_FLAGS = ("--system-prompt", "--append-system-prompt", "developer_instructions")
_SUBCOMMAND_RE = re.compile(r"^[a-z][a-z-]*$")


def strip_no_context(rest):
    """(rest without --no-context, whether it was there). Only the wrapper's
    own part counts: after `--` everything belongs to the tool."""
    out, off = [], False
    for i, a in enumerate(rest):
        if a == "--":
            out += rest[i:]
            break
        if a == "--no-context":
            off = True
        else:
            out.append(a)
    return out, off


def wants_context(tool, rest):
    """Whether `cw <tool> <rest>` is a fresh interactive session that the
    project's notes should be attached to."""
    if tool not in CONTEXT_FLAGS:
        return False
    if os.environ.get("CW_CONTEXT", "").strip().lower() in ("0", "off", "no", "false"):
        return False
    own = rest[:rest.index("--")] if "--" in rest else rest
    if any(a in _NO_CONTEXT_FLAGS for i, a in enumerate(own)
           if not _is_codex_override(tool, own, i)):
        return False
    if any(flag in a for a in rest for flag in _OWN_PROMPT_FLAGS):
        return False
    # a bare lowercase word first is a subcommand (`cw claude doctor`,
    # `cw codex login`), not a prompt -- the flags would only get in its way
    positional = [a for a in own if not a.startswith("-")]
    if positional and positional[0] == own[0] and _SUBCOMMAND_RE.match(own[0]):
        return False
    return True


def attach_context(tool, cmd):
    """cmd with the project's notes as background, plus one stderr line
    saying so; cmd unchanged when there are none."""
    from . import llmwiki

    got = note.project_context(os.getcwd())
    wiki = llmwiki.project_wiki_context(os.getcwd())
    if got is None and wiki is None:
        return cmd
    what, texts = [], []
    if got is not None:
        project, count, text = got
        what.append(f"{count} note{'s' if count != 1 else ''} from {project}")
        texts.append(text)
    if wiki is not None:
        count, text = wiki
        what.append(f"{count} LLM Wiki page{'s' if count != 1 else ''}")
        texts.append(text)
    print(f"cw: {' and '.join(what)} attached as "
          "background (--no-context skips, CW_CONTEXT=off for good)", file=sys.stderr)
    return [cmd[0], *CONTEXT_FLAGS[tool]("\n".join(texts)), *cmd[1:]]


DEFAULT_LIST_LIMIT = "15"


# Tools a steer hint makes no sense for: neither opens a terminal session
# (`cw zcode` only opens the app, `cw workbuddy` is refused earlier for the
# same reason).
NON_SESSION_TOOLS = ("zcode",)


def starts_session(tool, rest):
    """Whether `cw <tool> <rest>` opens a fresh agent session -- as opposed
    to a subcommand (`cw claude doctor`), a print run (`cw claude -p`), or
    a tool that starts nothing in the terminal."""
    if tool not in sessions.TOOLS or tool in NON_SESSION_TOOLS:
        return False
    own = rest[:rest.index("--")] if "--" in rest else rest
    if any(a in ("-p", "--print") for a in own):
        return False
    positional = [a for a in own if not a.startswith("-")]
    if positional and positional[0] == own[0] and _SUBCOMMAND_RE.match(own[0]):
        return False
    return True


def steer_hint():
    """One stderr line per topic this directory keeps reopening, when the
    last listing knew about it.

    The trigger this answers: nine sessions carried on from one another,
    the ninth re-deriving what the eighth settled. The hint names the
    repetition at the moment a tenth is about to start, and points at
    continuing the newest one (`cw resume`) or distilling it (`cw note`)
    instead. It reads the listing cache rather than the stores -- a hint
    cheap enough to print on every launch, as current as the listing it
    reflects. CW_CONTEXT=off silences it, the same clean-start intent that
    skips the vault notes."""
    if os.environ.get("CW_CONTEXT", "").strip().lower() in ("0", "off", "no", "false"):
        return
    here = os.getcwd()
    printed = 0
    # A folded row of the last listing is a topic: the sessions the user
    # carried on from one another (see session_parents), listed in its
    # cache entry. Three or more is a topic that keeps going here; a single
    # handoff is one continuation, and naming it on every launch was noise.
    for n, entry in enumerate(sessions.read_list_cache(), start=1):
        cwd = entry.get("cwd")
        members = entry.get("topic_members") or []
        if entry.get("machine") or not isinstance(cwd, str) or len(members) < TOPIC_HINT_MIN:
            continue
        if not common._same_path(cwd, here):
            continue
        if printed >= 2:
            break
        printed += 1
        name = sessions._without_inherited_mark(entry.get("title") or "")
        when = f", newest {entry['when']}" if entry.get("when") else ""
        print(f"cw: {len(members)} sessions here continue {name!r}{when} -- "
              # The listing's own id width: eight characters were only
              # "session_" for every kimi session, and not enough to tell
              # codex's 01a1... ids apart either (see sessions.ID_SHOW).
              f"continue: `cw resume {entry['tool']} {entry['id'][:sessions.ID_SHOW]}`; "
              f"distill: `cw note {n}`",
              file=sys.stderr)


TOPIC_HINT_MIN = 3


def default_list_limit():
    """How many rows a bare `cw` shows: CW_LIMIT (a number or `all`) when it
    is set to something usable, else 15."""
    raw = os.environ.get("CW_LIMIT", "").strip()
    if not raw:
        return DEFAULT_LIST_LIMIT
    if raw.lower() == "all" or (raw.isdigit() and int(raw) > 0):
        return raw.lower()
    print(f"cw: ignoring CW_LIMIT={raw!r} (expected a positive number or 'all')", file=sys.stderr)
    return DEFAULT_LIST_LIMIT


def main():
    # Before anything prints: a title the console's code page cannot encode
    # must not abort the command (see harden_console_output).
    sessions.harden_console_output()

    argv = sys.argv[1:]

    if argv and argv[0] in ("-h", "--help"):
        print(usage(os.path.basename(sys.argv[0]) if sys.argv and sys.argv[0] else ""))
        return
    if argv and argv[0] in ("-v", "--version"):
        print(f"crossweave {__version__}")
        return

    if not argv:
        # A bare `cw` is the whole-history view these days -- the current-
        # directory scoping was dropped at its owner's request; `cw sessions
        # --cwd` is still there for the per-directory question.
        sessions.cmd_list(["--limit", default_list_limit()])
        autoexport.maybe_start()
        return

    tool, rest = argv[0], argv[1:]

    if tool == "herdr":
        from . import herdr
        sys.exit(herdr.cmd_herdr(rest))
    if tool == "sessions":
        sessions.cmd_list(rest)
        autoexport.maybe_start()
        return
    if tool == "--home":
        sessions.cmd_list(["--limit", default_list_limit(), *argv])
        autoexport.maybe_start()
        return
    if tool == "full":
        # `cw full` is shorthand for `cw sessions --limit all`.
        sessions.cmd_list(["--limit", "all", *rest])
        autoexport.maybe_start()
        return
    if tool == "resume":
        sessions.cmd_resume(rest)
        return
    if tool == "show":
        sys.exit(show.cmd_show(rest))
    if tool == "export":
        sys.exit(exporter.cmd_export(rest))
    if tool == "chat":
        sys.exit(chat.cmd_chat(rest))
    if tool == "web":
        sys.exit(web.cmd_web(rest))
    if tool == "gui":
        sys.exit(web.cmd_web(["--app", *rest]))
    if tool == "tray":
        sys.exit(tray.cmd_tray(rest))
    if tool == "mail":
        from . import mail
        sys.exit(mail.cmd_mail(rest))
    if tool == "mcp":
        from . import mcp_server
        sys.exit(mcp_server.cmd_mcp(rest))
    if sessions.ROW_NUMBER_RE.match(tool):
        # `cw <N>` is shorthand for `cw resume <N>`.
        if rest and rest[0] == "delete":
            sys.exit(delete.cmd_delete([tool, *rest[1:]]))
        if rest and rest[0] == "rename":
            # `cw 3 rename "title"` -- the row first, the shape `cw 3 codex`
            # already reads in, so pointing at a listing row and saying what
            # to do with it is one grammar rather than two. The word has to be
            # lifted out here: cmd_rename takes the row as its first
            # positional, so leaving it in place would fold it into the title.
            #
            # It is not handed to the tool as a continuation prompt the way
            # every other second word after a row number is -- that reading is
            # what this costs, and it was near-worthless anyway (a session
            # continued with the single word "rename" as its instruction).
            # `cw resume 3 rename` still spells it out for anyone who meant it.
            sys.exit(rename.cmd_rename([tool, *rest[1:]]))
        if rest and rest[0] == "note":
            # `cw 3 note`, row first -- lifted out for the reason rename is
            sys.exit(note.cmd_note([tool, *rest[1:]]))
        sessions.cmd_resume(argv)
        return
    if tool == "update":
        update.cmd_update(rest)
        return
    if tool == "search":
        search.cmd_search(rest)
        return
    if tool == "stats":
        sessions.cmd_stats(rest)
        return
    if tool == "doctor":
        sys.exit(doctor.cmd_doctor(rest))
    if tool == "alias":
        sys.exit(alias.cmd_alias(rest))
    if tool == "machines":
        # The ssh endpoint of the pull mode: `ssh <host> cw machines` runs
        # this and ships the JSON back to the caller's `--machines`.
        sys.exit(machines.cmd_machines(rest))
    if tool == "delete":
        sys.exit(delete.cmd_delete(rest))
    if tool == "rename":
        sys.exit(rename.cmd_rename(rest))
    if tool == "note":
        sys.exit(note.cmd_note(rest))
    if tool == "context":
        sys.exit(note.cmd_context(rest))
    if tool == "wiki":
        sys.exit(wiki.cmd_wiki(rest))
    if tool == "ask":
        from . import ask
        sys.exit(ask.cmd_ask(rest))
    if tool == "ui":
        sys.exit(ui.cmd_ui(rest))

    # A session id, not a tool. `cw search` prints ids, and the command after
    # finding a session is pointing cw straight at it -- which used to fall
    # through to build_command and answer "unknown tool '327e2ad9-…'", a list
    # of tools for a thing that is not a tool, with no mention that ids go
    # through resume. One hit resumes it; several are listed, because a bare
    # prefix has no tool to narrow it; none falls through to the tool error
    # below, so a mistyped command still gets the list of real ones.
    #
    # Two things keep this off the paths that are not about an id. A tool name
    # never reaches it -- those are build_command's, and asking six stores
    # whether any id starts with "claude" would tax every `cw claude ...` for
    # an answer that is always no. And an argument with no digit, dash or
    # underscore in it is a word, not an id: every id in every store is hex
    # or carries a sess_/session_ prefix, while `cw session` is a typo of
    # `cw sessions` and deserves that message rather than a list of every
    # kimi session on the box.
    if tool not in TOOLS and re.search(r"[0-9_-]", tool):
        hits = sessions.resolve_any_id(tool)
        if len(hits) == 1:
            sessions.cmd_resume([hits[0][0], hits[0][1], *rest])
            return
        if len(hits) > 1:
            print(f"cw: ambiguous id '{tool}' -- {len(hits)} sessions start with it:",
                  file=sys.stderr)
            for t, sid in hits[:10]:
                print(f"  {t} {sid}", file=sys.stderr)
            if len(hits) > 10:
                print(f"  ... and {len(hits) - 10} more; narrow it with "
                      f"`cw resume <tool> {tool}`", file=sys.stderr)
            sys.exit(1)

    rest, no_context = strip_no_context(rest)
    try:
        cmd = build_command(tool, rest)
    except UsageError as e:
        print(f"cw: {e}", file=sys.stderr)
        sys.exit(1)

    if not no_context and wants_context(tool, rest):
        cmd = attach_context(tool, cmd)
    if starts_session(tool, rest):
        steer_hint()
        autoexport.maybe_start()
    sessions.exec_or_die(cmd)


if __name__ == "__main__":
    main()
