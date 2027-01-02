# Changelog

## 0.7.5 — 2027-01-02

### Fixed

- `cw update tools` now recognizes a tool installed by the system package
  manager when it is reached through a small launcher script outside any
  package, such as Omarchy's `~/.local/bin/codex` that execs the pacman
  `/usr/bin/codex`. Before, it ran codex's own updater, which cannot update a
  pacman install, and `cw update all` exited with an error.
- The Omarchy bar widget lists sessions with `cw sessions --json` and no longer
  rewrites the last listing, so row numbers in the terminal stay stable.
- Completed MCP jobs are evicted before their waiters are notified.

### Changed

- The mail, web and vault code moved into their own workspace crates
  (`cw-mail`, `cw-web`, `cw-vault`), and the web feature no longer depends on
  mail or vault. Large core modules were split into submodules. No
  user-visible behaviour changes.

## 0.7.4 — 2027-01-01

### Fixed

- Internal judge calls for `step` and `pi` now isolate `STEP_CODING_AGENT_SESSION_DIR`,
  `PI_CODING_AGENT_SESSION_DIR`, and `PWD` inside the ephemeral `cw-judge-*`
  working directory so they never leave session files behind in the user's store.
- All internal CrossWeave judge prompts (search, note, topic, sort, wiki,
  discover, project, knowledge classification, lint review, ask, rename) and
  `cw-judge-*` working directories are now recognized as tool-started sessions
  and hidden from `cw ui`, `cw sessions`, and `cw search` unless `--all` is
  passed.

## 0.7.3 — 2026-12-31

### Fixed

- MiniMax Code turn counts, `cw show` and handoff exports now include messages
  from pre-compaction snapshots, counting overlapping message IDs only once.

## 0.7.2 — 2026-12-31

### Fixed

- Counted messages now agree in number: a single item reads as "1 turn",
  "1 session", "1 note", "1 page", "1 file" or "1 row" instead of "1 turns" and
  friends, across `cw ui`, `cw sessions`, `cw search`, `cw note`,
  `cw export`, `cw wiki`, `cw doctor` and the CLI error messages.
- `cw export` now says "1 source from 2 sessions, 1 of them is a topic
  merging several sessions" instead of "1 sources ... 1 of them topics".
- MiniMax Code (`mcode`) sessions that were compacted no longer drop out of
  their handoff group. Compaction rewrites `messages.jsonl` to open with a
  `compactionSummary`, which removes the handoff prompt the session started
  from; `mcode::handoff_source` now falls back to the session's context
  snapshots (`snapshots/g<generation>--ctx_<uuid>.jsonl`, oldest first) when the
  transcript no longer carries a seed.

## 0.7.1 — 2026-12-31

### Fixed

- Handoff grouping (`link_groups` / `handoff_source_of`) now strips leading
  `<system-reminder>...</system-reminder>` blocks before matching the handoff
  prompt, fixing MiniMax Code (`mcode`) sessions that prepend `<agent-context>`
  reminders failing to group with their source session. `mcode` prompt titles,
  snippets, previews and handoff exports also strip those leading reminders.
- `cw doctor` now flags corrupted non-JSON `kimi` indexes as `broken` instead
  of `empty`, reports unreadable `zcode` files accurately as unopenable, detects
  column-level schema drift in `opencode`, `zcode`, and `agy` databases, and
  warns when `mcode`'s state database is unreadable or schema-drifted.

### Tests and CI

- Added `cw doctor` regression coverage for corrupted and schema-drifted stores
  across all ten supported tools.
- Added version references for reader fixtures across all ten tools and a
  regression test that checks each tool appears exactly once in `cw doctor`.
- Added integration coverage for `mcode` listing, `cw doctor` and rename.
- Added reader-level fixture tests for step, pi, opencode, zcode, agy and mcode.
- Added a Linux smoke test for the core-only build
  (`--no-default-features`).
- Moved GitHub Actions to their Node 24 releases (`checkout@v5`,
  `setup-python@v6`, `upload-artifact@v7`, `download-artifact@v8`,
  `action-gh-release@v3`).

## 0.7.0 — 2026-12-31

### Breaking

- Removed the legacy command aliases `clisweave`, `aim`, `aimux`, `ai` and
  `ai-sessions`. Only `cw`, `cx` and `crossweave` are installed.
- Installers now remove legacy links or launchers they created earlier, while
  leaving files owned by other tools untouched.
- Removed the legacy `CLISWEAVE_*` / `AIMUX_*` environment-variable fallbacks.

## 0.6.5 — 2026-12-31

### Added

- `cw doctor` now checks the Kiro store.
- Optional extensions are Cargo features: `mail`, `vault` (notes/wiki/memory/
  export), `web` (web/tray/chat/MCP; enables `vault` and `mail`) and `machines`.
  All are enabled by default; `--no-default-features` builds the core five
  capabilities only.
- VS Code sidebar extension for browsing and resuming sessions.
- `cw rename` supports targeting a session by tool + id prefix.

### Fixed

- `agy` unfilled placeholder rows are hidden from the default listing, and zero
  timestamps render as `?` instead of a huge month count.

### Documentation

- Documented the core five capabilities versus optional extensions in the
  README and `cw --help`.
- Corrected tool lists, normalized flags, Kiro storage path, `cw delete`
  behaviour, and search judge examples.
- Refreshed `CLAUDE_REVIEW.zh-CN.md` against the current codebase.
