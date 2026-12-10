"""Reader for Google Antigravity (agy) session store.

Antigravity stores session metadata in a SQLite database at
~/.gemini/antigravity/conversation_summaries.db (`conversation_summaries`
table) and per-session JSONL transcripts at
~/.gemini/antigravity/brain/<conversation_id>/.system_generated/logs/transcript.jsonl.

The database belongs to Antigravity's desktop/CLI runtime, which may be
active while cw reads, so every connection is read-only (`mode=ro`,
per-thread like opencode/zcode), and cw never writes to it.
"""
from datetime import datetime
import json
import ntpath
import os
import re
import sqlite3
import threading
from urllib.parse import unquote, urlparse

from . import common


def _default_dir():
    return os.path.join(common.HOME, ".gemini", "antigravity")


AGY_DIR = _default_dir()
AGY_DB = os.path.join(AGY_DIR, "conversation_summaries.db")
AGY_BRAIN = os.path.join(AGY_DIR, "brain")
AGY_CLI_DIR = os.path.join(common.HOME, ".gemini", "antigravity-cli")
AGY_CLI_DB = os.path.join(AGY_CLI_DIR, "conversation_summaries.db")
AGY_CLI_BRAIN = os.path.join(AGY_CLI_DIR, "brain")
AGY_ACP_DIR = os.path.join(common.HOME, ".gemini", "antigravity-acp")
AGY_ACP_DB = os.path.join(AGY_ACP_DIR, "conversation_summaries.db")
AGY_ACP_BRAIN = os.path.join(AGY_ACP_DIR, "brain")
AGY_TITLES_FILE = os.path.join(common.HOME, ".config", "crossweave", "agy_titles.json")

_USER_REQUEST_RE = re.compile(r"<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>", re.S)
_UNTRUSTED_DATA_RE = re.compile(r"<untrusted_data_[0-9a-f]+\b")
_TRAILING_TAGS_RE = re.compile(
    r"\s*<(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>.*?</(?:ADDITIONAL_METADATA|USER_SETTINGS_CHANGE)>\s*",
    re.S,
)
_ISO_TS_RE = re.compile(
    r"^(\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2})"
    r"(?:\.(\d+))?"
    r"(?:\s*(Z|z|[+-]\d{2}:?\d{2})(?:\s+[A-Za-z][A-Za-z0-9_/+:-]*)?)?$"
)

_local = threading.local()


def _all_bases():
    """Yield (base_dir, extra_home) across desktop, CLI, and ACP stores."""
    yield AGY_DIR, None
    yield AGY_CLI_DIR, None
    yield AGY_ACP_DIR, None
    for home in common.extra_homes():
        for subdir in ("antigravity", "antigravity-cli", "antigravity-acp"):
            yield os.path.join(home, ".gemini", subdir), home


def _all_dbs():
    return [(os.path.join(base, "conversation_summaries.db"), extra) for base, extra in _all_bases()]


def _drop_connection(db=None):
    conns = getattr(_local, "connections", None)
    if not conns:
        return
    keys = [db] if db is not None else list(conns.keys())
    for k in keys:
        entry = conns.pop(k, None)
        if entry is not None:
            try:
                entry[1].close()
            except sqlite3.Error:
                pass


def _connect(db=None):
    db = AGY_DB if db is None else db
    conns = getattr(_local, "connections", None)
    if conns is None:
        conns = {}
        _local.connections = conns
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
        conns[db] = (key, con)
        return con
    except sqlite3.Error:
        return None


def _query_db(db, query, params=()):
    con = _connect(db)
    if con is None:
        return []
    try:
        return con.execute(query, params).fetchall()
    except sqlite3.Error:
        return []


def _query(query, params=()):
    """All rows across primary and extra-home DBs, or [] when missing/unreadable."""
    rows = []
    for db, _extra in _all_dbs():
        rows.extend(_query_db(db, query, params))
    return rows


def _normalize_iso_ts(text):
    """Normalize Go/SQLite ISO-8601 timestamps for Python 3.9/3.10 fromisoformat."""
    m = _ISO_TS_RE.match(text)
    if not m:
        return text[:-1] + "+00:00" if text.endswith(("Z", "z")) else text
    base, frac, tz = m.groups()
    if frac:
        base = f"{base}.{frac[:6].ljust(6, '0')}"
    if tz:
        if tz in ("Z", "z"):
            tz = "+00:00"
        elif ":" not in tz:
            tz = f"{tz[:3]}:{tz[3:]}"
        base = f"{base}{tz}"
    return base


