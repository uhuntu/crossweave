# Crossweave mail handoff

Baseline commit `875153f`. Check `git status -sb` before resuming. Preserve existing edits.
The goal is to let a user find a contact's correspondence, locate a source message,
recover its original attachments, and check index and timer health.

## Completed on 2026-12-17

- [x] Add CLI attachment listing and extraction by message ID and ordinal.
- [x] Add contact history to CLI and read-only MCP.
- [x] Locate an exact MBOX offset and support opening an EML copy in Thunderbird.
- [x] Add `cw doctor --mail` for SQLite, source freshness and user timer health.
- [x] Test both CLI entry points and MCP, update README and record remaining limitations.

Keep source MBOX files read-only. Use synthetic mail with an isolated XDG_CACHE_HOME
for tests. Never commit private messages, IDs, attachments or index files.
Python lives in src/crossweave/mail.py and mcp_server.py. Rust dispatch lives in
rust/crates/cw-cli/src/main.rs with native reads in rust/crates/cw-core/src/mail.rs.
The local user timer runs the Python checkout. Updating Rust source requires a rebuild.

## Verification

```bash
PYTHONPATH=src .venv/bin/python -m pytest tests/test_mail.py tests/test_doctor.py tests/test_cli.py tests/test_mcp.py -q -rs
(cd rust && cargo test --offline -p cw-cli --test mail && cargo build --release --offline -p cw-cli)
git diff --check
```

## State and next steps

The implementation is committed alongside this handoff. The user's local Rust binary was
rebuilt and installed, with its prior version saved as
`~/.local/share/crossweave-bin/cw.pre-source`. The existing Python backend
link and MCP registration are unchanged. Restart long-lived clients to load
the two new tools. See README.md under Contact history and source messages.

- Source verification, EML export, extraction and health checks live in
  `src/crossweave/mail_source.py`. Contact queries run in both Rust and Python.
  MCP exposes only read-only contact and source metadata operations.
- Python verification passed 83 tests. Five HTTP MCP tests skipped for missing
  httpx. The Rust mail integration test and release build passed. The installed
  CLI passed a synthetic binary extraction and EML byte comparison from a
  temporary directory. No private files were exported.
- Local stdio MCP and Rust contact results matched. A source lookup on a real
  message returned numbered parts. Local doctor reported SQLite healthy, all
  12 sources current and the timer active with a successful last run. The
  sandbox can report an unknown timer when it cannot reach the user bus.
- Follow-up checks if desired: install httpx in a test environment and rerun
  HTTP tests. The Thunderbird launch was mocked. Validate the real GUI with
  a synthetic EML if requested. A confined Thunderbird may need an explicit
  visible path via --eml. Named inline parts are included. Nested messages
  require EML export. No write-capable MCP tool was added.
