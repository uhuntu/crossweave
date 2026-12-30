# Vault Notes, Wiki, Memory & LLM Wiki Export

## Notes in an Obsidian vault

Every agent keeps its own sessions, and none reads the others'. `cw note` carries the part worth keeping across: the judge `cw search` uses reads the session (the same digest `cw rename` titles from) and writes three short sections — what was done, why, what is still open — in the session's own language. The note lands in your vault as plain Markdown, in one folder per project (the session directory's basename; sessions started in your home directory go to `_home`), with frontmatter Obsidian's properties and Dataview can query: `tool`, `session`, `cwd`, `project`, `updated`, and the `resume` command that reopens it.

The vault is `--vault DIR` or `CW_VAULT`, which must already exist — or, with neither, `~/.local/share/crossweave/notes` (`$XDG_DATA_HOME/crossweave/notes`; `%LOCALAPPDATA%\crossweave\notes` on Windows), made the first time a note is written. Obsidian is only a way to read the vault: it is Markdown files in a folder per project, so a machine without Obsidian — a remote box you ssh into — notes, lists `✎` and attaches context all the same. Noting a session again rewrites its note (found by its `session:` line) rather than adding a second one, and every session or topic note ends with a `## 我的补充 / My notes` section below a `<!-- cw note: ... -->` marker. Put your own writing below that marker: rewrites replace the generated summary above it and preserve everything below it, including when the note has moved to another project. Older notes gain this section on their next rewrite; move any existing handwritten edits into a section below the marker before rewriting, since cw cannot distinguish those edits from the old generated summary. The marker is `<!-- cw note: 下面是你自己的内容，重写时保留 / your own notes below survive rewrites -->`; keep it intact.

`cw note --all` picks the sessions itself: every one with no note, or whose note it has outgrown (the `✎+` below), skipping sessions active in the last five minutes and ones under three turns. It says how many before starting and waits for a yes; `-y` skips that, and `--since 2d` (or `12h`, `1w`) narrows it to recent work. Four sessions are summarized at a time. Run from cron, it keeps the vault current on its own:

```cron
0 * * * *  PATH=$HOME/.local/bin:/usr/local/bin:/usr/bin CW_VAULT="$HOME/Documents/Obsidian Vault" cw note --since 2d -y >>$HOME/.cache/crossweave/note.log 2>&1
```

With a vault (`CW_VAULT`, or the default folder once it exists), the listing marks every session that has a note: `✎` after its title, or `✎+` (in yellow) when the session has moved on since the note was written and `cw note` would say something new.

Each project folder also gets an `_index.md`, the page to open in Obsidian for a project: the open items from its five newest notes at the top, each under a link to its note, then every note in one table with its date, tool and the `cw resume` command for its session. It is built from the notes alone, with no judge call, and rebuilt whenever `cw note` writes into that folder; `cw note --index` rebuilds every project's at once (after editing or deleting notes by hand, say). Like the notes it is generated, so edits to it are replaced. It has no `session:` line, so `cw context` and the `✎` marks never take it for a note.

A topic gets one note of its own. `cw note <N>` on a folded row (the `⧉ N` rows of a bare `cw`, or a topic row in `cw ui`) reads every session of that topic — the whole history's, so a listing cached before the latest handoff still notes it all — oldest first, each from its note when that is still current and from its digest otherwise, and asks the judge for one note in four sections: where the topic stands now, the decisions that still hold, what is still open, and one line per session of how it got there (`## 现状` / `## 决定` / `## 还剩什么` / `## 经过` in a Chinese topic, `## Now` / `## Decisions` / `## Open` / `## History` otherwise). It lands in the project folder as `<topic>.md` — no date, since there is one per topic — and noting the topic again rewrites it, found by the sessions it shares with the topic rather than by a name that changes with the newest session. Its frontmatter lists the sessions it covers and carries `topic_key:` (the topic's first session) rather than `session:`, so nothing that reads session notes mistakes it for one. The folded row's `✎` is then the topic note's, and turns `✎+` when a session joins the topic or one of its sessions moves on after the note. `--session` notes only the row's own session, as before. The project's `_index.md` lists its topic notes under `## Topics` and takes their open items in place of the older ones of the sessions they cover.

`cw context [DIR]` reads them back: the newest three notes for that directory's project — its topic notes first, then the newest session notes no topic note covers, so three sessions of one topic no longer take every slot (the current one by default; `--limit N` for more), printed as one Markdown block a new session can start from — in whichever tool, since it is only text: `cw claude "$(cw context) 接着做"`. With no notes it prints nothing and exits 1, so the substitution stays empty.

