"""Reader for MiniMax Code's session store: the runtime data directory at
~/.minimax (a profile keeps its own at ~/.minimax-<name>), read-only.

Every session is a dated directory under `v2/sessions/<YYYY>/<MM>/<DD>/`,
named `<HH-MM-SS-mmm>-session_<base64url id>`, holding `manifest.json`
(schemaVersion, sessionId, createdAtMs, updatedAtMs, paths) and
`messages.jsonl` -- one JSON line per message:

    {"message_id": ..., "turn_id": ..., "message": {
        "role": "user" | "assistant" | "toolResult",
        "content": [{"type": "text", "text": ...},
                    {"type": "thinking", "thinking": ...},
                    {"type": "toolCall", "id": ..., "name": ..., "arguments": {...}},
                    {"type": "image", "data": ..., "mimeType": ...}],
        "timestamp": <epoch ms>, ...}}

The transcript alone does not say where a session happened or what it is
called: the title and the workspace live in the runtime's own state database,
`v2/sqlite/runtime-state.sqlite`, table `local_runtime_sessions`
(session_id, title, workspace_dir, created_at_ms, updated_at_ms, archived,
visibility, session_kind, parent_session_id, history_relative_dir). This
reader joins the two when the database is readable and falls back to the
files alone when it is not -- a title from the first genuine prompt, a
timestamp from the manifest, and no cwd at all.

Nothing here writes. The store belongs to a live runtime: the SQLite
connection is opened `mode=ro` (never created, never checkpointed, no lock
the app could trip over), and the session files are only ever read. That is
also why `cw rename` and `cw delete` refuse mcode rows -- the only title
field sits in the runtime's database, and a session directory the runtime is
still writing must not be moved or removed underneath it.

`mcode --session <id>` reopens a session in the TUI and `mcode exec
--session <id>` runs one prompt in it, so resume needs nothing from this
module beyond the id -- and `mcode [prompt]` takes a bare positional prompt,
which makes it an ordinary handoff target.
"""
import base64
import json
import os
import re
import shutil
import sqlite3
import threading

from . import common


# The default profile's data directory. `--profile <name>` puts a second one
# beside it at ~/.minimax-<name>; both are read, and so is the same path under
# any configured extra home.
MCODE_HOME = os.path.join(common.HOME, ".minimax")

MESSAGES_FILE = "messages.jsonl"
MANIFEST_FILE = "manifest.json"

# `<HH-MM-SS-mmm>-session_<base64url of the session id>` -- the id is only
# read from here when a manifest is missing or unreadable.
SESSION_DIR_RE = re.compile(r"^\d{2}-\d{2}-\d{2}-\d{3}-session_([A-Za-z0-9_-]+)$")

# How far the title fallback looks into a conversation before giving up: the
# opening is where a request would be.
TITLE_SCAN_MESSAGES = 50

# Per-thread read-only handles to the state database, revalidated by
# (path, dev, ino) on every take -- sqlite3 refuses a connection on any
# thread but the one that opened it, and a store replaced underneath should
# be reconnected rather than served from the old file.
_local = threading.local()


def _roots():
    """(data directory, extra home or None) for every store to read.

    The default profile first, then any `~/.minimax-<name>` profile beside
    it, then the same path under each configured extra home. A directory
    that does not exist is still yielded -- the readers treat an absent
    store as an empty one, and the caller needs no special case."""
    roots = [(MCODE_HOME, None)]
    # Profiles are siblings of the default directory, named after it -- so
    # they are found relative to MCODE_HOME rather than by scanning the home
    # directory, and a reader pointed somewhere else (a test's tmp dir, a
    # relocated store) never picks up the machine's own profiles.
    parent = os.path.dirname(MCODE_HOME)
    prefix = os.path.basename(MCODE_HOME) + "-"
    try:
        names = sorted(os.listdir(parent))
    except OSError:
        names = []
    for name in names:
        if not name.startswith(prefix):
            continue
        path = os.path.join(parent, name)
        if os.path.isdir(path):
            roots.append((path, None))
    for home in common.extra_homes():
        roots.append((os.path.join(home, ".minimax"), home))
    return roots


def _state_db(root):
    return os.path.join(root, "v2", "sqlite", "runtime-state.sqlite")


def _drop_connection(db):
    conns = getattr(_local, "connections", None)
    if not conns:
        return
    entry = conns.pop(db, None)
    if entry is not None:
        try:
            entry[1].close()
        except sqlite3.Error:
            pass


