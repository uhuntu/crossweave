# Web Workspace, Chat & MCP Server

## Local browser workspace

Run `cw web` to start the local GUI and open it in your browser. It listens only
on `http://127.0.0.1:8765`; `cw web --port 9000 --no-open` changes the port and
leaves opening the browser to you. Stop it with Ctrl-C.

Open **记忆图谱** or go directly to [the local memory graph](http://127.0.0.1:8765/#memory) while the server is running. It reads the active entity and concept pages from the same vault as `cw memory ingest`. The external LLM Wiki graph remains a separate view. See [Exploring the memory graph](#exploring-the-memory-graph).

Search and filter sessions on the left, select one to read its saved text, or
export it as Markdown. Sessions from Claude Code, Codex, Kimi, Step, Pi,
ZCode, Agy (Antigravity), and MiniMax Code (`mcode`) have a message box when
their CLI is installed:
each message continues the same saved session in its original directory.
Responses appear as the CLI produces output. Sending can invoke tools and modify
files, just as `cw chat` does. Native permission defaults are preserved; the web
UI cannot answer interactive permission prompts, so operations requiring approval
may be denied. OpenCode remains read-only. OpenCode’s local smoke
test did not persist a discoverable session, so it is not offered for chat yet.
Notes and wiki remain available
through their CLI commands.

The GUI is served by the `cw` binary, with its HTML/CSS/JavaScript built in; no
frontend installation or build is required. Nothing is uploaded for browsing.
Chat uses each tool’s existing provider configuration. Closing the server stops
its running CLI processes. Keep the server terminal open while using the page.

For a continuous terminal conversation, run `cw chat <tool> <session-id-or-prefix>`
with any of the eight chat-capable tools above. Each line starts a headless turn
in the same saved session and its original directory. `/quit`, `/exit`, or
Ctrl-D exits; Ctrl-C at the prompt exits, while Ctrl-C during a turn interrupts
that turn. Each turn starts the tool again, so it has startup overhead.
In `cw ui`, Enter automatically uses this loop when this install is already
known to lack `@zcode/tui`; `/quit` returns to the session list.

Read a saved conversation with `cw show 3` (a row from the last listing) or
`cw show zcode <session-id-or-prefix>`. Terminal output opens in a pager
(press `q` to quit); redirect it with `cw show 3 > session.md` to save Markdown.
New session notes, topic notes, and wiki source lists include `cw show <tool>
<session-id>` commands for checking the original conversation. Existing pages
receive these when regenerated; no model call is needed to view the transcript.

In `cw ui`, select a session and press `v` to view it; quit the pager to
return directly to the same list position.
This shows saved user and assistant text, without reasoning or tool calls/results.
It starts no agent and does not modify the session. Remote rows must be viewed
on the machine holding their transcript.

A zcode row can be a handoff *source* like any other — `cw 3 claude` exports its conversation and continues in Claude Code, which is the way out when a session has grown past what its model can serve. As a *target* it needs the `zcode` CLI on PATH: the CLI seeds one headless `zcode -p` run and resumes the session it persisted (the kimi dance); with only the desktop app installed the command refuses, since the desktop starts no session from a prompt.


## MCP Server (`cw mcp`)

Expose workspace files and session history over Streamable HTTP MCP (with optional OAuth 2.1):

```bash
cw mcp --root /path/to/workspace --port 8788
```

Install and manage `cw mcp` as a user-level background service (Linux `systemd --user` / macOS `launchd`):

```bash
cw mcp service install --root /path/to/workspace --port 8788 --public-url https://your-host.ts.net:8443
cw mcp status                   # shorthand for `cw mcp service status` (same for start/stop/restart/logs/install/uninstall)
cw mcp restart
cw mcp logs -f
cw mcp uninstall                # add --purge to also remove ~/.config/crossweave/mcp.env
```