def _ts(value):
    """Parse an ISO-8601 timestamp or numeric epoch into integer seconds."""
    if value is None or value == "":
        return 0
    if isinstance(value, (int, float)):
        return int(value / 1000) if value > 1e12 else int(value)
    if isinstance(value, str):
        text = value.strip()
        if not text:
            return 0
        try:
            dt = datetime.fromisoformat(_normalize_iso_ts(text))
            return int(dt.timestamp())
        except ValueError:
            pass
        try:
            num = float(text)
            return int(num / 1000) if num > 1e12 else int(num)
        except ValueError:
            return 0
    return 0


def _decode_uri(uri):
    """Turn a file:// URI or plain path into a normalized OS path."""
    if not isinstance(uri, str):
        return None
    uri = uri.strip()
    if not uri:
        return None
    if uri.startswith("file://"):
        parsed = urlparse(uri)
        path = unquote(parsed.path or "")
        if len(path) >= 3 and path[0] == "/" and path[1].isalpha() and path[2] == ":":
            path = path[1:]
    else:
        path = uri
    if not path:
        return None
    if len(path) >= 2 and path[0].isalpha() and path[1] == ":":
        return ntpath.normpath(path)
    return os.path.normpath(path) if os.name == "nt" else path


def _workspace_cwd(raw):
    """Extract the primary workspace directory from `workspace_uris`."""
    if not isinstance(raw, str) or not raw.strip():
        return None
    text = raw.strip()
    if text.startswith("["):
        try:
            items = json.loads(text)
        except Exception:
            items = []
        if isinstance(items, list):
            for item in items:
                decoded = _decode_uri(item)
                if decoded:
                    return decoded
        return None
    for part in text.splitlines():
        decoded = _decode_uri(part)
        if decoded:
            return decoded
    return None


def agy_transcript_path(sid):
    """Path to a session's transcript.jsonl, or None if not on disk."""
    if not sid:
        return None
    brain_dirs = [AGY_BRAIN, AGY_CLI_BRAIN, AGY_ACP_BRAIN]
    for base, _ in _all_bases():
        bdir = os.path.join(base, "brain")
        if bdir not in brain_dirs:
            brain_dirs.append(bdir)
    for brain_dir in brain_dirs:
        path = os.path.join(brain_dir, sid, ".system_generated", "logs", "transcript.jsonl")
        if os.path.isfile(path):
            return path
    return None


def _clean_user_text(raw):
    if not isinstance(raw, str):
        return ""
    m = _USER_REQUEST_RE.search(raw)
    if m:
        return m.group(1).strip()
    return _TRAILING_TAGS_RE.sub("", raw).strip()


def _iter_transcript(sid):
    """Yield (role, text, step_dict) for user and planner steps in transcript.jsonl."""
    path = agy_transcript_path(sid)
    if not path:
        return
    for d in common.read_jsonl(path):
        kind = d.get("type")
        if kind == "USER_INPUT":
            yield "user", _clean_user_text(d.get("content", "")), d
        elif kind == "PLANNER_RESPONSE":
            text = d.get("content") if isinstance(d.get("content"), str) else ""
            yield "assistant", text, d


def _tool_call_text(call):
    if not isinstance(call, dict):
        return ""
    name = call.get("name") if isinstance(call.get("name"), str) else ""
    args = call.get("arguments") or call.get("args")
    if isinstance(args, dict):
        cmd = args.get("CommandLine") or args.get("command") or args.get("cmd")
        if isinstance(cmd, str) and cmd.strip():
            return cmd.strip()
    if args in (None, {}, ""):
        return name
    body = args if isinstance(args, str) else json.dumps(args, ensure_ascii=False, default=str)
    return " ".join(p for p in (name, body) if p)[:400]


def _is_approval_prompt(text):
    """True for Antigravity ACP internal safety-evaluation prompts."""
    stripped = text.lstrip()
    return stripped.startswith("Operation: ") and bool(_UNTRUSTED_DATA_RE.search(stripped))