def _connect(db):
    """A read-only connection to a state database, or None when there is
    nothing to read.

    `mode=ro` never creates the file and never writes -- not even the WAL
    checkpoint a read-write connection would perform -- which is what
    sharing a database with a running app requires. The backslash swap
    keeps the URI legal on Windows."""
    conns = getattr(_local, "connections", None)
    if conns is None:
        conns = {}
        _local.connections = conns
    if not os.path.isfile(db):
        _drop_connection(db)
        return None
    try:
        st = os.stat(db)
    except OSError:
        _drop_connection(db)
        return None
    key = (db, st.st_dev, st.st_ino)
    cached = conns.get(db)
    if cached is not None and cached[0] == key:
        return cached[1]
    _drop_connection(db)
    try:
        con = sqlite3.connect("file:%s?mode=ro" % db.replace("\\", "/"), uri=True)
    except sqlite3.Error:
        return None
    conns[db] = (key, con)
    return con


_SESSION_COLUMNS = ("session_id", "title", "workspace_dir", "created_at_ms", "updated_at_ms",
                    "archived", "visibility", "session_kind", "parent_session_id")


def _session_rows(root):
    """{session id: row dict} from a state database, or {} when it is
    missing, locked, or of a schema this reader does not know.

    A future runtime that renames a column is a store this reader cannot
    see -- the same treatment an absent store gets, not a traceback over
    every command at once."""
    con = _connect(_state_db(root))
    if con is None:
        return {}
    try:
        rows = con.execute("SELECT %s FROM local_runtime_sessions" % ", ".join(_SESSION_COLUMNS)).fetchall()
    except sqlite3.Error:
        return {}
    out = {}
    for row in rows:
        record = dict(zip(_SESSION_COLUMNS, row))
        sid = record.get("session_id")
        if isinstance(sid, str) and sid:
            out[sid] = record
    return out


def mcode_has_custom_title(sid):
    """True when `sid` carries `titleSource == 'manual'` in `extra_data_json`."""
    if not sid:
        return False
    for root, _extra in _roots():
        con = _connect(_state_db(root))
        if con is None:
            continue
        try:
            row = con.execute(
                "SELECT extra_data_json FROM local_runtime_sessions WHERE session_id = ?",
                (sid,),
            ).fetchone()
        except sqlite3.Error:
            continue
        if row is None:
            continue
        raw = row[0]
        if isinstance(raw, str) and raw.strip():
            try:
                extra = json.loads(raw)
            except Exception:
                extra = None
            if isinstance(extra, dict) and extra.get("titleSource") == "manual":
                return True
    return False


def _epoch(ms):
    """The store keeps times as epoch milliseconds; the listing works in
    seconds. A missing or unparseable stamp reads as 0, which
    `relative_time` renders as "?"."""
    try:
        return int((ms or 0) / 1000)
    except (TypeError, ValueError):
        return 0


def _id_from_dir_name(sdir):
    """The session id encoded in a session directory's name, or None.

    The suffix is the id (`mvs_<hex>`) in unpadded base64url."""
    m = SESSION_DIR_RE.match(os.path.basename(sdir))
    if not m:
        return None
    token = m.group(1)
    padded = token + "=" * (-len(token) % 4)
    try:
        decoded = base64.urlsafe_b64decode(padded.encode("ascii")).decode("utf-8")
    except (ValueError, UnicodeDecodeError):
        return None
    return decoded or None


def _manifest(sdir):
    manifest = common.read_json(os.path.join(sdir, MANIFEST_FILE))
    return manifest if isinstance(manifest, dict) else {}


def _session_dirs(root):
    """Every session directory of one data directory, oldest name first.

    A directory counts when it holds a manifest or carries the runtime's own
    `<HH-MM-SS-mmm>-session_<id>` name -- globbing manifests alone made a
    session whose manifest was never written (or was lost) invisible, even
    though its transcript and its id were both still on disk."""
    import glob
    base = os.path.join(root, "v2", "sessions")
    dirs = []
    for path in glob.glob(os.path.join(base, "*", "*", "*", "*")):
        if not os.path.isdir(path):
            continue
        name = os.path.basename(path)
        if os.path.isfile(os.path.join(path, MANIFEST_FILE)) or SESSION_DIR_RE.match(name):
            dirs.append(path)
    return sorted(dirs)


def mcode_messages_path(sdir):
    """The transcript file of a session directory."""
    return os.path.join(sdir, MESSAGES_FILE)


def _messages(path):
    """Each message object of a transcript, in file order.

    A line whose `message` is missing or not an object is skipped, the way
    every reader here skips a line it cannot parse."""
    for d in common.read_jsonl(path):
        if not isinstance(d, dict):
            continue
        message = d.get("message")
        if isinstance(message, dict):
            yield message


