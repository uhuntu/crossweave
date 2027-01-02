#!/usr/bin/env python3
"""Fetch recent Crossweave sessions as bounded, validated JSON.

Runs `cw sessions --json --limit all`, which prints the machine-readable
listing and leaves ~/.cache/crossweave/last_list.json untouched.
"""

import json
import os
import re
import shutil
import subprocess

MAX_SESSIONS = 7
MAX_TITLE_LEN = 100
MAX_CWD_LEN = 80
MAX_ID_LEN = 64

SAFE_TOOL_RE = re.compile(r"^[a-z0-9_-]{1,24}$")
SAFE_ID_RE = re.compile(r"^[A-Za-z0-9_.:-]{1,64}$")


def _truncate(value, limit):
    text = (value if isinstance(value, str) else "").replace("\r", " ").replace("\n", " ").strip()
    if len(text) <= limit:
        return text
    return text[: limit - 1] + "…"


def _cw_binary():
    found = shutil.which("cw")
    if found:
        return found
    fallback = os.path.expanduser("~/.local/bin/cw")
    if os.access(fallback, os.X_OK):
        return fallback
    raise RuntimeError("cw not found on PATH or in ~/.local/bin")


def _list_sessions():
    env = dict(os.environ, CW_AUTO="off", NO_COLOR="1")
    proc = subprocess.run(
        [_cw_binary(), "sessions", "--json", "--limit", "all"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        env=env,
        timeout=60,
        check=True,
    )
    rows = json.loads(proc.stdout.decode("utf-8") or "[]")
    return rows if isinstance(rows, list) else []


def main() -> int:
    try:
        items = []
        total = 0
        for row in _list_sessions():
            if not isinstance(row, dict) or row.get("machine"):
                continue
            tool = _truncate(row.get("tool"), 24).lower()
            sid = _truncate(row.get("id"), 200)
            if not SAFE_TOOL_RE.match(tool) or not SAFE_ID_RE.match(sid):
                continue

            total += 1
            if len(items) < MAX_SESSIONS:
                items.append({
                    "tool": tool,
                    "id": sid[:MAX_ID_LEN],
                    "shortId": _truncate(sid[:8], 16),
                    "when": _truncate(row.get("when"), 24),
                    "cwd": _truncate(row.get("cwd"), MAX_CWD_LEN),
                    "title": _truncate(row.get("title") or "(untitled)", MAX_TITLE_LEN),
                })

        print(json.dumps({"ok": True, "total": total, "sessions": items}, ensure_ascii=False))
        return 0
    except Exception as exc:
        print(json.dumps({"ok": False, "error": _truncate(str(exc), 160), "total": 0, "sessions": []}))
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
