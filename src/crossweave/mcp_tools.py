"""Read-only filesystem and crossweave session tools for cw mcp."""

from __future__ import annotations

import os
import re
from pathlib import Path

from . import search, sessions

IGNORED_DIRS = frozenset({
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    "dist",
    "build",
    ".dart_tool",
})

SENSITIVE_FILENAMES = frozenset({
    ".env",
    ".env.local",
    ".env.production",
    ".env.development",
    "id_rsa",
    "id_ed25519",
})

SENSITIVE_SUFFIXES = (".pem", ".key", ".p12", ".pfx", ".jks", ".keystore")

MAX_FILE_BYTES = 512 * 1024
MAX_LINES_PER_READ = 400


def _is_sensitive_path(path: Path) -> bool:
    name = path.name.lower()
    if name in SENSITIVE_FILENAMES or name.startswith(".env."):
        return True
    if name.endswith(SENSITIVE_SUFFIXES):
        return True
    return ".ssh" in path.parts


def resolve_safe_path(root: Path, user_path: str) -> Path:
    """Resolve user_path under root using realpath; raise ValueError on escape or sensitive target."""
    root_real = root.resolve(strict=True)
    candidate = Path(os.path.realpath(root_real / user_path))
    try:
        candidate.relative_to(root_real)
    except ValueError as exc:
        raise ValueError(f"Access denied: path escapes root directory ({user_path})") from exc
    if _is_sensitive_path(candidate):
        raise ValueError(f"Access denied: sensitive credential file ({candidate.name})")
    return candidate


def _slice_lines(text: str, label: str, start_line: int, end_line: int) -> str:
    all_lines = text.splitlines()
    total = len(all_lines)
    if total == 0:
        return f"{label} (empty)"
    start = max(1, start_line)
    end = min(total, max(start, end_line))
    if end - start + 1 > MAX_LINES_PER_READ:
        end = start + MAX_LINES_PER_READ - 1
    numbered = [f"{idx}: {all_lines[idx - 1]}" for idx in range(start, end + 1)]
    return f"--- {label} (lines {start}-{end} of {total}) ---\n" + "\n".join(numbered)


def list_dir(root: Path, path: str = ".", max_depth: int = 2) -> str:
    """List directory contents up to max_depth (1..4), filtering ignored directories."""
    target = resolve_safe_path(root, path)
    if not target.is_dir():
        raise ValueError(f"Not a directory: {path}")

    depth_limit = max(1, min(max_depth, 4))
    lines: list[str] = []
    max_entries = 300
    root_real = root.resolve()

    def walk(current: Path, prefix: str, depth: int) -> None:
        if len(lines) >= max_entries:
            return
        try:
            entries = sorted(current.iterdir(), key=lambda p: (not p.is_dir(), p.name.lower()))
        except PermissionError:
            lines.append(f"{prefix}[permission denied]")
            return
        for entry in entries:
            if len(lines) >= max_entries:
                lines.append(f"{prefix}... (truncated at {max_entries} entries)")
                return
            if _is_sensitive_path(entry):
                continue
            if entry.is_symlink():
                try:
                    Path(os.path.realpath(entry)).relative_to(root_real)
                except ValueError:
                    continue
            if entry.is_dir():
                if entry.name in IGNORED_DIRS:
                    continue
                lines.append(f"{prefix}{entry.name}/")
                if depth < depth_limit:
                    walk(entry, prefix + "  ", depth + 1)
            else:
                lines.append(f"{prefix}{entry.name} ({entry.stat().st_size} B)")

    rel = target.relative_to(root_real)
    header = "." if str(rel) == "." else str(rel)
    lines.append(f"{header}/")
    walk(target, "  ", 1)
    return "\n".join(lines)


def read_file(root: Path, path: str, start_line: int = 1, end_line: int = 200) -> str:
    """Read a UTF-8 text file by 1-based inclusive line range."""
    target = resolve_safe_path(root, path)
    if not target.is_file():
        raise ValueError(f"Not a file: {path}")
    size = target.stat().st_size
    if size > MAX_FILE_BYTES:
        raise ValueError(f"File too large ({size} bytes; max {MAX_FILE_BYTES} bytes)")
    raw = target.read_bytes()
    if b"\x00" in raw[:4096]:
        raise ValueError("Binary file cannot be read as text")
    return _slice_lines(raw.decode("utf-8", errors="replace"), path, start_line, end_line)