You rarely need to type it: with a vault, a fresh interactive `cw claude`, `cw codex`, `cw step`, or `cw pi` starts with those same notes already in hand — appended to the tool's system prompt (`--append-system-prompt`; codex's `developer_instructions`), so the session knows where the project stands without a message being sent or a turn spent. One stderr line says how many notes went in. It stays out of a `-p` run (a script's output should not change with the vault), a `-c` continuation (that session already knows), a subcommand (`cw claude doctor`), and a launch that passes its own system prompt; `--no-context` skips it once and `CW_CONTEXT=off` for good. The other tools — kimi, opencode, zcode, agy, kiro, and mcode — are left out: kimi's only option, `--agent-file`, replaces the whole agent rather than adding to it, and opencode has no system-prompt flag.

#### Pages from an LLM Wiki

`cw export` sends sessions into an [LLM Wiki](#export-a-conversation-to-llm-wiki); `CW_LLM_WIKI` brings what it built back. Point it at the wiki project folder and `cw context`, and with it every fresh `cw claude|codex|step|pi`, carries up to three of the wiki's pages about the project after the notes:

```bash
export CW_LLM_WIKI=~/Documents/my-wiki
cw context                         # notes, then "# From the LLM Wiki at ..."
cw context --llm-wiki ~/work/dg3sw  # another wiki, this once
```

The project is the directory's name, as for notes (the home folder has none, so it gets no pages). The app's local API is asked first — `POST /api/v1/projects/<id>/search`, the hybrid keyword and vector search its own chat uses, with `LLM_WIKI_API_TOKEN` and `CW_LLM_WIKI_API` (default `http://127.0.0.1:19828`) as for `--rescan`. A launch waits on it for two seconds at most. When it does not answer — the app closed, no token, a 401 — the pages are matched by name in the folder itself: a page named for the project first, then one with it in its title, then by how often it says it; the header then says `matched by name`. The app's own `index.md`, `log.md`, `overview.md` and media are never among them, and each page is cut near 1500 characters. They are LLM Wiki's summaries, not the sessions: the header says they are background and can be behind what they were built from. The launch line counts them (`cw: 1 note from crossweave and 3 LLM Wiki pages attached as background`); `--no-context` and `CW_CONTEXT=off` keep them out with the notes.

### Topic pages: `cw wiki`

A note is one session; a wiki page is one topic, across every session and every tool that touched it:

```bash
cw wiki "SBOM 与 Dependency-Track"   # write (or rebuild) the page
cw wiki                             # list the pages already written
```

It finds the sessions the way `cw search` does, reads each one by its note when it has a fresh one (a digest of the conversation otherwise), and asks the judge for one page: a summary, key points, commands and paths, pitfalls, and what is still open. Every bullet cites its sessions as `[S1]`, `[S2]`, which link to the session's note in Obsidian, and the source list under the page — with each session's `cw resume` command — is written by cw, so it cannot be made up. At most 12 sessions go into a page, strongest first (`--max N` to change it); `--tool` and `--judge` work as they do for `cw search`.

Pages go in `$CW_VAULT/_wiki/`, one per topic. Running the same topic again rebuilds the page from the sessions as they are now; whatever you write under the marker at the end of the page is kept.

Around the pages, the machinery stays light and deterministic — no judge calls:

```bash
cw wiki --stale          # the pages a source session has moved on since
cw wiki --rebuild [-y]   # rebuild those, one judge call each
cw wiki --discover [-y]  # propose topics from the vault's notes
```

A page records its build time and its sources in its frontmatter, so staleness is a file read, not a search: when any source session's newest write is later than the page's build — a conversation went on after the page was written from it — the bare `cw wiki` listing marks the page `stale`, `cw wiki --stale` names just those, and `cw wiki --rebuild` rebuilds them and nothing else. A session written to within the last ten minutes does not count: that conversation is still going, and its page is not behind on it. A page written in the middle of one would otherwise turn stale minutes after the build and stay that way all session; it goes stale once the conversation goes quiet. `--discover` is the one place the judge is asked for topics rather than pages: it reads the vault's notes (the newest 200), proposes up to 12 topics that have no page yet — strongest first, each with a one-line why, named in the notes' own language — and, after a yes, builds the pages. A vault with no notes says so and points at `cw note --all` first.

Every build also rewrites `_wiki/_index.md`, the page to open in Obsidian: one line per page with its topic, source count and build time, stale ones marked — the same generated `_index.md` convention the project folders follow, and like them it has no `session:` line, so nothing that reads notes mistakes it for one. Two kinds of links between pages are cw's own doing, not the judge's: a page that names another page links to it (in prose only — never inside code, so a command stays copyable), and pages built from a shared session point at each other under a `## 相关 / Related pages` heading, with the count of sessions shared.

#### A project's overview page

A note is one session and a topic page one question; `cw wiki --project` is the page for a whole project — where it stands across every note in its vault folder:

```bash
cw wiki --project              # this directory's project
cw wiki --project ApiService   # a project folder by name
cw wiki --projects [-y]        # every project page that is missing or behind
cw wiki --projects --full -y   # every project page from scratch (after a lint, or a _schema.md change)
```

The first time, it reads the folder's topic notes and the session notes no topic note covers, newest first (twenty at most), and asks the judge for one page: `概要`, `现状`, `关键决定` (each with why), `常用步骤与命令`, `踩过的坑`, `还没解决` — or their English counterparts, in the language the notes use. Newer notes win where they disagree, and open items a newer note shows as done are dropped. Every bullet cites its notes as `[[note|N2]]`, the source list under the page is cw's, and what you write under the marker at the end survives rebuilds. The page is `_project.md` beside `_index.md`, which links to it at the top; it has no `session:` line, so nothing that reads notes takes it for one. Folders starting with `_` (`_home`, `_unsorted`, `_wiki`, `_machines`) are not projects and get none. A page is behind when a note in its folder was written or rewritten after it was built, or a new one appeared — and then it is *edited*, not rebuilt: the judge gets the page as it stands (its citations renumbered to the notes as they are now), the titles of all the notes, and only the new or rewritten ones in full, and folds them in — current state moved on, finished items dropped, everything still true kept. A page with nothing new costs no judge call. It is built from scratch when a note it read has gone from the folder, or with `--full`.

**Reviewing a project update.** CrossWeave checks each generated bullet for valid note numbers. Automatic updates must preserve the wording and citations of existing facts. A current-state or open item can change when a separate replacement bullet cites an original source and a new or rewritten note. The checks compare text and references. They can flag harmless paraphrases and cannot verify whether the cited notes prove a claim.

A bullet may cite its notes as `[N2]` or in the page's own link form `[[note-name|N2]]`; both are read as the same citation, and a name that is not one of the project's notes is still refused. Prose that merely contains a bracketed placeholder, such as `cw memory review [NAME]`, is not read as a citation. A summary written as a paragraph instead of bullets is accepted when it carries its citations, so a page is not refused over its shape.

If validation fails or the judge flags an unresolved contradiction, CrossWeave leaves `_project.md` untouched and saves the latest rejected proposal in `_project.review.json` beside it. Run `cw memory review` to list recorded rejections across projects, or `cw memory review NAME` to inspect one proposal and its numbered sources. Both accept `--vault DIR`. Compare `previous` with `candidate` and use `notes` to match note names to citation numbers. Correct the source notes and retry, or run `cw wiki --project NAME --full` to generate a fresh overview without preserving earlier generated facts. A full rebuild still checks citations and keeps your manual section. The review file remains as a record of the last rejection and can be deleted after review.

**Approving a reviewed update.** `cw memory review NAME --approve` applies the recorded proposal to the page. The facts whose notes are still in the folder are kept, the facts whose notes are gone are dropped with them, and your manual section stays. CrossWeave prints the change first and asks before writing; `-y` skips the question. The applied page is recorded in the history, so `cw memory rollback` can still take it back. The proposal file is removed once it has been applied. A proposal that no longer matches the page on disk is refused, so run `cw wiki --project NAME` again for a fresh one.

**Project knowledge history.** Each successful project build records changed generated content in `.cw-history.sqlite3` at the vault root. When updating an existing page for the first time, CrossWeave also captures its prior generated content. Snapshots omit the manual section and build metadata, and use note names for citations so renumbering alone produces no change. Rejected proposals stay in the review file. The database retains past generated text even after a source note is deleted. Treat it as private vault data and exclude it from live file sync across machines.

```bash
cw memory diff                  # latest two snapshots for each project
cw memory diff board            # one project
cw memory diff board --since 7d # net change over the last week
```

Use `--vault DIR` to choose the vault. A minus sign marks a removed fact and a plus sign marks an addition. The comparison ignores ordering and duplicate lines within a section. A time window uses the last snapshot before the window, or the earliest available snapshot if tracking began later. Projects need two snapshots to show a change. These are knowledge comparisons, not backups of complete Markdown files.

**Inspecting and restoring versions.** History shows project names, vault-wide version IDs, local save times and a short preview, newest first within each project. Use the numeric ID without the `#` prefix. All commands accept `--vault DIR`.

```bash
cw memory history                     # all current project folders
cw memory history board --since 7d    # versions recorded in the past week
cw memory rollback board 12 --dry-run # preview changes and check sources
cw memory rollback board 12           # show changes and ask for confirmation
```

Rollback requires an existing project page with its manual section marker and a version belonging to that project. It restores generated content, rebuilds the page header and source list from current notes, and preserves the current manual section. It does not restore the underlying notes or their past contents. Missing source notes stop the operation. Renamed notes may need their old names restored. A rollback keeps the list of previously processed notes so routine upkeep does not immediately reapply them.

A changed page gets a new version. To undo a rollback, restore the version you were using before it. Restoring identical knowledge does nothing. Use `-y` to skip confirmation in scripts. Markdown and SQLite are separate files, so a failed history commit after a successful page write is reported explicitly.

#### Entity and concept memory

`cw memory ingest` groups cited facts across project overviews into Markdown pages. An **entity** is a named device, product, person or organization such as PN7220. A **concept** is a reusable idea, method or protocol such as NFC. Start with one project to check how your judge classifies its facts.

```bash
cw wiki --project board               # create or update the overview
cw memory ingest board --judge step   # classify its cited bullets
cw memory ingest                      # process new facts across all projects
cw memory entities
cw memory concepts
cw memory search "PN7220"
cw ask "Which projects use PN7220?"
```

All memory commands accept `--vault DIR`. Ingestion sends the project name, section and generated bullet text to the selected judge. Manual sections and source note bodies are excluded from classification. The judge returns labels only. CrossWeave copies the evidence from the overview, links each claim to its source notes and skips claims with missing sources. Check the labels against the linked evidence when accuracy matters.

The judge's answer is read as data, not as code: a JSON array, one object per line, an array inside other text, or the same answer given twice all work, and extra fields are ignored. A label that would break a wiki link is cleaned instead of refusing the whole batch, and a fact the judge left unlabelled is reported and skipped rather than losing the other facts of that batch.

- `_memory/entities/` and `_memory/concepts/` hold pages grouped by project. Names differing only in case or whitespace share a page within each category. Distinct aliases stay separate. Put personal annotations below the marker.
- `_memory/labels.json` caches labels by project, section and fact text. Changing only a citation number does not require another judge call. Use `cw memory ingest board --full` to reclassify all cited facts for one project.
- After the first ingestion, project builds and rollbacks refresh pages from cached labels without additional model calls. Run ingestion again to classify new text or to refresh after external edits. A page with no remaining evidence keeps its file and manual section but leaves the active catalog.
- `cw memory search` matches titles, generated facts and source links locally. Active pages also enter the regular `cw ask` catalog. Questions may send selected pages to the judge under the usual `cw ask` behavior.

#### Persistent ingestion queue

`cw memory ingest` records the job before calling the judge and normally runs it immediately. Add `--enqueue` to schedule work without starting a model. The queue is local to the vault. No background worker is installed.

```bash
cw memory ingest board --enqueue --retries 2
cw memory queue status             # also available as cw memory queue
cw memory queue run                # process queued and interrupted jobs
cw memory queue retry 12           # resume one failed job by numeric ID
```

All four commands accept `--vault DIR`. Status shows the project (`*` for all projects), completed batches, job attempts, last update in UTC and any error. An attempt counts a worker starting the job. `--retries N` allows 0–3 extra classification attempts per batch with delays of 1, 2 and 4 seconds. The default is zero extra attempts beyond the judge's own retry and fallback behavior. Retrying may incur additional model charges.

- **Resume.** The worker checkpoints each successful batch of up to 32 facts in `_memory/queue.sqlite3`. It publishes the labels and pages after all batches succeed. If the worker exits, the next `queue run` reuses saved results. A model call interrupted before its checkpoint may repeat. If publication fails, retrying reuses completed classifications and rebuilds the pages. Markdown files are replaced individually.
- **Inputs.** The queue stores fact hashes, settings, errors and intermediate labels. It reads facts again from current overviews. Removed or changed facts are skipped. Run ingestion again to include new text. An unavailable named project fails the job. A repeated request for the same project scope, fact set, judge and full-build flag reuses the unfinished job.
- **Concurrency.** A local file lock allows one worker per vault. If another worker owns the lock, an immediate ingestion reports the pending job ID. Run `queue run` after the worker exits. It handles jobs queued when it starts in ID order, continues after failures and returns a failure status if any job fails. Failed jobs wait for an explicit retry or matching ingestion request. Keep the queue database and lock files out of live cross-machine sync.

#### Hybrid search and optional embeddings

After ingestion, `cw memory search` and `cw ask` use SQLite FTS5 on the active entity and concept pages. Literal title and body matches come first. Full-text search uses BM25 with extra weight on titles and a character index for Chinese phrases. For example, `cw memory search "刷卡 无线"` can find a page where the two terms occur in a different order. No embedding service is required.

To enable semantic retrieval, configure a trusted OpenAI-compatible embeddings endpoint and explicitly index the pages. The URL must include the entire endpoint path. For example, with a local server and a model already available on it:

```bash
export CW_EMBEDDING_URL=http://127.0.0.1:11434/v1/embeddings
export CW_EMBEDDING_MODEL=nomic-embed-text
cw memory embed                      # index new or changed pages
cw memory search "contactless reader"
cw ask "Which board supports contactless payments?"
cw memory search "无线 刷卡" --no-embedding
cw ask "Which board supports NFC?" --no-embedding
```

- **Provider.** CrossWeave uses `curl` with HTTPS or loopback HTTP. Set `CW_EMBEDDING_API_KEY` in your environment if the service requires bearer authentication. It must accept an array of input strings and return indexed numeric vectors in `data`.
- **Data sent.** `cw memory embed` sends the page type, title and generated bullet text, up to 4,000 characters per page. It excludes the manual section and strips trailing source links. Calls are batched in groups of up to 16 pages. A remote provider can see this content and may charge for it. Once matching vectors exist, search and ask send the query to the configured embedding endpoint. `--no-embedding` skips that request. The normal judge calls for `cw ask` are separate.
- **Cache.** The local index at `_memory/retrieval.sqlite3` contains generated text and vectors. Keep it private. Vector keys depend on endpoint, model and input. Changed inputs stop matching old vectors. Rerun `cw memory embed` after ingestion or rollback. Use `--full` to recompute all active pages, for example after replacing a model under the same name.
- **Ranking.** Search combines keyword and cosine rankings by reciprocal rank fusion. It considers up to 32 full-text results and eight vector matches with cosine similarity of at least 0.35. Shared evidence gives related candidates another ranking signal. `FTS` and `cosine` identify how a result matched. `cw ask` puts up to eight retrieval suggestions first in the judge's catalog. An unavailable embedding service or a dimension mismatch produces a warning and leaves local retrieval available.

#### Graph retrieval

After `cw memory ingest`, search expands direct matches by one hop. The graph uses active entity and concept pages. It reads citations from generated bullets above the manual marker. Two pages connect when they cite the same note in the same project. Sharing a project or a filename across projects is insufficient.

```bash
cw memory search PN7220                 # direct results, then related evidence
cw memory search PN7220 --depth 0       # skip graph expansion
cw memory graph PN7220 --depth 2        # trace links through an intermediate page
cw memory graph NFC --limit 4           # up to four additional pages
cw ask "How is PN7220 tested?" --no-graph
```

`graph` starts with exact page titles, falling back to partial titles. `search` also matches fact text and links. Both commands ignore case and accept `--vault DIR`. The default expansion limit is eight pages, adjustable from 1 to 100. Literal matches do not count against it. Additional hybrid results and graph neighbors share the limit. The traversal visits each page once, nearest first. Within each hop, more identical cited bullets rank first, followed by more shared notes. Each result names its parent and one source so you can check the connection. A shared source is a retrieval clue, not proof that two claims imply each other.

When the judge picks an entity or concept in `cw ask`, CrossWeave uses remaining space in the eight-page budget for up to two one-hop evidence excerpts. Each gets its own catalog citation. This adds no model call. `--no-graph` keeps only the original picks. The local graph is rebuilt from the Markdown pages at query time and requires no graph server.

#### Exploring the memory graph

Build the overview and run ingestion first if your vault has no memory pages yet. Use the same `CW_VAULT` for the CLI and web workspace.

```bash
cw wiki --project board
cw memory ingest board
cw web
```

In **记忆图谱**, search the directory by node name, fact or source. Press Enter to center the first result. The type buttons filter the directory. The project selector restricts the graph and evidence to the selected project. Use the depth selector to switch between direct neighbors and two hops.

- Green circles represent entities and amber diamonds represent concepts. The number inside each node counts cited facts. Solid lines indicate a shared fact. Dashed lines indicate a shared note with distinct facts.
- Click a node to inspect its facts and note paths. Double-click it or use **以此节点为中心** to explore its neighborhood. Click a line to inspect the shared evidence.
- Drag the background to pan, use the mouse wheel or zoom controls to change scale, and choose **复位** to reset the viewport. The canvas displays at most ten direct and fourteen second-hop neighbors at once. Use the directory or the neighbor list to reach other nodes.

Refresh after ingestion or rollback. The read-only `/api/memory/graph` endpoint deduplicates cited facts and excludes manual sections and retired pages. Viewing the graph uses local Markdown and requires no judge, embedding service or external graph database.

#### Sorting `_home`

A session started in the home directory carries no project in its path, so its note lands in `_home` — where a Bluetooth bring-up, an apt lock fix and a compliance triage end up side by side, none of them with a project page. `cw note --sort-home` hands the judge every `_home` note not yet looked at (title and gist) together with the vault's projects (each with a few of its note titles), and asks where each belongs: an existing project, a new one named after the product, device or customer the work is about (`Rock 5B`, `CRA`), or `keep` for one-off machine housekeeping. One judge call for all of them; the plan is printed grouped by destination, and nothing moves without a yes (`-y`; `--dry-run` only shows it). A moved note gets the new folder's `project:`, the indexes of both folders are rebuilt, and the new project's page follows with the next upkeep. A note left in `_home` is marked `home_sorted: true` so it is not asked about again until it is rewritten. A note moved here — or by hand in Obsidian — stays put: when its session moves on, the note is rewritten where it now lives, not created again in `_home`; the same holds for topic notes. The daily upkeep runs this on the notes it has just written.

#### The vault's conventions and log

Two files at the vault's root belong to cw. `_schema.md` holds the conventions every generated text follows — notes, topic notes, topic pages, project pages: what to include (paths, commands, versions, decisions with their reasons, pitfalls with their fixes), what to leave out (session IDs, cw's own commands, small talk), one spelling per name, which language. Its text goes into every prompt just before the reply instruction, and where it conflicts with cw's built-in rules it wins, except for the section headings, which cw reads back (`还剩什么` is how it finds open items). It is written with the defaults the first time cw generates something into the vault, so there is a file to edit; until then the defaults apply. `_log.md` gets one line per thing cw generated, in one shape — `## [2026-11-13 09:55] note | board | USB 枚举握手排查 (zcode)` — so `grep '] project |' _log.md` lists every project-page update. A judge that fails writes neither.

