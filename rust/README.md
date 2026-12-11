# Crossweave Rust Workspace

Native Rust implementation of the `cw` CLI (`cw-core` + `cw-cli`), built using an incremental **Strangler Fig** migration from the original Python package (`src/crossweave/`) with behavioral and stdout/stderr/exit-code parity.

## Workspace Layout

- `crates/cw-core/` — Core library: session store readers, rendering, search/judge, vault/wiki/note/lint/ask, export/autoexport/machines, MCP server & service manager, and CLI/ops modules.
- `crates/cw-cli/` — Binary entrypoint (`cw`) that dispatches natively implemented commands and delegates only the GUI/web commands to Python via `exec`.
- `crates/cw-cli/tests/` — End-to-end smoke and differential Python-vs-Rust parity suites (`cli_smoke.rs`, `stage1_parity.rs` .. `stage5b_mcp_parity.rs`).

## Build, Lint, and Test

```bash
# Strict lint (matches GitHub Actions `rust-lint` job)
cargo clippy --manifest-path rust/Cargo.toml --all-targets --locked -- -D warnings

# Full unit + differential parity test suite (matches `rust-test` job)
cargo test --manifest-path rust/Cargo.toml --locked

# Release binary (`rust/target/release/cw`)
cargo build --manifest-path rust/Cargo.toml --release
```

Both `cargo clippy` and `cargo test` run automatically in GitHub Actions via `.github/workflows/lint.yml` (`rust-lint`) and `.github/workflows/test.yml` (`rust-test`).

## Migration Status (Stages 0–5C Complete)

| Stage | Commit | Scope | Primary Modules |
| --- | --- | --- | --- |
| Stage 0 | `9f2078b` | Workspace scaffold, `-v`/`-h`, CLI flag translation, Python fallback bridge | `cli.rs`, `common.rs`, `main.rs` |
| Stage 1 | `99c9f64` | 9-store readers, `sessions` / `full` / `--home`, `show`, `resume`, `zcode`, `cache`, `color`, `render` | `stores/`, `list.rs`, `show.rs`, `resume.rs`, `zcode.rs` |
| Stage 2 | `6c73a6c` | `search` (literal scan, weighted excerpts, judge fallback/retries) | `search.rs`, `scan.rs`, `retrieval.rs` |
| Stage 3 | `f8438fc` | `stats`, `doctor`, `delete`, `rename` (manual/judge/auto), `alias`, usage substitution | `stats.rs`, `doctor.rs`, `delete.rs`, `rename.rs`, `alias.rs` |
| Stage 4A | `382f070` | `note`, `context`, `wiki`, `lint`, `ask`, LLM Wiki index & local API client | `note.rs`, `llmwiki.rs`, `vault_index.rs`, `wiki.rs`, `lint.rs`, `ask.rs` |
| Stage 4B | `6cbd26f` | `export`, background `autoexport`, `machines` SSH/merge/update, launch hooks (`attach_context`, `steer_hint`) | `exporter.rs`, `autoexport.rs`, `machines.rs` |
| Stage 5A | `38f3204` | `chat`, `herdr`, `update`, `codexpkg` standalone updater | `chat.rs`, `herdr.rs`, `update.rs`, `codexpkg.rs` |
| Stage 5B | `3e0795b` | Native `cw mcp` Streamable HTTP server, OAuth 2.1 PKCE, filesystem/Git/session tools, native `cw mcp service` (systemd/launchd) | `mcp_server.rs`, `mcp_auth.rs`, `mcp_tools.rs`, `mcp_service.rs` |
| Stage 5C | `main` | MiniMax Code store reader (10th store), native `cw resume` handoff/relocation/`extra_home`/desktop-`agy` paths | `stores/mcode.rs`, `resume.rs`, `doctor.rs`, `chat.rs`, `cli.rs` |

### Python Fallback Boundary

**All non-GUI CLI subcommands — including `cw mcp`, `cw mcp service` (and shorthand `cw mcp install|uninstall|status|start|stop|restart|logs`), every `cw resume` path (cross-tool handoff, `--cwd` relocation, `extra_home`, desktop `agy`), and direct tool launches — execute natively in Rust** without invoking Python. Only the 4 GUI / web UI entrypoints remain delegated to Python (`delegate_to_python` in `crates/cw-cli/src/main.rs`):

- `cw ui` (`src/crossweave/ui.py`)
- `cw web` (`src/crossweave/web.py`)
- `cw gui` (`src/crossweave/cli.py` / `web.py`)
- `cw tray` (`src/crossweave/tray.py`)

Override environment variables respected by the fallback / update paths:
- `CW_PY_BIN` — Override the Python interpreter used when delegating fallback commands (tests set `CW_PY_BIN=/nonexistent/python` to prove native paths never fall back).
- `CW_PY_REPO` — Override repository root lookup (used by Python fallback and `cw update self` git-checkout detection).

## Optional Follow-up Items (Post-Stage 5C)

1. **Command alias symlinks**: Point compatibility command names (`crossweave`, `cx`, `aim`, `aimux`, `clisweave` in `~/.local/bin/`) to `rust/target/release/cw` alongside `cw`.
2. **Installer & self-update integration**: Teach `install.sh`, `install.ps1`, and `update::update_self` to rebuild or install the Rust release binary automatically when a Rust toolchain is present.
3. **Windows CI Python parity**: Address the 7 pre-existing Python `pytest` failures on `windows-latest` (`test_agy.py`, `test_entry_points.py`, `test_mcp.py`, `test_update.py`, `test_web.py`) if a fully green Windows matrix is desired.
4. **Stage 5D (deferrable)**: Port `ui`/`web`/`gui`/`tray` (~2,287 Python LOC) to Rust only if removing the Python runtime dependency completely becomes a goal.
