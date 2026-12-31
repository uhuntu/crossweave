# crossweave

<!-- X#: the crosshatch mark. X is cross; # is a weave of its own — two
     warps, two wefts — the one ASCII character that is literally the
     pattern crossweave names. Kept as a comment: # has no legal standing
     in a package name (PEP 503) or a repo name, and the trailing-sharp
     namespace reads as a language (C#, F#) — which "What this isn't"
     disclaims. A logo, not a name; the h3 heading above has been the
     mark all along. -->

[![test](https://github.com/uhuntu/crossweave/actions/workflows/test.yml/badge.svg)](https://github.com/uhuntu/crossweave/actions/workflows/test.yml)

One native Rust binary (`cw`) that weaves your AI coding-agent CLIs — [Claude Code](https://claude.com/product/claude-code), [OpenAI Codex CLI](https://github.com/openai/codex), [Kimi CLI](https://www.kimi-cli.com/), [step](https://github.com/stepfun-ai/Step-Code), [pi](https://github.com/earendil-works/pi), [opencode](https://github.com/anomalyco/opencode), [Kiro CLI](https://kiro.dev/docs/cli/), [Antigravity](https://antigravity.google/) (`agy`), [MiniMax Code](https://www.minimax.io/) (`mcode`), and ZCode — behind a unified set of flags, with cross-tool **session discovery, search, resume, and handoff**.

No daemon, no config file, no runtime to install: `cw` reads each tool's on-disk session store directly. Formerly named `clisweave` (and `aimux` before that); `cx` ships alongside `cw`.

The **core** is deliberately small — five capabilities: **wrapper** (`cw <tool> ...`), **sessions** (`cw`, `cw sessions`, `cw show`, `cw rename`, `cw delete`, `cw doctor`), **search** (`cw search`), **resume** (`cw resume` / `cw <N>`), and **handoff** (`cw <N> <tool>`). Everything else is an optional extension, zero setup unless used, and never required by the core path.

![crossweave demo: a unified session list across claude/codex/kimi/step/zcode, then an LLM-judged topic search narrowing it down to the one relevant session](assets/demo.gif)

> **Optional extensions** (same binary, zero setup unless used): [Vault notes, wiki & project memory](docs/vault-and-memory.md) · [Local web workspace & MCP server](docs/web-and-mcp.md) · [Multi-machine & dual-boot extra homes](docs/multi-machine.md) · [Thunderbird mail indexing](docs/mail.md).

## Install

**Linux and macOS** (x86_64 and arm64; also Windows with Git Bash):

```bash
curl -fsSL https://raw.githubusercontent.com/uhuntu/crossweave/master/install.sh | bash
```

**Windows PowerShell** (x64 and ARM64):

```powershell
irm https://raw.githubusercontent.com/uhuntu/crossweave/master/install.ps1 | iex
```

Both download the prebuilt `cw` from the latest GitHub Release, verify its SHA-256, and place it in `~/.local/share/crossweave-bin` (static musl binaries on Linux). Set `CROSSWEAVE_RELEASE_BASE` for a mirror, or `CROSSWEAVE_NO_PREBUILT=1` to build from source.

**From source** (requires [Rust](https://rustup.rs)):

```bash
git clone https://github.com/uhuntu/crossweave.git
cd crossweave && ./install.sh        # Windows PowerShell: .\install.ps1
```

Installers link `cw`, `cx`, and `crossweave` into `~/.local/bin` (`CROSSWEAVE_BIN_DIR` to override), skipping short names already owned by another tool. Only the agent CLIs you actually use need to be on `PATH`. The old command names `clisweave`, `aim`, `aimux`, `ai`, and `ai-sessions` are no longer installed; the installer removes its own stale links for them.

<details>
<summary>Upgrading from the legacy pip package (0.3.0)</summary>

crossweave 0.3.0 on PyPI was the last Python release; since 0.5.0 there is no Python implementation. Remove the old package first so its `cw` does not shadow the Rust binary, then run the installer above:

```bash
pip uninstall crossweave        # or: pipx uninstall crossweave
```

All on-disk caches, vault notes, aliases, extra homes, machines index, and mail index are reused unchanged.

</details>

## Update

```bash
cw update        # update crossweave itself (prebuilt SHA-256 verified, or git pull + cargo build)
cw update tools  # update installed agent CLIs (claude, codex, kimi, step, pi, opencode, agy, kiro-cli, mcode)
cw update all    # both
```

Set `CROSSWEAVE_UPDATE_PROXY` (e.g. `http://127.0.0.1:7897`) to retry failed downloads through a proxy after a direct attempt fails.

`cw update` replaces the binary in `~/.local/share/crossweave-bin/` with the latest GitHub Release. If you copied a binary built from a local checkout into that directory, `cw update` will overwrite it; install from the checkout with `./install.sh` to have `cw update` rebuild the checkout instead, or skip `cw update` until a release includes your changes.

## Usage

```bash
# Discover & browse sessions
cw                          # recent sessions across all tools (alias for `cw sessions`)
cw full                     # all sessions, no default 15-row cutoff (`CW_LIMIT=30 cw` overrides)
cw sessions --tool codex    # filter by tool
cw sessions --cwd           # current directory only
cw sessions --all           # include archived and tool-started sessions
cw ui                       # interactive terminal picker (/ filter, Tab tool, . dir, Enter resume,
                            #   →← unfold topics, v view, h handoff, n note, r rename, d delete)

# Resume, view & handoff
cw resume 3                 # resume row 3 from the last listing (or just `cw 3`)
cw resume kimi 97946bc7     # resume by tool + id prefix
cw 327e2ad9-210f-48cd-b     # resume directly by id prefix (no listing needed)
cw 3 codex                  # hand off row 3's transcript to a new Codex session
cw resume 2 --cwd /other    # relocate via same-tool handoff into /other
cw show 3                   # read saved conversation in pager (`cw show 3 > out.md`)

# Search
cw search "the nfc frequency lock issue"   # exact pre-pass + LLM-judged semantic pass
cw search "katago" --tool claude --why     # filter by tool and print full reasons

# Maintain & inspect
cw rename 12 "USB 枚举握手排查"            # rename in the tool's native store (or `cw 12 rename`)
cw rename claude cs-1 "USB 枚举握手排查"    # or target a session directly by tool + id prefix
cw rename claude cs-1                      # no title: the judge proposes one
cw rename --trivial                        # let the judge propose titles for trivial rows
cw delete 7                                # move row 7 to ~/.cache/crossweave/deleted/ with backup
cw stats                                   # session counts per tool, span, top directories
cw doctor                                  # verify every store is readable and yielding sessions
cw alias add xx                            # create personal command aliases in ~/.local/bin

# Launch tools with normalized flags
cw claude -p "prompt"       # -> claude -p "prompt"
cw codex -p -m o3 "prompt"  # -> codex exec -m o3 "prompt"
cw kimi -c                  # -> kimi -c
cw kiro -p "prompt"         # -> kiro-cli chat --no-interactive "prompt"
cw mcode -p "prompt"        # -> mcode exec "prompt"
```

### Topic folding & handoff

Sessions linked by explicit lineage — a `cw` handoff (`cw 3 codex` or `h` in `cw ui`), a Claude `/clear` continuation in the same directory, or a Codex fork — are folded into a single topic row in `cw` and `cw ui`, marked `⧉ N` (with total turns and span). In `cw ui`, press `→` (or Space) to unfold and `←` to fold back; `cw full` lists every session unfolded.

To switch agents, run `cw <row-or-id> <target-tool>`: Crossweave exports the conversation to `~/.cache/crossweave/handoffs/`, changes to its original directory, and starts a new session seeded with the export. Kimi and ZCode CLI run a one-shot `-p` seed and automatically resume the persisted session.

### How `cw search` works

1. **Exact pre-pass** (zero LLM cost): case-insensitive scan of conversation text, tool calls, results, and Kimi background-task logs (whole-word for short alphabetic queries).
2. **Semantic pass**: a tool-free LLM judge (default `step`; `--judge claude`, `--judge pi`, or `--judge agy`) evaluates query-focused excerpts (or fresh vault notes) and explains *why* each hit matches in the `WHY` column (`--why` for full lines).

Exact and semantic hits union without duplicates, and row numbers work directly with `cw resume <N>`.

### Normalized flags (`cw <tool> ...`)

| Flag | Meaning | claude | codex | kimi | step | pi | opencode | agy | kiro | mcode |
|---|---|---|---|---|---|---|---|---|---|---|
| `-p`, `--print` | non-interactive print & exit | `-p` | `exec` | `-p` | `-p` | `-p` | `run` | `-p` | `chat --no-interactive` | `exec` |
| `-c`, `--continue` | continue latest in cwd | `--continue` | `exec resume --last` (`-p` only) | `-c` | `-c` | `-c` | `-c` | `--continue` | `chat --resume` | `-c` (`exec --continue` with `-p`) |
| `-m`, `--model` | model to use | `--model` | `-m` | `-m` | `--model` | `--model` | `run -m` (`-p` only) | `--model` | `--model` | `--model` |
| `--add-dir <dir>` | extra workspace dir | `--add-dir` | `--add-dir` | `--add-dir` | *(unsupported)* | *(unsupported)* | *(unsupported)* | `--add-dir` | *(unsupported)* | *(unsupported)* |
| `-y`, `--yolo` | auto-approve tool calls | `--dangerously-skip-permissions` | `--approve-for-me` | `-y` | `--approval-mode auto` + `--non-interactive-approval allow` | *(default)* | `--auto` | `--dangerously-skip-permissions` | `--trust-all-tools` | *(pass `--permission` after `--`)* |

Anything after `--`, or any unrecognized flag, passes straight through to the underlying CLI. Bare `cw zcode` opens the ZCode app on the current directory; `cw kiro --ide` opens Kiro IDE.

### Renaming & deleting sessions

- **`cw rename`** writes native titles directly into **zcode**, **agy**, **codex**, **claude**, **step**, **pi**, **kimi**, **kiro**, and **mcode** (`cw rename <tool> <id> <title>` targets one session directly; `cw 12 rename` or `cw rename <tool> <id>` with no title asks the judge for a suggestion; `cw rename --trivial` sweeps trivial titles with confirmation).
- **`cw delete`** moves the selected session's files (and, for database-backed stores such as ZCode and OpenCode, backs up and removes the session's rows) into `~/.cache/crossweave/deleted/` with a `manifest.json` for manual recovery (asks `y/N`; `-y` skips). Refuses live `mcode` sessions active in the last 5 minutes, and refuses rows that live on another machine.

## How session listing works

`cw sessions` reads each tool's native store directly (read-only for SQLite stores):

- **claude**: `~/.claude/projects/*/*.jsonl`
- **codex**: `~/.codex/sessions/**/*.jsonl` + `~/.codex/session_index.jsonl`
- **kimi**: `~/.kimi-code/session_index.jsonl` + `state.json` / `agents/main/wire.jsonl`
- **step / pi**: `~/.stepcode/agent/sessions/` and `~/.pi/agent/sessions/` (pi session JSONL format)
- **opencode**: `~/.local/share/opencode/opencode.db` (2.x SQLite, `mode=ro`)
- **zcode**: `~/.zcode/cli/db/db.sqlite` (`mode=ro`)
- **agy**: Antigravity local transcript & index store
- **kiro**: `~/.kiro/sessions/*/sess_*/` (`session.json` + `messages.jsonl`)
- **mcode**: `~/.minimax/v2/sessions/` (+ `~/.minimax-<profile>`) joined with `runtime-state.sqlite` (`mode=ro`)

Tool-started internal sessions (Codex approval reviews, subagents, `cw search` judge runs, empty Claude `/clear` stubs) are hidden by default and shown with `--all`. Run `cw doctor` to verify every store is readable and not silently broken by an upstream format change.

## Optional extensions & guides

| Guide | What it covers |
|---|---|
| [Vault notes, wiki & memory](docs/vault-and-memory.md) | `cw note`, `cw context`, `cw wiki` (topic & project pages), `cw memory` (versioned history, review/approve, rollback, entity/concept graph, FTS5 + optional embeddings), `cw ask`, LLM Wiki export, daily upkeep |
| [Web workspace, chat & MCP server](docs/web-and-mcp.md) | `cw web` local browser UI & memory graph, `cw chat` headless loop, `cw show`, `cw mcp` Streamable HTTP MCP server & systemd/launchd service |
| [Multi-machine & extra homes](docs/multi-machine.md) | Dual-boot / mounted partitions (`~/.config/crossweave/homes`), cross-machine session sync & SSH pull/resume (`cw sessions --machines`, `cw machines update`) |
| [Thunderbird mail](docs/mail.md) | Read-only local MBOX SQLite indexer (`cw mail`), bilingual query expansion, attachment text search, stdio/HTTP MCP mail tools, systemd timer |

## Development

The Cargo workspace is in `rust/`: `cw-core` (library; per-tool readers in `src/stores/` behind the `ToolStore` trait in `src/stores/registry.rs`) and `cw-cli` (the `cw` binary). See [rust/README.md](rust/README.md).

```bash
cargo build --manifest-path rust/Cargo.toml --locked
cargo test --manifest-path rust/Cargo.toml --locked
cargo clippy --manifest-path rust/Cargo.toml --all-targets --locked -- -D warnings
```

Optional extensions are Cargo features (`mail`, `vault`, `web`, `machines`; all enabled by default). `web` enables `vault` and `mail`. To build the core five capabilities only:

```bash
cargo build --manifest-path rust/Cargo.toml --locked --no-default-features
```

Integration tests compare `cw` against golden fixtures ([rust/crates/cw-cli/tests/fixtures/README.md](rust/crates/cw-cli/tests/fixtures/README.md)); `CW_BLESS=1` re-records them after an intentional change.

## What this isn't

Not a worktree manager and not a multi-agent orchestrator. If you want those, look at [ccmanager](https://github.com/kbwo/ccmanager) or [claude-squad](https://github.com/smtg-ai/claude-squad).

## License

MIT — see [LICENSE](LICENSE). Release notes live in [CHANGELOG.md](CHANGELOG.md).
