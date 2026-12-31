# Session reader fixtures

`readers.json` records the former Python readers' behavior on test inputs.
It does not identify the upstream CLI releases.

The following reduced examples reproduce selected field shapes observed in local
stores on 2026-12-31. IDs, paths, timestamps and text are invented. These are
parser inputs, not complete sessions suitable for importing into the tools.

| File | Version evidence | Coverage |
| --- | --- | --- |
| kiro-schema-1.0.0.json | session.json schemaVersion and dataModelVersion 1 | Stored title and doctor status with a synthetic transcript (src/doctor.rs) |
| codex-0.180.0.jsonl | session_meta.payload.cli_version | Session discovery, cwd, title, input_text and output_text |
| step-schema-3.jsonl | Session header version | Mixed text/image input, reply, synthetic session_info rename |
| mcode-schema-1.jsonl | Companion manifest schemaVersion | Text alongside thinking and toolCall blocks, turn count, last reply |

Kiro, Step and mcode identify storage formats only. The mcode test creates its
manifest and synthetic SQLite index in a temporary home.

### mcode compaction and handoff seeds

A long mcode session is compacted: `messages.jsonl` is rewritten to open with a
`role: "compactionSummary"` record, and the handoff prompt the session started
from is no longer in the transcript. It survives in the session's context
snapshots, `snapshots/g<generation>--ctx_<uuid>.jsonl`, whose first record is the
original opening `user` message. `mcode::handoff_source` reads the transcript
first and falls back to those snapshots, oldest first, so a compacted session
stays linked to the chain it came from (`src/stores/mcode.rs`).

Evidence: one local session of layout `v2-final-dated-session` (manifest
schemaVersion 1) on 2026-12-31, whose transcript held 229 records with no seed
while its snapshot still opened with `Continue the work from this kiro session
(...)`. The regression tests build both shapes in a temporary directory and
assert that the transcript wins while it still carries a seed, that the
snapshot answers after compaction, and that a session with no seed anywhere
stays unlinked. Snapshot names and record fields beyond those two shapes were
not verified against other builds.

For counts and text exports, the reader visits snapshots in generation order
and then the live transcript. The first occurrence of each nonempty
`message_id` wins. Records without IDs remain distinct. A local session
contained 23 and 20 user records in two snapshots and one in the live file,
with 44 distinct IDs in total. Synthetic tests also cover overlapping
generations, malformed lines and repeated prompts without IDs.

## Additional version evidence

These are synthetic cases based on selected fields. Public reports describe
individual installations and do not guarantee compatibility with every build.

| File | Source | Behavior exercised |
| --- | --- | --- |
| claude-2.1.92.jsonl | [Claude Code record with version field](https://github.com/anthropics/claude-code/issues/44828) | Handoff preserves a channel prompt marked isMeta |
| kimi-2.1.1.jsonl | [Kimi Code wire events reported on macOS](https://github.com/yetone/magpie/issues/2056) | Ignore thinking and avoid duplicating the final reply |
| pi-schema-3.jsonl | [Pi session format](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/session-format.md) | String prompt, linked entries and session_info rename |
| opencode-2.2.6.sql | [OpenCode v2.2.6 table definitions](https://github.com/anomalyco/opencode/blob/v2.2.6/packages/core/src/session/sql.ts) | Read messages by sequence despite reversed insertion order |
| zcode-desktop-0.16.9.sql | [Desktop migration report](https://github.com/zai-org/feedback/issues/1036) and [column descriptions](https://github.com/nowledge-co/community/issues/342) | Read text parts alongside reasoning |
| agy-user-version-3.sql | Local Antigravity conversation_summaries.db, SQLite PRAGMA user_version = 3 | Read a top-level row with an empty parent ID |

The SQL files contain only selected columns and invented rows. The ZCode
report ties the three tables and part types to Desktop 0.16.9, not every
column or constraint. Crossweave's agy detector calls the table layout
`v1` independently of SQLite's user_version. The agy transcript is synthetic.

When a format changes, add a separate case with version evidence and keep the
old one for regression coverage. Replace private values and omit unrelated
metadata, credentials and attachments. Run from the repository root with
`cargo test --manifest-path rust/Cargo.toml --locked -p cw-core`.