def mcode_tool_call_text(block):
    """Human-meaningful text of a toolCall block: the tool name and its
    arguments. A term often appears only inside a call's arguments, which is
    why the snippet and the literal scan both reach into them."""
    name = block.get("name") if isinstance(block.get("name"), str) else ""
    arguments = block.get("arguments")
    if isinstance(arguments, str):
        body = arguments
    elif isinstance(arguments, (dict, list)):
        body = json.dumps(arguments, ensure_ascii=False, default=str)
    else:
        body = ""
    return " ".join(piece for piece in (name, body) if piece)[:400]


def mcode_record_texts(entry, with_tool_output=False, with_thinking=False):
    """Every text one transcript line offers: what was said, what a tool
    call carried, and -- when asked for -- what it returned and what the
    model thought.

    `with_tool_output` is the literal scan's setting (a term may appear only
    in a result); the snippet reader leaves both off, because thinking runs
    long and a result is not what a session was about."""
    if not isinstance(entry, dict):
        return []
    message = entry.get("message")
    if not isinstance(message, dict):
        return []
    role = message.get("role")
    if role not in ("user", "assistant", "toolResult"):
        return []
    if role == "toolResult" and not with_tool_output:
        return []
    texts = []
    for block in common.list_field(message, "content"):
        if not isinstance(block, dict):
            continue
        btype = block.get("type")
        if btype == "text":
            text = common.block_text(block)
            if isinstance(text, str) and text.strip():
                texts.append(text)
        elif btype == "thinking" and with_thinking:
            thinking = block.get("thinking")
            if isinstance(thinking, str) and thinking.strip():
                texts.append(thinking)
        elif btype == "toolCall":
            text = mcode_tool_call_text(block)
            if text:
                texts.append(text)
    return texts


def _message_text(message):
    """What a user or assistant message said -- its text blocks joined, or
    "" when it carried none (a pure tool call, a captionless screenshot)."""
    texts = [common.block_text(b) for b in common.list_field(message, "content")
             if isinstance(b, dict) and b.get("type") == "text"]
    return "\n\n".join(t for t in texts if isinstance(t, str) and t.strip())


def _first_prompt(path):
    """(genuine_title, first_prompt_at_all) from a session's user messages.

    The runtime titles its own sessions, so this is only the fallback for a
    row whose stored title is missing or blank -- but the fallback then has
    to be as good as the other tools': injected reminders, pasted
    transcripts and captionless screenshots name nothing."""
    fallback = None
    title = None
    for i, message in enumerate(_messages(path)):
        if i >= TITLE_SCAN_MESSAGES or (title is not None and fallback is not None):
            break
        if message.get("role") != "user":
            continue
        text = _message_text(message)
        if not text.strip():
            continue
        stripped = " ".join(text.split())
        if common.is_image_only(stripped) or common._is_injected_or_pasted(text):
            continue
        if fallback is None:
            fallback = stripped[:70]
        if title is None and not common.is_trivial_title(stripped):
            title = stripped[:70]
    return title, fallback


def mcode_title(path, stored=None):
    """The stored title when it is a real one, else the first genuine
    prompt, else the placeholder every tool's untitled row shows."""
    title = common._as_title(stored)
    if title:
        return title
    genuine, fallback = _first_prompt(path)
    return common._title_or_placeholder(genuine, fallback)


def _is_hidden(row):
    """True for a session the listing leaves out unless --all asks for it:
    an archived one, a subagent's, or one the runtime keeps out of its own
    list. An empty row (no state database) is visible -- the files alone
    cannot say otherwise."""
    if not row:
        return False
    if row.get("archived"):
        return True
    if row.get("parent_session_id"):
        return True
    kind = row.get("session_kind")
    if isinstance(kind, str) and kind and kind != "conversation":
        return True
    visibility = row.get("visibility")
    if isinstance(visibility, str) and visibility and visibility != "visible":
        return True
    return False


def mcode_light_records(show_all=False):
    """One record per MiniMax Code session, newest write winning per id.

    A session with no user message at all is left out, the way claude's
    empty sessions and kiro's are. Archived sessions, subagent runs and
    anything the runtime hides appear only under --all."""
    by_id = {}
    for root, extra_home in _roots():
        rows = _session_rows(root)
        for sdir in _session_dirs(root):
            messages = mcode_messages_path(sdir)
            if not os.path.isfile(messages):
                continue
            manifest = _manifest(sdir)
            sid = manifest.get("sessionId")
            if not isinstance(sid, str) or not sid:
                sid = _id_from_dir_name(sdir)
            if not sid:
                continue
            row = rows.get(sid) or {}
            if not show_all and _is_hidden(row):
                continue
            try:
                mtime = os.path.getmtime(messages)
            except OSError:
                continue
            ts = _epoch(row.get("updated_at_ms")) or _epoch(manifest.get("updatedAtMs")) or int(mtime)
            started = (_epoch(row.get("created_at_ms")) or _epoch(manifest.get("createdAtMs"))
                       or int(mtime))
            prev = by_id.get(sid)
            if prev is not None:
                if extra_home is not None and not prev.get("extra_home"):
                    continue
                if prev["ts"] >= ts:
                    continue
            title = common._as_title(row.get("title"))
            if not title and _first_prompt(messages)[1] is None:
                continue  # nothing was ever asked: not a session to list
            cwd = row.get("workspace_dir")
            rec = {
                "tool": "mcode", "id": sid,
                "ts": ts,
                "started": started,
                "path": sdir,
                "cwd": cwd if isinstance(cwd, str) and cwd else None,
                "title": mcode_title(messages, row.get("title")),
            }
            if extra_home is not None:
                rec["extra_home"] = extra_home
            by_id[sid] = rec
    return list(by_id.values())


