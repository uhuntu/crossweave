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
manifest and synthetic SQLite index in a temporary home. Pi, OpenCode, ZCode
and agy use synthetic stores constructed directly in the test.

When a format changes, add a separate case with version evidence and keep the
old one for regression coverage. Replace private values and omit unrelated
metadata, credentials and attachments. Run from the repository root with
`cargo test --manifest-path rust/Cargo.toml --locked -p cw-core`.
