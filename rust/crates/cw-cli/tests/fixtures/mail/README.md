# Mail golden fixtures

These files pin the mail index format and the `cw mail` / `cw doctor --mail` output to what
the Python implementation (`src/crossweave/mail*.py`) produced. `tests/mail.rs` checks the Rust
binary against them, so existing index databases built by Python keep working.

All mail here is synthetic. Never add real mail or a real index.

| File | Content |
| --- | --- |
| `mailboxes.json` | Hex-encoded MBOX files (`boxes`) and bytes appended in a second step (`append`). |
| `index_full.json` | Output of `add` and `index --attachments`, then a dump of every index table. |
| `outputs.json` | Exit code, stdout and stderr of query, locate, extract and doctor commands. |
| `index_append.json` | A Python-built index after the `append` bytes and `index --attachments`. |
| `index_removed.json` | The same index after deleting `Inbox` and running `index`. |

The tests run with `TZ=UTC`, an isolated `XDG_CACHE_HOME` and shell scripts standing in for
`pdftotext` (prints `pdf text 报告 MT7`), `systemctl` (`active` / `success`) and `thunderbird`.
Paths are written as `$ROOT` (the mailbox folder) and `$CACHE`; `boxes.modified` is `$MTIME`
and `index_bytes` is `$BYTES`, because they depend on the machine.

`updates_python_built_index_incrementally` loads the `index_full.json` tables into a fresh
index, which is then exactly the database Python built, and checks that the Rust binary
updates it incrementally to the `index_append.json` and `index_removed.json` states.

## Regenerating

The fixtures were generated once from Python 3.14 with `PYTHONPATH=src` before the Python
implementation was removed. The only known difference from Python is in argument errors:
Python's argparse printed its own usage text and exited with 2, while Rust prints
`cw mail: <usage>` and exits with 1. The fixtures contain no argument errors.

After an intentional output change, re-bless from the Rust binary and review the diff:

```sh
CW_BLESS=1 cargo test --manifest-path rust/Cargo.toml --locked -p cw-cli --test mail
git diff rust/crates/cw-cli/tests/fixtures/mail
```

`mailboxes.json` is input and is never rewritten. Re-blessing writes the JSON with two-space
indentation (Python used one space); the content is the same.
