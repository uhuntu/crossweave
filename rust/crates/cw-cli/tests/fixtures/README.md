# Test fixtures

## `golden/`

The stage tests (`tests/stage*_parity.rs`) used to run the Python implementation next to the
Rust binary on the same synthetic stores and compare the two. Before Python was removed, each
Python result was recorded here, one file per test:
`golden/<stage>/<test name>.json`. The tests now compare the Rust binary against these files,
with the same assertions (and the same tolerances) as the side-by-side comparison had.

Each file is `{"calls": [...]}`, in the order the test asks for them:

- a command: `label` (arguments, extra environment, and the working directory where it
  matters), `code` (exit code, `null` for a signal), `stdout` and `stderr` (or `stdout_hex` /
  `stderr_hex` when the output is not UTF-8);
- a file the reference wrote (for example `last_list.json` or a generated note): `label` and
  `value`.

A test fails if it asks for a call the file does not have, if the label differs (the test was
changed, so the reference must be re-recorded) or if it leaves recorded calls unused.

### Normalisation

The tests run with `TZ=UTC`, `NO_COLOR=1`, `CW_AUTO=off` and an isolated `HOME`, as before.
Machine-dependent text is stored as placeholders and expanded again on replay:

- `$ROOT` is the test's temp directory. Temp roots end in a fixed, long directory name
  (`common::stable_root`) so the truncated CWD column of `cw sessions` never shows the random
  part of the path.
- `$API_URL` and `$WIKI_URL` are the loopback mock servers, whose port changes every run.
- `$NOW_SP` / `$NOW_T` are the current UTC minute, for outputs that print when a page was
  built (`Golden::sub_now`); `$SESSION_DAY` is the date of a session seeded an hour ago.

Seeded timestamps are relative to now (for example "315 days ago"), so recorded ages such as
`10mo ago` stay true.

Fake tools (judges, `ssh`, `git`, `herdr`, ...) are POSIX `sh` scripts; `common::SH_JSON`
provides `json_args` for the ones that log their arguments.

### Re-blessing

After an intentional output change, re-record from the Rust binary and review the diff:

```sh
CW_BLESS=1 cargo test --manifest-path rust/Cargo.toml --locked -p cw-cli --test stage3_management_parity
git diff rust/crates/cw-cli/tests/fixtures
```

Some recorded outputs are only checked for their exit code (for example the random backup
directory names printed by `cw delete`); those lines change on every re-bless.

## `mail/`

Mail index and output fixtures, see `mail/README.md`.