def _first_prompt(sid, preview=None):
    """(genuine_title, fallback) from transcript or DB preview."""
    fallback = None
    for role, text, _ in _iter_transcript(sid):
        if role != "user":
            continue
        if not text.strip():
            continue
        if fallback is None and _is_approval_prompt(text):
            return common.AGY_APPROVAL_SESSION_TITLE, common.AGY_APPROVAL_SESSION_TITLE
        stripped = " ".join(text.split())
        if common.is_image_only(stripped):
            continue
        if fallback is None:
            fallback = stripped[:70]
        if not common._is_injected_or_pasted(text) and not common.is_trivial_title(stripped):
            return stripped[:70], fallback
    if fallback is None and isinstance(preview, str) and preview.strip():
        cleaned = _clean_user_text(preview)
        if _is_approval_prompt(cleaned):
            return common.AGY_APPROVAL_SESSION_TITLE, common.AGY_APPROVAL_SESSION_TITLE
        stripped = " ".join(cleaned.split())
        if stripped:
            fallback = stripped[:70]
            if not common.is_trivial_title(stripped):
                return stripped[:70], fallback
    return None, fallback


def _read_custom_titles():
    data = common.read_json(AGY_TITLES_FILE)
    if not isinstance(data, dict):
        return {}
    return {k: v for k, v in data.items() if isinstance(k, str) and isinstance(v, str) and v.strip()}


def _write_custom_titles(mapping):
    parent = os.path.dirname(AGY_TITLES_FILE)
    os.makedirs(parent, exist_ok=True)
    tmp = f"{AGY_TITLES_FILE}.{os.getpid()}.tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(mapping, fh, ensure_ascii=False, indent=2)
    os.replace(tmp, AGY_TITLES_FILE)


def agy_set_custom_title(sid, title):
    mapping = _read_custom_titles()
    mapping[sid] = title
    _write_custom_titles(mapping)


def agy_clear_custom_title(sid):
    mapping = _read_custom_titles()
    if sid in mapping:
        del mapping[sid]
        _write_custom_titles(mapping)


def agy_has_custom_title(sid):
    return bool(sid) and sid in _read_custom_titles()


def _is_judge_cwd(cwd):
    return bool(cwd) and os.path.basename(os.path.normpath(cwd)).startswith("cw-judge-")


def _row_title(sid, stored, preview=None, custom_titles=None, cwd=None):
    if custom_titles and sid in custom_titles:
        return custom_titles[sid]
    if _is_judge_cwd(cwd):
        return common.JUDGE_SESSION_TITLE
    title = common._as_title(stored)
    if title:
        return title
    genuine, fallback = _first_prompt(sid, preview=preview)
    return common._title_or_placeholder(genuine, fallback)


def _deleted_agy_ids():
    """Session IDs previously removed by `cw delete` (with backups in deleted/)."""
    from . import sessions

    root = os.path.join(os.path.dirname(sessions.LIST_CACHE_FILE), "deleted")
    if not os.path.isdir(root):
        return set()
    ids = set()
    try:
        entries = os.listdir(root)
    except OSError:
        return set()
    for name in entries:
        if not name.startswith("agy-"):
            continue
        manifest = common.read_json(os.path.join(root, name, "manifest.json"))
        if isinstance(manifest, dict) and manifest.get("tool") == "agy":
            sid = manifest.get("id")
            if isinstance(sid, str) and sid:
                ids.add(sid)
    return ids


def _has_local_files(sid, extra_home=None):
    """True if any local session artifact exists on disk for `sid`."""
    if extra_home:
        bases = tuple(
            os.path.join(extra_home, ".gemini", subdir)
            for subdir in ("antigravity", "antigravity-cli", "antigravity-acp")
        )
    else:
        bases = (AGY_DIR, AGY_CLI_DIR, AGY_ACP_DIR)
    for base in bases:
        if (
            os.path.exists(os.path.join(base, "brain", sid))
            or os.path.exists(os.path.join(base, "conversations", f"{sid}.db"))
            or os.path.exists(os.path.join(base, "conversations", f"{sid}.meta"))
            or os.path.exists(os.path.join(base, "annotations", f"{sid}.pbtxt"))
        ):
            return True
    return False


def _acp_bases():
    yield AGY_ACP_DIR, None
    for home in common.extra_homes():
        yield os.path.join(home, ".gemini", "antigravity-acp"), home


