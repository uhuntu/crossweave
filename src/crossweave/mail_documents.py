"""Bounded local extraction of text from mail attachments."""
from __future__ import annotations

import hashlib
import io
import re
import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

EXTENSIONS = (".pdf", ".docx", ".xlsx")
MAX_TEXT = 200_000
SCHEMA = """
CREATE TABLE IF NOT EXISTS scanned(id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS documents(digest TEXT PRIMARY KEY, state TEXT);
CREATE VIRTUAL TABLE IF NOT EXISTS passages USING fts5(text, han);
CREATE TABLE IF NOT EXISTS links(id TEXT, filename TEXT, digest TEXT, PRIMARY KEY(id, filename, digest));
CREATE INDEX IF NOT EXISTS by_digest ON links(digest);
CREATE TRIGGER IF NOT EXISTS forget_document AFTER DELETE ON messages BEGIN
    DELETE FROM scanned WHERE id=old.id;
    DELETE FROM links WHERE id=old.id;
END;
"""


def office_text(data, extension):
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        parts = [p for p in archive.infolist() if re.fullmatch(
            r"word/document.xml" if extension == ".docx" else
            r"xl/(sharedStrings|worksheets/sheet[0-9]+)\.xml", p.filename)]
        if sum(p.file_size for p in parts) > 32 << 20 or len(parts) > 256:
            raise ValueError("Oversized document")
        strings = []
        lines = []
        size = 0
        for part in sorted(parts, key=lambda p: p.filename):
            xml = archive.read(part)
            if b"<!DOCTYPE" in xml or b"\x00" in xml:
                raise ValueError("Unsupported XML")
            root = ET.fromstring(xml)
            if extension == ".docx":
                rows = root.iterfind(".//{*}p")
            elif part.filename == "xl/sharedStrings.xml":
                strings = ["".join(s.itertext()) for s in root.findall("{*}si")]
                continue
            else:
                rows = root.iterfind(".//{*}row")
            for row in rows:
                if extension == ".docx":
                    line = "".join(t.text or "" for t in row.iterfind(".//{*}t"))
                else:
                    cells = []
                    for cell in row.findall("{*}c"):
                        value = cell.findtext("{*}v", "")
                        if cell.get("t") == "s":
                            value = strings[int(value)]
                        elif cell.get("t") == "inlineStr":
                            value = "".join(cell.itertext())
                        cells.append(value[:MAX_TEXT-size])
                        size += len(cells[-1]) + 1
                        if size >= MAX_TEXT:
                            break
                    line = " ".join(cells)
                lines.append(line)
                if extension == ".docx":
                    size += len(line) + 1
                if size >= MAX_TEXT:
                    break
            if size >= MAX_TEXT:
                break
        return "\n".join(lines)[:MAX_TEXT]


def extract(data, extension):
    if not data or len(data) > 20 << 20:
        return "skipped", ""
    try:
        if extension == ".pdf":
            with tempfile.TemporaryFile() as output:
                subprocess.run(["pdftotext", "-l", "100", "-", "-"], input=data,
                               stdout=output, stderr=subprocess.DEVNULL, check=True, timeout=15)
                output.seek(0)
                text = output.read(MAX_TEXT * 4).decode(errors="replace")[:MAX_TEXT]
        else:
            text = office_text(data, extension)
    except Exception as exc:
        # One malformed attachment must not roll back the whole mailbox.
        return type(exc).__name__, ""
    return ("indexed" if text.strip() else "empty"), text.replace("\x00", " ")


def update(db):
    from .mail import parse_message, records, _HAN

    if not shutil.which("pdftotext"):
        raise ValueError("Install pdftotext for attachment indexing")
    pending = db.execute("""SELECT m.id, attachments FROM messages m JOIN content c
        ON m.rowid=c.rowid WHERE attachments<>'' AND NOT EXISTS
        (SELECT 1 FROM scanned WHERE scanned.id=m.id)""").fetchall()
    count = 0
    for mid, names in pending:
        if not any(name.lower().endswith(EXTENSIONS) for name in names.splitlines()):
            continue
        path, offset = db.execute("SELECT path,offset FROM copies WHERE id=? LIMIT 1", (mid,)).fetchone()
        with open(path, "rb") as stream:
            stream.seek(offset)
            _, data = next(records(stream))
        msg = parse_message(data)
        for part in msg.walk():
            name = part.get_filename() or ""
            extension = Path(name).suffix.lower()
            if extension not in EXTENSIONS:
                continue
            payload = part.get_payload(decode=True) or b""
            digest = hashlib.sha256(extension.encode() + payload).hexdigest()
            if not db.execute("SELECT 1 FROM documents WHERE digest=?", (digest,)).fetchone():
                state, text = extract(payload, extension)
                row = db.execute("INSERT INTO documents VALUES(?,?)", (digest, state))
                if state == "indexed":
                    han = " ".join(" ".join(run) for run in _HAN.findall(text))
                    db.execute("INSERT INTO passages(rowid,text,han) VALUES(?,?,?)",
                               (row.lastrowid, text, han))
            db.execute("INSERT OR IGNORE INTO links VALUES(?,?,?)", (mid, name, digest))
        db.execute("INSERT INTO scanned VALUES(?)", (mid,))
        count += 1
    for path, size, modified in db.execute("SELECT * FROM boxes"):
        stat = Path(path).stat()
        if (stat.st_size, stat.st_mtime_ns) != (size, modified):
            raise ValueError("Mailbox changed during extraction. Retry indexing.")
    return {"scanned_messages": count}


def search(db, query, limit, offset):
    from .mail import _HAN

    if not query.strip() or len(query) > 512:
        raise ValueError("Enter 1–512 characters")
    if not db.execute("SELECT 1 FROM sqlite_master WHERE name='passages'").fetchone():
        raise ValueError("Run cw mail index --attachments first")
    matches, literals = [], []
    for term in query.split():
        if term.isascii() and term.isalnum():
            matches.append('text : "' + term + '"')
        else:
            run = max(_HAN.findall(term), key=len, default="")
            if run:
                matches.append('han : "' + " ".join(run) + '"')
            literals.append(term)
    clauses = ["instr(lower(text),lower(?))>0" for _ in literals]
    if matches:
        clauses.insert(0, "passages MATCH ?")
        literals.insert(0, " AND ".join(matches))
    sql = """SELECT m.id, date, subject, filename,
        substr(text,max(1,instr(lower(text),lower(?))-100),500) AS excerpt
        FROM passages JOIN documents d ON d.rowid=passages.rowid
        JOIN links l ON l.digest=d.digest JOIN messages m ON m.id=l.id
        JOIN content c ON c.rowid=m.rowid WHERE """ + " AND ".join(clauses)
    sql += " ORDER BY stamp DESC,m.id,filename,d.digest LIMIT ? OFFSET ?"
    return [dict(row) for row in db.execute(sql, (
        query.split()[0], *literals, min(50, max(1, limit)), max(0, offset)))]
