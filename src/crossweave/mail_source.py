"""Verified MBOX source access and local mail diagnostics."""
from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import tempfile
from pathlib import Path


def source(db, mid):
    from .mail import parse_message, records

    rows = db.execute("""SELECT path,offset,size,modified FROM copies JOIN boxes USING(path)
                         WHERE id=? ORDER BY path,offset""", (mid,))
    found = False
    for path, offset, size, modified in rows:
        found = True
        try:
            with open(path, "rb") as stream:
                stat = os.fstat(stream.fileno())
                if (stat.st_size, stat.st_mtime_ns) != (size, modified):
                    continue
                stream.seek(offset)
                if stream.read(5) != b"From ":
                    continue
                stream.seek(offset)
                actual, data = next(records(stream))
                stat = os.fstat(stream.fileno())
                if actual != offset or (stat.st_size, stat.st_mtime_ns) != (size, modified):
                    continue
        except (OSError, StopIteration):
            continue
        msg = parse_message(data)
        if (str(msg.get("Message-ID", "")).strip() or hashlib.sha256(data).hexdigest()) == mid:
            return {"id": mid, "mailbox": path, "offset": offset}, data, msg
    if found:
        raise ValueError("No verified source copy. Check the mount and run cw mail index --attachments")
    raise ValueError("Unknown message ID")


def save(path, data):
    # Never let MIME filenames select a filesystem path or overwrite existing files.
    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY | getattr(os, "O_BINARY", 0), 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(data)
    return str(Path(path).absolute())


def locate(db, mid, eml=None, open_viewer=False):
    result, data, msg = source(db, mid)
    result["attachments"] = [
        {"number": i, "name": part.get_filename(), "type": part.get_content_type()}
        for i, part in enumerate(attachments(msg), 1)
    ]
    viewer = shutil.which("thunderbird") if open_viewer else None
    if open_viewer and not viewer:
        raise ValueError("Thunderbird not found. Use --eml PATH instead")
    if viewer and not eml:
        folder = Path(db.execute("PRAGMA database_list").fetchone()[2]).parent
        eml = Path(tempfile.mkdtemp(dir=folder)) / "message.eml"
    if eml:
        result["eml"] = save(eml, data)
    if viewer:
        subprocess.Popen([viewer, "-file", result["eml"]])
    return result


def attachments(msg):
    for part in msg.walk():
        if part.get_filename() or part.is_attachment():
            yield part


def extract(db, mid, number, output):
    _, _, msg = source(db, mid)
    for i, part in enumerate(attachments(msg), 1):
        if i != number:
            continue
        data = part.get_payload(decode=True)
        if data is None:
            raise ValueError("Multipart attachment. Export the containing email with locate --eml")
        if any(type(d).__name__.startswith("InvalidBase64") for d in part.defects):
            raise ValueError("Damaged Base64 attachment")
        return {"output": save(output, data), "bytes": len(data),
                "sha256": hashlib.sha256(data).hexdigest()}
    raise ValueError("Unknown attachment number. Run cw mail locate ID first")


def unit_state(unit, field):
    try:
        proc = subprocess.run(["systemctl", "--user", "show", unit, "-p", field, "--value"],
                              capture_output=True, text=True, timeout=4)
        return proc.stdout.strip() if proc.returncode == 0 and proc.stdout.strip() else "unknown"
    except (OSError, subprocess.TimeoutExpired):
        return "unknown"


def health(db):
    from .mail import boxes, status

    index = Path(db.execute("PRAGMA database_list").fetchone()[2])
    result = status(db)
    result.update(index=str(index), index_bytes=index.stat().st_size,
                  sqlite=db.execute("PRAGMA quick_check").fetchone()[0],
                  timer=unit_state("crossweave-mail.timer", "ActiveState"),
                  last_result=unit_state("crossweave-mail.service", "Result"))
    known = {path: (size, modified) for path, size, modified in db.execute("SELECT * FROM boxes")}
    current = {}
    errors = []
    for root, in db.execute("SELECT path FROM roots"):
        try:
            for path in boxes(Path(root)):
                stat = os.stat(path)
                current[path] = (stat.st_size, stat.st_mtime_ns)
        except (OSError, ValueError):
            errors.append(root)
    result.update(unavailable=errors, missing=sorted(known.keys() - current.keys()),
                  new=sorted(current.keys() - known.keys()),
                  changed=sorted(p for p in current.keys() & known.keys() if current[p] != known[p]))
    result["ok"] = bool(known and not errors and current == known and result["sqlite"] == "ok"
                        and result["timer"] == "active" and result["last_result"] == "success")
    return result