def _acp_session_ids(acp_dir):
    """Discover candidate session IDs in an antigravity-acp directory."""
    ids = set()
    brain_dir = os.path.join(acp_dir, "brain")
    if os.path.isdir(brain_dir):
        try:
            for name in os.listdir(brain_dir):
                if name and not name.startswith(".") and os.path.isdir(os.path.join(brain_dir, name)):
                    ids.add(name)
        except OSError:
            pass
    conv_dir = os.path.join(acp_dir, "conversations")
    if os.path.isdir(conv_dir):
        try:
            for name in os.listdir(conv_dir):
                for ext in (".meta", ".db"):
                    if name.endswith(ext):
                        sid = name[: -len(ext)]
                        if sid:
                            ids.add(sid)
        except OSError:
            pass
    return ids


def _acp_meta_cwd(acp_dir, sid):
    meta = common.read_json(os.path.join(acp_dir, "conversations", f"{sid}.meta"))
    if not isinstance(meta, dict):
        return None
    for key in ("cwd", "allowed_tools_workspace"):
        val = meta.get(key)
        decoded = _decode_uri(val) if isinstance(val, str) else None
        if decoded:
            return decoded
    return None


def _acp_transcript_ts(path):
    """Latest timestamp in transcript.jsonl, falling back to file mtime."""
    last_ts = 0
    for d in common.read_jsonl(path):
        ts = _ts(d.get("created_at"))
        if ts > last_ts:
            last_ts = ts
    if last_ts > 0:
        return last_ts
    try:
        return int(os.path.getmtime(path))
    except OSError:
        return 0


def _merge_acp_records(by_id, deleted_ids, custom_titles):
    """Discover sessions in antigravity-acp (which has no conversation_summaries.db)."""
    for acp_dir, extra_home in _acp_bases():
        for sid in _acp_session_ids(acp_dir):
            if sid in deleted_ids and not _has_local_files(sid, extra_home):
                continue
            tpath = os.path.join(acp_dir, "brain", sid, ".system_generated", "logs", "transcript.jsonl")
            if not os.path.isfile(tpath):
                continue
            ts = _acp_transcript_ts(tpath)
            prev = by_id.get(sid)
            if prev is not None:
                if extra_home is not None and not prev.get("extra_home"):
                    continue
                if prev["ts"] >= ts:
                    continue
            cwd = _acp_meta_cwd(acp_dir, sid)
            rec = {
                "tool": "agy",
                "id": sid,
                "ts": ts,
                "path": tpath,
                "cwd": cwd,
                "title": _row_title(sid, None, custom_titles=custom_titles, cwd=cwd),
            }
            if extra_home is not None:
                rec["extra_home"] = extra_home
            by_id[sid] = rec


def agy_light_records(show_all=False):
    """One record per Antigravity conversation. Subagent conversations
    (parent_conversation_id or nesting_depth > 0) are omitted unless --all."""
    custom_titles = _read_custom_titles()
    deleted_ids = _deleted_agy_ids()
    by_id = {}
    sql = (
        "SELECT conversation_id, title, preview, last_modified_time, workspace_uris, "
        "parent_conversation_id, nesting_depth "
        "FROM conversation_summaries"
    )
    for db, extra_home in _all_dbs():
        for sid, title, preview, modified, workspace_uris, parent_id, depth in _query_db(db, sql):
            if not isinstance(sid, str) or not sid:
                continue
            if not show_all and (parent_id or (depth or 0) > 0):
                continue
            if sid in deleted_ids and not _has_local_files(sid, extra_home):
                continue
            ts = _ts(modified)
            prev = by_id.get(sid)
            if prev is not None:
                if extra_home is not None and not prev.get("extra_home"):
                    continue
                if prev["ts"] >= ts:
                    continue
            cwd = _workspace_cwd(workspace_uris)
            rec = {
                "tool": "agy",
                "id": sid,
                "ts": ts,
                "path": agy_transcript_path(sid),
                "cwd": cwd,
                "title": _row_title(
                    sid, title, preview=preview, custom_titles=custom_titles, cwd=cwd,
                ),
            }
            if extra_home is not None:
                rec["extra_home"] = extra_home
            by_id[sid] = rec
    _merge_acp_records(by_id, deleted_ids, custom_titles)
    return list(by_id.values())


