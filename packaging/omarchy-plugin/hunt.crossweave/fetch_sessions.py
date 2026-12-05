#!/usr/bin/env python3
"""Fetch recent Crossweave sessions as bounded, validated JSON."""

import json
import os
import re
import sys

MAX_SESSIONS = 7
MAX_TITLE_LEN = 100
MAX_CWD_LEN = 80
MAX_ID_LEN = 64

SAFE_TOOL_RE = re.compile(r"^[a-z0-9_-]{1,24}$")
SAFE_ID_RE = re.compile(r"^[A-Za-z0-9_.:-]{1,64}$")


def _truncate(value: str, limit: int) -> str:
    text = (value or "").replace("\r", " ").replace("\n", " ").strip()
    if len(text) <= limit:
        return text
    return text[: limit - 1] + "…"


def _load_crossweave():
    try:
        from crossweave import search, sessions
        return search, sessions
    except ImportError:
        src_dir = os.path.expanduser("~/work/crossweave/src")
        if os.path.isdir(src_dir) and src_dir not in sys.path:
            sys.path.insert(0, src_dir)
        from crossweave import search, sessions
        return search, sessions


def main() -> int:
    try:
        search, sessions = _load_crossweave()
        candidates = search.gather_candidates(None, show_all=True)
        items = []
        total = 0

        for rec in candidates:
            if rec.get("tool") == "claude" and rec.get("path") and sessions.claude_is_empty(rec["path"]):
                continue
            resolved = sessions.resolve_row(rec)
            if sessions.is_tool_started_row(resolved):
                continue

            r_tool, sid, age, short_id, cwd, title = resolved
            r_tool = (r_tool or "").strip().lower()
            sid = (sid or "").strip()
            if not SAFE_TOOL_RE.match(r_tool) or not SAFE_ID_RE.match(sid):
                continue

            total += 1
            if len(items) < MAX_SESSIONS:
                items.append({
                    "tool": r_tool,
                    "id": sid[:MAX_ID_LEN],
                    "shortId": _truncate(short_id or sid[:8], 16),
                    "when": _truncate(age or "", 24),
                    "cwd": _truncate(cwd or "", MAX_CWD_LEN),
                    "title": _truncate(title or "(untitled)", MAX_TITLE_LEN),
                })

        print(json.dumps({"ok": True, "total": total, "sessions": items}, ensure_ascii=False))
        return 0
    except Exception as exc:
        print(json.dumps({"ok": False, "error": _truncate(str(exc), 160), "total": 0, "sessions": []}))
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
