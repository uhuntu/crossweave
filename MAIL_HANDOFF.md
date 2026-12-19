# Crossweave mail handoff

Check `git status -sb` before resuming. Preserve existing edits.
The goal is to let a user find a contact's correspondence, locate a source message,
recover its original attachments, and check index and timer health.

## Completed

- [x] CLI attachment listing and extraction by message ID and ordinal (2026-12-17).
- [x] Contact history in the CLI and the read-only MCP tools (2026-12-17).
- [x] Locate an exact MBOX offset and open an EML copy in Thunderbird (2026-12-17).
- [x] `cw doctor --mail` for SQLite, source freshness and user timer health (2026-12-17).
- [x] Everything ported to Rust and the Python implementation removed (0.5.0).

## Rules

Keep source MBOX files read-only: they are opened read-only, and nothing is written
next to them. `locate --eml` and `extract` only create new files (mode 0600, never
overwriting). The mail MCP tools are off by default (`cw mcp --mail` or
`cw mail serve` turns them on) and are all read-only. Use synthetic mail with an
isolated XDG_CACHE_HOME for tests. Never commit private messages, IDs, attachments
or index files.

## Where the code lives

All mail commands, `cw doctor --mail`, `cw mcp --mail` and the stdio server
`cw mail serve` are native Rust in `rust/crates/cw-core/src/`:

- `mail.rs`: `cw mail` argument parsing and the read queries (status, search,
  timeline, attachments, contacts, read, thread).
- `mail_index.rs`: the index writer (`add`, `index`): schema, `PRAGMA user_version`,
  fingerprints, append and rewrite detection, header repair.
- `mail_mime.rs`: MIME parsing that mirrors Python's `email` package, so index rows
  match what the Python implementation stored.
- `mail_source.rs`: source verification, `locate` (`--eml`, `--open`), attachment
  listing, `extract`, and the `doctor --mail` health report.
- `mail_documents.rs`: attachment text (PDF through `pdftotext`, DOCX and XLSX from
  their XML) and the passages index.
- `mail_related.rs`: `related`, with query expansion through a loopback Ollama
  (127.0.0.1:11434, `qwen3:8b`) and the built-in glossary fallback.
- `mail_mcp.rs`: the nine read-only mail tools and `cw mail serve`.

`rust/crates/cw-cli/src/main.rs` dispatches them. The index stays compatible with
databases the Python implementation built: the Rust indexer updates
`~/.cache/crossweave/mail/index.sqlite3` in place, with no rebuild.

## Verification

```bash
cargo test --manifest-path rust/Cargo.toml --locked -p cw-cli --test mail
cargo clippy --manifest-path rust/Cargo.toml --all-targets --locked -- -D warnings
git diff --check
```

`rust/crates/cw-cli/tests/mail.rs` replays golden fixtures the Python implementation
produced from synthetic mailboxes (`rust/crates/cw-cli/tests/fixtures/mail/`): every
index table after `add` and `index --attachments`, the output of the query, locate,
extract and doctor commands, and incremental updates of a Python-built index. Before
Python was removed, the same mailboxes were indexed by both implementations and every
table and output compared equal under three time zones. The one known difference is
argument errors: Python's argparse printed its own usage and exited 2; Rust prints
`cw mail: <usage>` and exits 1.

## Switching a machine from the Python checkout

Until a machine is switched, its timer and MCP registration may still run
`~/work/crossweave/.venv/bin/python bin/cw`, which no longer exists once the
checkout is updated to 0.5.0. Install `cw` first (see README.md, Install), then:

```bash
# Mail timer: the new unit runs ~/.local/bin/cw mail index --attachments.
install -Dm644 -t ~/.config/systemd/user packaging/systemd/crossweave-mail.service
systemctl --user daemon-reload
systemctl --user restart crossweave-mail.timer
cw doctor --mail

# MCP client registrations that ran the Python server, for example Codex:
codex mcp remove crossweave-mail
codex mcp add crossweave-mail -- "$HOME/.local/bin/cw" mail serve
```

Restart long-lived MCP clients afterwards.

## Open follow-ups

- The Thunderbird launch is tested with a fake `thunderbird`. Validate the real GUI
  with a synthetic EML if needed; a confined Thunderbird may need an explicit visible
  path via `--eml`.
- Nested messages require EML export. Named inline parts are included.
- No write-capable mail MCP tool exists, by design.