def agy_resolve(prefix):
    deleted_ids = _deleted_agy_ids()
    ids = []
    for db, extra_home in _all_dbs():
        for (sid,) in _query_db(db, "SELECT conversation_id FROM conversation_summaries"):
            if not isinstance(sid, str) or not sid.startswith(prefix):
                continue
            if sid in deleted_ids and not _has_local_files(sid, extra_home):
                continue
            ids.append(sid)
    for acp_dir, extra_home in _acp_bases():
        for sid in _acp_session_ids(acp_dir):
            if not sid.startswith(prefix):
                continue
            if sid in deleted_ids and not _has_local_files(sid, extra_home):
                continue
            tpath = os.path.join(acp_dir, "brain", sid, ".system_generated", "logs", "transcript.jsonl")
            if os.path.isfile(tpath):
                ids.append(sid)
    return sorted(set(ids))


def agy_session_cwd(sid):
    for (workspace_uris,) in _query(
            "SELECT workspace_uris FROM conversation_summaries WHERE conversation_id = ?", (sid,)):
        return _workspace_cwd(workspace_uris)
    for acp_dir, _ in _acp_bases():
        cwd = _acp_meta_cwd(acp_dir, sid)
        if cwd:
            return cwd
    return None


def agy_is_cli_session(sid):
    """True when `sid` has a trajectory store in `AGY_CLI_DIR/conversations`."""
    if not sid:
        return False
    conv_dir = os.path.join(AGY_CLI_DIR, "conversations")
    return any(
        os.path.isfile(os.path.join(conv_dir, f"{sid}{ext}"))
        for ext in (".db", ".pb")
    )


def agy_session_turns(sid):
    """User turn count from transcript.jsonl, falling back to DB step_count."""
    path = agy_transcript_path(sid)
    if path:
        turns = sum(1 for role, text, _ in _iter_transcript(sid)
                    if role == "user" and text.strip())
        return turns or None
    rows = _query(
        "SELECT step_count FROM conversation_summaries WHERE conversation_id = ?", (sid,))
    if rows and isinstance(rows[0][0], int) and rows[0][0] > 0:
        return rows[0][0]
    return None


def agy_handoff_messages(sid):
    """Every user and assistant message as (role, text), in order."""
    messages = []
    for role, text, _ in _iter_transcript(sid):
        if text.strip():
            messages.append((role, text))
    return messages


def _all_texts(sid, with_tool_output=False):
    texts = []
    for role, text, d in _iter_transcript(sid):
        if role == "user":
            if text.strip():
                texts.append(text)
            continue
        if text.strip():
            texts.append(text)
        thinking = d.get("thinking")
        if isinstance(thinking, str) and thinking.strip():
            texts.append(thinking[:400])
        for call in common.list_field(d, "tool_calls"):
            call_text = _tool_call_text(call)
            if call_text:
                texts.append(call_text)
    if not texts and with_tool_output:
        for (title, preview) in _query(
                "SELECT title, preview FROM conversation_summaries WHERE conversation_id = ?",
                (sid,)):
            for val in (title, preview):
                if isinstance(val, str) and val.strip():
                    texts.append(val)
    return texts


def agy_snippet(sid, max_messages=12, max_chars=800):
    texts = [" ".join(t.split()) for t in _all_texts(sid)]
    texts = [t for t in texts if t]
    return common.join_with_fair_budget(common.sample_stride(texts, max_messages), max_chars)


def agy_contains(sid, pattern):
    return any(pattern.search(text) for text in _all_texts(sid, with_tool_output=True))


def agy_last_message(sid):
    last = None
    for _, text, _ in _iter_transcript(sid):
        if not text.strip():
            continue
        if common.is_image_only(text) or common._is_injected_or_pasted(text):
            continue
        last = text
    return last


def agy_first_user_text(sid):
    for role, text, _ in _iter_transcript(sid):
        if role == "user" and text.strip():
            return text
    return ""


def agy_schema():
    """'v1' when conversation_summaries exists, None if unreadable, '' otherwise."""
    con = _connect()
    if con is None:
        return None
    try:
        names = {row[0] for row in con.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table'")}
    except sqlite3.Error:
        return None
    return "v1" if "conversation_summaries" in names else ""