def search_text(root: Path, pattern: str, path: str = ".", max_results: int = 50) -> str:
    """Search for a regex pattern in UTF-8 text files under path."""
    target = resolve_safe_path(root, path)
    try:
        regex = re.compile(pattern)
    except re.error as exc:
        raise ValueError(f"Invalid regex pattern: {exc}") from exc

    limit = max(1, min(max_results, 100))
    matches: list[str] = []
    root_real = root.resolve()

    def scan_file(file_path: Path) -> None:
        if len(matches) >= limit or _is_sensitive_path(file_path):
            return
        try:
            if file_path.stat().st_size > MAX_FILE_BYTES:
                return
            raw = file_path.read_bytes()
        except OSError:
            return
        if b"\x00" in raw[:4096]:
            return
        rel = file_path.relative_to(root_real)
        for line_no, line in enumerate(raw.decode("utf-8", errors="replace").splitlines(), start=1):
            if regex.search(line):
                matches.append(f"{rel}:{line_no}: {line[:240]}")
                if len(matches) >= limit:
                    return

    if target.is_file():
        scan_file(target)
    elif target.is_dir():
        for dirpath, dirnames, filenames in os.walk(target):
            dirnames[:] = sorted(d for d in dirnames if d not in IGNORED_DIRS)
            for fname in sorted(filenames):
                if len(matches) >= limit:
                    break
                candidate = Path(dirpath) / fname
                if candidate.is_symlink():
                    try:
                        Path(os.path.realpath(candidate)).relative_to(root_real)
                    except ValueError:
                        continue
                scan_file(candidate)
            if len(matches) >= limit:
                break
    else:
        raise ValueError(f"Path not found: {path}")

    if not matches:
        return f"No matches found for /{pattern}/ in {path}"
    if len(matches) >= limit:
        matches.append(f"... (stopped at {limit} matches)")
    return "\n".join(matches)


def list_sessions(
    tool: str | None = None,
    query: str | None = None,
    limit: int = 30,
    show_all: bool = False,
) -> str:
    """List or filter local coding-agent sessions with resolved titles and paths."""
    tool_filter = tool.strip().lower() if tool else None
    if tool_filter and tool_filter not in sessions.TOOLS:
        raise ValueError(f"Unknown tool {tool!r}; expected one of {', '.join(sessions.TOOLS)}")

    candidates = search.gather_candidates(tool_filter, show_all=show_all)
    q = query.strip().lower() if query else ""
    max_rows = max(1, min(limit, 200))

    rows: list[str] = []
    for rec in candidates:
        if not show_all and rec["tool"] == "claude" and rec.get("path") and sessions.claude_is_empty(rec["path"]):
            continue
        resolved = sessions.resolve_row(rec)
        if not show_all and sessions.is_tool_started_row(resolved):
            continue
        r_tool, sid, age, _short_id, cwd, title = resolved
        if q:
            haystack = f"{r_tool}\n{title}\n{cwd}\n{sid}".lower()
            if q not in haystack:
                snippet = (search.snippet_for(rec) or "").lower()
                if q not in snippet:
                    continue
        rows.append(f"[{r_tool}] {sid} | {age} | {cwd or '-'} | {title or '(untitled)'}")
        if len(rows) >= max_rows:
            break

    if not rows:
        return "No matching sessions found."
    return "\n".join(rows)


def read_session(
    tool: str,
    session_id: str,
    start_line: int = 1,
    end_line: int = 200,
) -> str:
    """Read a local session transcript by tool name and session ID (or unique prefix)."""
    t = tool.strip().lower()
    if t not in sessions.ID_RESOLVERS or t not in sessions.TOOLS:
        raise ValueError(f"Unknown tool {tool!r}; expected one of {', '.join(sessions.TOOLS)}")

    hits = sessions.ID_RESOLVERS[t](session_id.strip())
    if not hits:
        raise ValueError(f"No {t} session matches {session_id!r}")
    if len(hits) > 1:
        preview = ", ".join(hits[:5])
        raise ValueError(f"Ambiguous {t} session prefix {session_id!r} ({len(hits)} matches: {preview})")

    sid = hits[0]
    details = sessions.session_handoff_details(t, sid)
    if details is None:
        raise ValueError(f"Transcript unavailable for {t} session {sid}")

    _, transcript = details
    return _slice_lines(transcript, f"{t}:{sid}", start_line, end_line)
def edit_file(root: Path, path: str, old_text: str, new_text: str) -> str:
    """Replace an exact, unique text snippet in a UTF-8 file under root."""
    if not old_text:
        raise ValueError("old_text must not be empty")
    target = resolve_safe_path(root, path)
    if ".git" in target.parts:
        raise ValueError("Access denied: modifying .git internals is forbidden")
    if not target.is_file():
        raise ValueError(f"Not a file: {path}")
    size = target.stat().st_size
    if size > MAX_FILE_BYTES:
        raise ValueError(f"File too large ({size} bytes; max {MAX_FILE_BYTES} bytes)")

    raw = target.read_bytes()
    if b"\x00" in raw[:4096]:
        raise ValueError("Binary file cannot be edited as text")

    content = raw.decode("utf-8")
    count = content.count(old_text)
    if count == 0:
        raise ValueError(f"old_text not found in {path}")
    if count > 1:
        raise ValueError(
            f"Ambiguous edit: old_text matched {count} times in {path}; provide more context"
        )

    updated = content.replace(old_text, new_text, 1)
    # Write bytes: write_text would turn each "\n" of a CRLF file into "\r\n"
    # again on Windows, doubling its line endings.
    target.write_bytes(updated.encode("utf-8"))
    return f"Updated {path} (replaced 1 occurrence)"
