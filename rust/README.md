# Crossweave Rust workspace

The `cw` CLI. Since 0.5.0 this is crossweave's only implementation; the Python package
it was ported from (incrementally, command by command, with output parity) was removed.

## Layout

- `crates/cw-core/`: the library. Session store readers, one per tool, in `src/stores/`
  (claude, codex, kimi, step, pi, opencode, zcode, agy, kiro, mcode); listing and
  rendering; search and the judge; notes, vault, wiki, lint and ask; export,
  autoexport and machines; mail (`mail*.rs`); the MCP server and its service manager;
  `cw web`, `cw ui`, `cw tray`; `cw update`. `web_assets/` holds the page, script and
  styles `cw web` embeds.
- `crates/cw-cli/`: the `cw` binary. `src/main.rs` dispatches every subcommand to
  `cw_core::*::cmd_*`, and treats being run as `ai-sessions` (argv[0], or `CW_PROG`
  set by an installer launcher) as `cw sessions`.
- `crates/cw-cli/tests/`: integration tests that run the built binary against
  synthetic stores in a temp `HOME`.
- `crates/cw-core/tests/`: library integration tests, including `readers.rs`, which
  replays every title, snippet and handoff-message case the Python test suite fed to
  its readers (`tests/fixtures/readers.json`).

## Build, lint and test

```bash
cargo build --manifest-path rust/Cargo.toml --locked
cargo test --manifest-path rust/Cargo.toml --locked
cargo clippy --manifest-path rust/Cargo.toml --all-targets --locked -- -D warnings

# Core-only build (no optional extensions): wrapper, sessions, search, resume, handoff
cargo build --manifest-path rust/Cargo.toml --locked --no-default-features

# Release binary: rust/target/release/cw
cargo build --manifest-path rust/Cargo.toml --release --locked
```

Optional extensions are Cargo features on both crates: `mail`, `vault` (notes, wiki,
memory, ask, export), `web` (web, tray, chat, MCP; enables `vault` and `mail`), and
`machines`. `default` enables all four. Integration tests in `cw-cli` assume the
default features.

GitHub Actions runs `cargo test` on Linux and Windows (`.github/workflows/test.yml`,
`rust-test`) and clippy on Linux (`lint.yml`, `rust-lint`). `release.yml` builds the
release binaries for Linux, macOS and Windows on x86_64 and arm64.

Do not run `cargo fmt` over the whole tree: existing code has many unformatted
spots and CI does not check formatting. Keep new code tidy instead.

## Golden fixtures

The `stage*_parity.rs` tests used to run the Python implementation next to `cw` and
compare stdout, stderr, exit codes and the files each wrote. Those Python results are
now recorded in `crates/cw-cli/tests/fixtures/golden/` and replayed by
`tests/common/mod.rs`; the format, the placeholders for temp paths, ports and times,
and how to re-bless after an intentional change (`CW_BLESS=1`) are described in
[crates/cw-cli/tests/fixtures/README.md](crates/cw-cli/tests/fixtures/README.md).
The mail fixtures are described in `fixtures/mail/README.md`. These tests replay
output recorded on Linux and drive POSIX `sh` fake tools, so they are `#![cfg(unix)]`.

Re-bless only after checking the diff: the fixtures are the record of the behaviour
users relied on.