A fresh `cw claude|codex|…` and `cw context` start from it: the overview comes first, then the newest notes. The [daily upkeep](#the-daily-upkeep) writes the notes of quiet sessions and updates the pages they put behind, one judge call each.

#### Checking the vault, and asking it

```bash
cw wiki --lint                 # check the vault, write _lint.md
cw wiki --lint -y              # ...and let the judge review each project without asking
cw wiki --lint --no-review     # only the checks that need no judge
cw ask "Rock 5B 蓝牙固件下载要怎么设流控？"   # answer from the vault, citing its pages
cw ask "..." --save            # file the answer into _wiki/answers/
```

`--lint` is the health check of the LLM Wiki pattern. What cw can tell by itself comes first, each with the command that fixes it: project pages behind their notes, topic pages behind their sessions, notes behind their sessions (not counting a session a current topic note speaks for), how many sessions of three turns or more have no note (the tools' own sessions not counted), and links in cw's generated pages that point at no file. Then, after a yes, the judge reads each project's overview page against its newest notes — four projects at a time — for claims that contradict each other, open items or current-state claims a newer note suggests are done, and gaps the notes keep coming back to that the page does not say, each citing the notes. With `CW_LLM_WIKI` set, the report gains an LLM Wiki section: the app's Review queue as it stands — the items still unresolved, contradictions first, each with the pages it touches, read from its API or, when that does not answer, from the project's `.llm-wiki/review.json` — and its pages that may be one thing: names that differ only in case, spaces or hyphens (`devgetter`, `dev-getter`, `DevGetter`), and entity names one word longer than another (`codex` · `codex-cli`; a hint, since `claude` · `claude-desktop` are two things). Merge those in the app and put the one spelling into its `schema.md`, so the next ingest keeps to it. All of it goes into `_lint.md` at the vault's root, rewritten each run; nothing is changed until you run the commands it names.

`cw ask` reads the vault the way the pattern's index is meant to be read: the judge first sees a catalog — one line per project page, topic page, memory page, note and earlier answer, with retrieval suggestions first and a short gist for each — picks up to eight pages, and answers from those alone, citing them as `[E3]`; the sources are listed under the answer with their paths. If nothing fits it says so rather than guess. An answer worth keeping (`--save`, or `y` when it asks) goes into `_wiki/answers/` with its citations as Obsidian links, and from then on it is in the catalog: what was worked out once is not worked out again. Answers are not topic pages — `cw wiki` and its staleness never see them.

The listing marks the sessions a page was built from: `⌗` after the title, next to the `✎` a note would put there; `cw ui`'s preview names the pages. Where `✎` says *this session was written up*, `⌗` says *this session is part of a page* — the difference between what one conversation did and what is known about the topic now.


## Export a conversation to LLM Wiki

An LLM Wiki project is a local knowledge-base folder created in the
[LLM Wiki app](https://github.com/nashsu/llm_wiki), containing `raw/sources/`
and `wiki/`. It is not the app's source-code checkout. Create a project in the
app first, then use its folder as `--llm-wiki`:

```bash
cw export 3 --llm-wiki ~/Documents/my-wiki
cw export zcode <session-id> --llm-wiki ~/Documents/my-wiki
```

The exporter keeps one file per session at
`raw/sources/crossweave/<tool>/<session>/session.md`. Each snapshot carries
its tool, session ID, source directory, content revision, export time, and the
commands for viewing/resuming the original session. It contains saved user and
assistant text, excluding reasoning and tool calls/results.

What a source holds is the session's `cw note` by default (`--content notes`), not its transcript: the note is the conversation already distilled into what was done, why, the commands and paths that worked, the pitfalls and what is left, and a wiki built from it gets a few solid pages per line of work instead of a page for every file name, flag and dead end the transcript passed through. A topic's source is its topic note. A session or topic with no note yet, or one whose sessions moved on after it was written, gets one written first — one judge call each, `--judge` as for `cw note`, four at a time — and the note lands in your vault like any other, so Obsidian and the wiki are fed from the same record. The source's body is the note alone: the `cw show` lines a note carries for Obsidian are left out, and where it came from (tools, date, sessions, `cw resume`) stays in the frontmatter, so the wiki does not mistake the export format for knowledge. A note is rewritten only when its sessions move on, so the source changes, and is re-ingested, less often than a transcript would be. `--content transcript` exports the user and assistant text as described below; both forms use the same path, so switching rewrites a source in place.

Re-exporting the same content leaves the existing file untouched. When the
conversation has changed, cw first copies the file it is about to replace into
its own history under
`~/.cache/crossweave/export-history/<tool>/<session>/<revision>.md`, then swaps
the new content in atomically. That keeps one conversation as one source in
LLM Wiki: earlier revisions never compete with the current one as independent
evidence. Revisions written by older cw versions (`<content-hash>.md` beside
`session.md`) are moved into that history on the next export, so they stop
being ingested as separate sources.

Do not hand-edit `session.md`: the next export archives your edit into the
history and replaces the file. A `session.md` that cw did not write is left
alone and the export fails instead.

A session that belongs to a topic — the sessions you carried on from one
another, joined exactly as [`cw` folds them](#the-same-topic-again) — is not
exported on its own. The whole topic goes in as one source,
`raw/sources/crossweave/topic/<oldest-session>/topic.md`: every member
oldest first, each under its own heading with its `cw show` command, and the
handoff seed that opens a continued session reduced to one line naming the
session above it. Four DevGetter sessions handed between claude and kimi are
one line of work; as four sources the wiki would read them as four witnesses
agreeing with one another. The topic is named by the title most of its
sessions carry (a handoff inherits its source's), so a `/clear` that moved on
to something next to it does not rename the work. `cw export 3` on any member
exports the topic and says so. When a topic is written, every other cw source
for its sessions — one exported alone before it was handed off, or the same
topic filed under a root that is no longer its oldest session — is moved into
the history and out of `raw/sources`. A topic is one file, so a new handoff
re-ingests the whole of it; LLM Wiki splits a long source into chunks for that.

The export itself makes no model or API calls. A changed conversation keeps the
same path, so the app has to re-read the file instead of waiting for a new
source; `--rescan` is how cw asks for that. If the app only imports files it has
not seen before, import the updated Markdown manually. To request a source
rescan through its local API:

```bash
# Enable the API in LLM Wiki Settings → API + MCP. If required, put its token
# in the LLM_WIKI_API_TOKEN environment variable; cw never saves the token.
cw export 3 --llm-wiki ~/Documents/my-wiki --rescan
```

`--api-url` defaults to `http://127.0.0.1:19828` and accepts only loopback
endpoints. Before requesting the rescan, cw matches the selected folder against
`GET /api/v1/projects`; `--project-id` can disambiguate an API project ID. It
then calls `POST /api/v1/projects/<id>/sources/rescan`, following the app's
[local API contract](https://github.com/nashsu/llm_wiki#local-http-api--mcp-server--ai-agent-skill).
An accepted rescan is not confirmation that knowledge pages have finished
generating: check progress in LLM Wiki. If the API is unavailable, the exported
snapshot is retained and the command exits nonzero; retry with `--rescan` after
fixing the connection.

To keep a wiki fed without picking rows one by one, `--all` exports every
local session the way `cw note --all` picks them:

```bash
cw export --all --since 7d --llm-wiki ~/Documents/my-wiki --dry-run   # what would go in
cw export --all --since 7d --llm-wiki ~/Documents/my-wiki --rescan    # export, then one rescan
cw export --all --cwd ~/work/dg3sw --llm-wiki ~/work/dg3sw -y         # one project's sessions only
```

Topics go in as one source each, as above. A topic with a session still live
(written to within the last five minutes) waits until it is quiet; a session
of fewer than three turns that nothing continues is skipped, and so is one a
tool started for itself — a judge run, an approval prompt, a codex review
subagent — and one with no user or assistant text at all (a kimi session of
tool calls alone counts turns but has nothing to say; LLM Wiki still wrote a
page about each). A session with no text drops out of its topic, and if it
went in before this check, its source is moved out of `raw/sources` into the
history. `--since` keeps what was active within a span (`30m`, `12h`, `7d`,
`2w`); `--cwd` keeps what was started in a directory or below it, the current
one when no directory is given. `--older-than` keeps only topics quiet for at
least a span: a session that goes in alone and is then handed off, or
`/clear`'d into a successor, has its source retired and its pages torn down
and rebuilt from the topic, so `--since 7d --older-than 1d` lets work settle
for a day before the wiki builds on it. Both take a topic whole when any of its
sessions qualifies. A source whose content has not changed is left as it is,
so running the same command again writes nothing. `--rescan` is requested
once at the end, whether or not anything changed — that is how a rescan that
failed (a missing token, the app not running) is retried: run the same command
again. LLM Wiki caches ingests by content, so unchanged sources cost nothing.

The export is local and free, but each new or changed source is one ingest
on LLM Wiki's model, so `--all` asks before writing. `-y` skips the question;
without a terminal it cannot be asked, and the command stops unless `-y` is
given. As with a single export, earlier revisions stay in cw's local history
and never reach the wiki as separate sources.

#### The daily upkeep

Nothing has to be run by hand to keep the vault current. An ordinary `cw` — a listing (`cw`, `cw sessions`, `cw full`) or a fresh session (`cw claude`, …) — checks one small state file, and once a day starts the day's upkeep in the background and goes on at once; one stderr line says it started, what it will do and where its log is (`~/.cache/crossweave/daily.log`):

1. **Notes.** Every session or topic that has gone quiet for a day and has no note, or one its sessions have moved on from, gets one — one judge call each, four at a time, the same picking as `cw export --all` (live, short, tool-started and text-less sessions are left out; a handoff chain is one topic). After the recent notes, the upkeep scans older history and fills in missing or stale notes, newest first, with at most **20 historical note attempts per vault per 24 hours** (a whole topic counts as one). Successful notes are skipped on the next run; failed attempts also consume the budget, so an hourly retry after another step fails cannot start another full batch. History uses the same quiet/short/tool-started/text-less filters. Progress is the notes already saved in the vault; the budget is in `daily.json`, and the batch size and remaining backlog are logged in `daily.log`. New notes of sessions started in `~` are then sorted into the projects they are about (`cw note --sort-home`, below), one judge call for all of them.
2. **Project pages.** The project pages those notes put behind are updated (`cw wiki --projects`), each an edit of the page, one judge call.
3. **LLM Wiki**, only with `CW_LLM_WIKI` set: the notes go into it (`cw export --all --older-than 1d --rescan`). The notes are already written, so this step makes no judge calls of its own.

It runs with a vault (`CW_VAULT`, or the default folder once a note is there), an LLM Wiki, or both; the vault is the point and the LLM Wiki an optional reader of it. No daemon, no cron: the upkeep rides on the use you make of cw anyway, so a machine where cw is not used does nothing. Each run reaches back to the last successful one, with the day a topic needs to go quiet on top (seven days the first time, ninety at most), so a fortnight away loses nothing. It runs in the environment of the command that started it, so `CW_VAULT` and the `LLM_WIKI_API_TOKEN` the shell loaded reach it. A run with a failed step — a judge out of credit, the LLM Wiki app closed — still runs the other steps, is named once on the next listing with its reason and the log, and is tried again within the hour. `CW_AUTO=12h` changes the interval, `CW_AUTO=off` stops the upkeep; `CW_LLM_WIKI_EXPORT=off` skips the LLM Wiki step alone. Reading pages back ([Pages from an LLM Wiki](#pages-from-an-llm-wiki)) depends on neither.

The token must match the service at `--api-url`. A separately deployed headless
service can use its startup `LLM_WIKI_API_TOKEN` rather than the desktop app's
stored token. A 401 with a token already supplied means that service rejected it.
Some headless versions do not implement the project-list/source-rescan routes;
a 404 on these routes requires a compatible API or manual import of the saved
Markdown, rather than repeated token changes.