def mcode_resolve(prefix):
    """Sorted full session ids that start with `prefix`. A bare hex prefix
    also matches the `mvs_` form the ids carry."""
    ids = [r["id"] for r in mcode_light_records(show_all=True)]
    matches = [i for i in ids if i.startswith(prefix)]
    if not matches and not prefix.startswith("mvs_"):
        matches = [i for i in ids if i.startswith("mvs_" + prefix)]
    return sorted(set(matches))


def mcode_session_dir(sid):
    for r in mcode_light_records(show_all=True):
        if r["id"] == sid:
            return r["path"]
    return None


def mcode_session_cwd(sid):
    for r in mcode_light_records(show_all=True):
        if r["id"] == sid:
            return r.get("cwd")
    return None


def mcode_session_turns(sdir):
    """How many user messages the transcript holds, or None when it holds
    none -- an empty count and an uncountable file render the same way.

    Counted with a byte marker over raw lines rather than json.loads per
    record, because this runs for every row printed; a message that merely
    quotes the marker is the price of not parsing, as it is for the other
    file-backed tools."""
    path = mcode_messages_path(sdir) if sdir else None
    if not path:
        return None
    marker = b'"role":"user"'
    turns = 0
    try:
        with open(path, "rb") as fh:
            for line in fh:
                if marker in line:
                    turns += 1
    except OSError:
        return None
    return turns or None


def mcode_handoff_messages(sdir):
    """Every user and assistant message of a session, in order, as the
    (role, text) pairs a handoff export is built from.

    Tool calls, their results and the model's thinking are left out, so the
    export is what was said rather than everything that happened -- the same
    line step's and claude's exporters hold."""
    path = mcode_messages_path(sdir)
    messages = []
    for message in _messages(path):
        role = message.get("role")
        if role not in ("user", "assistant"):
            continue
        text = _message_text(message)
        if text.strip():
            messages.append((role, text))
    return messages


def mcode_snippet(sdir, max_messages=12, max_chars=800):
    """Longer excerpt than a title, for `cw search`: sampled evenly across
    the conversation (common.sample_stride -- first-N is not enough), what
    was said plus what tool calls carried, thinking and results left out."""
    texts = []
    for entry in common.read_jsonl(mcode_messages_path(sdir)):
        for text in mcode_record_texts(entry):
            flat = " ".join(text.split())
            if flat:
                texts.append(flat)
    return common.join_with_fair_budget(common.sample_stride(texts, max_messages), max_chars)


def _tail_lines(path, window=262144):
    """The last `window` bytes of a transcript, as complete lines, newest
    first. A line cut by the seek fails to parse and the caller keeps walking
    backwards, the same tolerance the forward readers have."""
    try:
        with open(path, "rb") as fh:
            fh.seek(max(0, os.fstat(fh.fileno()).st_size - window))
            chunk = fh.read()
    except OSError:
        return []
    return [line for line in reversed(chunk.split(b"\n")) if line.strip()]


def mcode_last_message(sdir):
    """What the session ended on: the last thing anyone actually said.

    Walks backwards past tool calls, tool results, thinking and injected
    reminders to the newest text either party spoke -- the same filters the
    other readers apply."""
    path = mcode_messages_path(sdir)
    for raw in _tail_lines(path):
        try:
            d = json.loads(raw.decode("utf-8", "replace"))
        except Exception:
            continue
        if not isinstance(d, dict):
            continue
        message = d.get("message")
        if not isinstance(message, dict) or message.get("role") not in ("user", "assistant"):
            continue
        text = _message_text(message)
        if not text.strip():
            continue
        if common.is_image_only(text) or common._is_injected_or_pasted(text):
            continue
        return text
    return None


def mcode_cli_on_path():
    """True when the `mcode` terminal CLI is on PATH -- the thing that
    resumes a session by id and starts one from a prompt."""
    return shutil.which("mcode") is not None
