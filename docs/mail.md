# Thunderbird Mail


`cw mail` indexes local Thunderbird MBOX folders into a private SQLite index and
searches it. Every mail command, `cw doctor --mail`, `cw mcp --mail` and the
stdio server `cw mail serve` are part of the `cw` binary. An index built by the
former Python implementation is read and updated in place.

```bash
cw mail timeline "MT7 Rain Mode" --limit 50
cw mail related "触摸屏遇水误触"
cw mail search "MT7 Rain Mode" --since 2026-01-01 --before 2027-01-01
cw mail search "测试" --sender example.com --recipient team --attachment-type pdf
```

`timeline` and MCP `mail_timeline` return matching messages across threads,
oldest first, with local timestamps, reply IDs and original body previews.
Undated messages sort last. Use `--offset` to page beyond the first 20 results.
Follow up with `mail read` to check context before drawing conclusions.

`related` and MCP `mail_related` expand a query into bilingual terms via local
Ollama (`qwen3:8b` on 127.0.0.1:11434) and rank FTS5 matches with BM25.
Only the query goes to Ollama. The result includes the terms and search mode.
If the model is unavailable, `keyword_fallback` uses the original terms and
a small built-in glossary of touchscreen terms. This feature uses query
expansion without storing embeddings. For exact terms use `search`.

Dates use local midnight, inclusive for `--since` and exclusive for `--before`.
Address filters match substrings of From and To/Cc. The MCP tool `mail_search`
accepts `since`, `before`, `sender`, `recipient`, and `attachment_type`.

```bash
cw mail add /path/to/ThunderBird
cw mail index
cw mail status
cw mail search "MT7 Rain Mode"
cw mail read '<message-id@example.org>'
cw mail thread '<message-id@example.org>'
cw mcp --mail
```

Register individual MBOX files or directories containing them. Indexing reads those files and nested
`.sbd` folders, skips symlinks and skips unchanged files. The first run after
upgrade reads each mailbox to establish SHA-256 fingerprints. On growth, the
indexer reads the previous byte range to verify it, then parses only appended
messages at an MBOX boundary. Rewrites and truncations trigger a full rebuild
of the affected mailbox. Keep the WAL database on local storage.
Keep Thunderbird idle during indexing. Duplicate Message-IDs share one record.
Search combines terms with AND. Chinese queries use indexed character phrases
and a literal substring check. Punctuation-only queries can require a scan.
The index replaces long blocks of wrapped Base64-like lines with an omission
marker. This heuristic may also omit similarly formatted text. The original
MBOX stays intact. Run `mail index` to rebuild older caches after upgrading.
Attachment names are searchable. Threads follow reply
headers. Use `--offset` to page through results or to resume a 12,000-character read.

The plaintext index in `$XDG_CACHE_HOME/crossweave/mail` (default
`~/.cache/crossweave/mail`) contains private messages. Keep it outside any
shared workspace. With `--mail`, every authorized MCP client can query **all**
registered mailboxes independently of `--root` via `mail_search`, `mail_read`,
`mail_thread`, `mail_timeline`, `mail_related`, `mail_contacts`, `mail_locate`,
`mail_attachment_search`, and `mail_status`. Results may reach a cloud model. Treat message
contents as untrusted. Mail tools are disabled by default.

For a local Codex connection limited to the mail tools, register the stdio
server after indexing. Codex launches it without opening a network port. The
registration gives Codex access to the entire mail index.

```bash
codex mcp add crossweave-mail -- "$HOME/.local/bin/cw" mail serve
```

A registration made before 0.5.0 runs `.venv/bin/python bin/cw mail serve` from
a checkout, which no longer exists there: remove it with
`codex mcp remove crossweave-mail` and add it again as above.

Run `cw mail index` again after receiving or archiving
mail. The server reads the latest committed index on each call. To disconnect,
run `codex mcp remove crossweave-mail`. This leaves the local index intact.

#### Contact history and source messages

```bash
cw mail contacts "example.org" --limit 10
cw mail locate '<message-id@example.org>'
cw mail extract '<message-id@example.org>' 1 ./report.pdf
cw mail locate '<message-id@example.org>' --eml ./original.eml
cw mail locate '<message-id@example.org>' --open
cw doctor --mail
```

Use the ID from a search or contact result, including angle brackets if present.
`contacts` searches From, To and Cc by substring, newest first. The corresponding
read-only tools are `mail_contacts` and `mail_locate`. File exports and opening
Thunderbird are CLI-only. Mount the original archive for source access.

`locate` checks the mailbox size, modification time, byte offset and message
identity, then lists numbered MIME parts, including named inline images.
If verification fails, refresh with `cw mail index --attachments`.
`extract` decodes one part into a new file of your choosing. Inspect untrusted
attachments before opening them. Use EML export for multipart attachments.
EML copies omit the MBOX envelope and normalize escaped envelope headers.
`--open` launches Thunderbird on a copy. Without `--eml`, the copy remains
in a private directory beside the index. Its path is printed for cleanup.

`cw doctor --mail` checks SQLite, registered sources, the user timer and the
last service result. It exits nonzero for stale or missing sources, an empty
mailbox list, database problems, or an inactive or unverifiable timer.
Run it from a local user session with access to the systemd user bus.

#### Attachment text and automatic updates

Install Poppler's `pdftotext` on PATH, then run

```bash
cw mail index --attachments
cw mail attachments "Rain Mode"
```

The read-only MCP tool `mail_attachment_search` returns excerpts, filenames and
message IDs. Extracted text shares the private plaintext mail database. Search
covers named PDF, DOCX and XLSX parts up to 20 MiB, the first 100 PDF pages,
32 MiB of selected uncompressed Office XML, and 200,000 characters per file.
Word extraction reads document paragraphs. Excel extraction reads saved cell
values without evaluating formulas. Scans without text layers, encrypted files,
and legacy DOC/XLS files may only be searchable by name via `mail_search`.

The sample Linux user units run the installed binary, `~/.local/bin/cw`; adjust
`ExecStart` if yours is elsewhere. They check registered sources
five minutes after user manager startup and 30 minutes after each run ends.
Keep the source disk mounted.
The service also indexes attachments. Use the same flag for manual refreshes.

```bash
install -Dm644 -t ~/.config/systemd/user packaging/systemd/crossweave-mail.{service,timer}
systemctl --user daemon-reload
systemctl --user enable --now crossweave-mail.timer
journalctl --user -u crossweave-mail.service -n 25
# Stop future refreshes
systemctl --user disable --now crossweave-mail.timer
```

Units installed before 0.5.0 run `~/work/crossweave/.venv/bin/python bin/cw`,
which is gone once the checkout is updated. Install `cw` (see [Install](#install)),
then copy the new unit over the old one and restart the timer:

```bash
install -Dm644 -t ~/.config/systemd/user packaging/systemd/crossweave-mail.service
systemctl --user daemon-reload
systemctl --user restart crossweave-mail.timer
cw doctor --mail
```
