"""Local Thunderbird MBOX index. Only the CLI may update the database."""
from __future__ import annotations

import argparse
from datetime import datetime
import hashlib
import html
import json
import os
import re
import sqlite3
import sys
from contextlib import closing
from email import policy
from email.parser import BytesParser
from email.utils import parsedate_to_datetime
from pathlib import Path


# Some malformed MIME messages expose wrapped attachment data as plain text.
_ENCODED = re.compile(r"^(?:[A-Za-z0-9+/]{64,80}={0,2}\r?\n){8,}(?:[A-Za-z0-9+/]{2,80}={1,2}\r?$)?", re.M)
_HAN = re.compile(r"[\u3400-\u9fff\uf900-\ufaff\U00020000-\U000323af]+")
_CREATE_CONTENT = """CREATE VIRTUAL TABLE IF NOT EXISTS content USING
    fts5(subject,sender,recipients,attachments,body,han)"""


def database(write=False):
    folder = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "crossweave" / "mail"
    path = folder.resolve() / "index.sqlite3"
    if write:
        folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    elif not path.is_file():
        raise ValueError("Run cw mail add and cw mail index first")
    db = sqlite3.connect(path.as_uri() + ("?mode=rwc" if write else "?mode=ro"), uri=True)
    db.row_factory = sqlite3.Row
    if write:
        # Long mailbox updates should not block CLI and MCP readers.
        db.execute("PRAGMA journal_mode=WAL")
        db.executescript("""
            CREATE TABLE IF NOT EXISTS roots(path PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS fingerprints(path PRIMARY KEY, digest BLOB);
            CREATE TABLE IF NOT EXISTS boxes(path PRIMARY KEY, size, modified);
            CREATE TABLE IF NOT EXISTS copies(path, offset, id, PRIMARY KEY(path, offset));
            CREATE INDEX IF NOT EXISTS by_id ON copies(id);
            CREATE TABLE IF NOT EXISTS messages(id TEXT PRIMARY KEY, stamp, date, parent);
            CREATE INDEX IF NOT EXISTS replies ON messages(parent);
        """)
        db.execute(_CREATE_CONTENT)
        from .mail_documents import SCHEMA
        db.executescript(SCHEMA)
    return db


def records(stream):
    offset = 0
    data = bytearray()
    for line in stream:
        if line.startswith(b"From "):
            if data:
                yield offset, data
            offset = stream.tell() - len(line)
            data = bytearray()
        else:
            data.extend(line)
    if data:
        yield offset, data


def parse_message(data):
    # Reimported Thunderbird mail can have escaped envelope lines among
    # Mozilla headers. Never strip quoted From lines in the body.
    if b">From " in data[:4096]:
        boundary = re.search(rb"\r?\n\r?\n", data)
        if boundary:
            end = boundary.start()
            data[:end] = re.sub(rb"(?m)^>+From [^\n]*\n", b"", data[:end])
    return BytesParser(policy=policy.default).parsebytes(bytes(data))


def insert(db, path, offset, data):
    msg = parse_message(data)
    def header(key):
        return str(msg.get(key, ""))

    mid = header("Message-ID").strip() or hashlib.sha256(data).hexdigest()
    db.execute("INSERT INTO copies VALUES(?,?,?)", (path, offset, mid))
    if db.execute("SELECT 1 FROM messages WHERE id=?", (mid,)).fetchone():
        return
    refs = re.findall(r"<[^<>]+>", header("In-Reply-To") or header("References"))
    date = header("Date")
    try:
        stamp = parsedate_to_datetime(date).timestamp()
    except (ValueError, OverflowError, OSError, TypeError):
        stamp = 0
    part = msg.get_body(preferencelist=("plain", "html"))
    body = ""
    if part:
        try:
            body = part.get_content()
        except (LookupError, UnicodeError):
            body = (part.get_payload(decode=True) or b"").decode(errors="replace")
        if part.get_content_type() == "text/html":
            body = html.unescape(re.sub(r"<[^>]*>", " ", body))
    names = [p.get_filename() for p in msg.walk() if p.get_filename()]
    row = db.execute("INSERT INTO messages VALUES(?,?,?,?)",
                     (mid, stamp, date, refs[-1] if refs else None))
    fields = (header("Subject"), header("From"), header("To") + " " + header("Cc"),
              "\n".join(names), _ENCODED.sub("[encoded block omitted]\n", body))
    # unicode61 treats a whole Han run as one word. Index individual characters
    # for phrase matching, then verify literal substrings against the fields.
    han = " ".join(" ".join(run) for field in fields for run in _HAN.findall(field))
    mixed = " ".join(word for field in fields for word in re.findall(
        r"(?<=[\u3400-\u9fff])[a-zA-Z0-9]+|(?<![a-zA-Z0-9])[a-zA-Z0-9]+(?=[\u3400-\u9fff])", field))
    db.execute("INSERT INTO content(rowid,subject,sender,recipients,attachments,body,han) VALUES(?,?,?,?,?,?,?)",
               (row.lastrowid, *fields, han + " " + mixed))


def boxes(root):
    if root.is_file():
        with root.open("rb") as stream:
            if stream.read(5) != b"From ":
                raise ValueError("Expected an MBOX file")
        yield str(root)
        return
    for item in root.iterdir():
        if item.is_symlink():
            continue
        if item.is_dir() and item.suffix == ".sbd":
            yield from boxes(item)
        elif item.is_file() and item.suffix.lower() != ".msf":
            with item.open("rb") as stream:
                if stream.read(5) == b"From ":
                    yield str(item)


def repair_headers(db):
    """Reparse only undated copies in an existing cache, using verified offsets."""
    rows = db.execute("""SELECT path,offset FROM copies JOIN messages USING(id)
                         WHERE stamp=0 ORDER BY path,offset""").fetchall()
    db.execute("DELETE FROM copies WHERE id IN (SELECT id FROM messages WHERE stamp=0)")
    db.execute("DELETE FROM content WHERE rowid IN (SELECT rowid FROM messages WHERE stamp=0)")
    db.execute("DELETE FROM messages WHERE stamp=0")
    for path, offset in rows:
        with open(path, "rb") as stream:
            stream.seek(offset)
            if stream.read(5) != b"From ":
                raise ValueError(f"Mailbox changed during repair: {path}")
            stream.seek(offset)
            _, data = next(records(stream))
            insert(db, path, offset, data)
    for path, size, modified in db.execute("SELECT * FROM boxes"):
        stat = os.stat(path)
        if (stat.st_size, stat.st_mtime_ns) != (size, modified):
            raise ValueError(f"Mailbox changed during repair: {path}")


def fingerprint(path, length):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        while length:
            chunk = stream.read(min(length, 1024 * 1024))
            if not chunk:
                raise ValueError(f"Mailbox truncated while indexing: {path}")
            digest.update(chunk)
            length -= len(chunk)
    return digest


def append_records(db, path, previous, signature, expected):
    size = previous[0]
    if not expected or not 0 < size < signature[0]:
        return False
    digest = fingerprint(path, size)
    if digest.digest() != expected:
        return False
    with open(path, "rb") as stream:
        stream.seek(size - 1)
        if stream.read(6) != b"\nFrom ":
            return False
        stream.seek(size)
        for offset, data in records(stream):
            insert(db, path, offset, data)
        stream.seek(size)
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    db.execute("UPDATE fingerprints SET digest=? WHERE path=?", (digest.digest(), path))
    db.execute("UPDATE boxes SET size=?,modified=? WHERE path=?", (*signature, path))
    return True


def verify_signature(path, signature):
    current = os.stat(path)
    if signature != (current.st_size, current.st_mtime_ns):
        raise ValueError(f"Mailbox changed during indexing: {path}. Retry.")


def index(db, attachments=False):
    roots = db.execute("SELECT path FROM roots").fetchall()
    if not roots:
        raise ValueError("Register a directory with cw mail add first")
    paths = {path for root in roots for path in boxes(Path(root[0]))}
    if "han" not in {row[1] for row in db.execute("PRAGMA table_info(content)")}:
        # Rebuild the original, unversioned cache while retaining registered sources.
        db.execute("DELETE FROM boxes")
        db.execute("DELETE FROM copies")
        db.execute("DELETE FROM messages")
        db.execute("DROP TABLE content")
        db.execute(_CREATE_CONTENT)
    old = {r[0]: tuple(r)[1:] for r in db.execute("SELECT * FROM boxes")}
    upgrade = old and db.execute("PRAGMA user_version").fetchone()[0] == 0
    changed = appended = 0
    hashes = dict(db.execute("SELECT path,digest FROM fingerprints"))
    for path in sorted(paths | old.keys()):
        if path in paths:
            stat = os.stat(path)
            signature = stat.st_size, stat.st_mtime_ns
            if old.get(path) == signature:
                if path not in hashes:
                    digest = fingerprint(path, stat.st_size)
                    verify_signature(path, signature)
                    db.execute("INSERT INTO fingerprints VALUES(?,?)", (path, digest.digest()))
                continue
            if path in old and append_records(db, path, old[path], signature, hashes.get(path)):
                verify_signature(path, signature)
                changed += 1
                appended += 1
                continue
        changed += 1
        db.execute("DELETE FROM fingerprints WHERE path=?", (path,))
        # Refresh edited messages even when Thunderbird retains their Message-ID.
        db.execute("""DELETE FROM content WHERE rowid IN (
            SELECT m.rowid FROM copies c JOIN messages m ON m.id=c.id
            WHERE c.path=? AND NOT EXISTS
            (SELECT 1 FROM copies other WHERE other.id=c.id AND other.path<>c.path))""", (path,))
        db.execute("""DELETE FROM messages WHERE id IN
            (SELECT id FROM copies WHERE path=?) AND rowid NOT IN (SELECT rowid FROM content)""", (path,))
        db.execute("DELETE FROM copies WHERE path=?", (path,))
        db.execute("DELETE FROM boxes WHERE path=?", (path,))
        if path in paths:
            with open(path, "rb") as stream:
                for offset, data in records(stream):
                    insert(db, path, offset, data)
            digest = fingerprint(path, stat.st_size)
            verify_signature(path, signature)
            db.execute("INSERT INTO fingerprints VALUES(?,?)", (path, digest.digest()))
            db.execute("INSERT INTO boxes VALUES(?,?,?)", (path, *signature))
    if upgrade:
        repair_headers(db)
    db.execute("PRAGMA user_version=1")
    result = {"changed_mailboxes": changed, "appended_mailboxes": appended, **status(db)}
    if attachments:
        from .mail_documents import update
        result.update(update(db))
    if changed or upgrade:
        # Keep cached text until reprocessed messages have relinked their files.
        db.execute("""DELETE FROM passages WHERE rowid IN (SELECT rowid FROM documents
            WHERE NOT EXISTS (SELECT 1 FROM links WHERE links.digest=documents.digest))""")
        db.execute("""DELETE FROM documents WHERE NOT EXISTS
            (SELECT 1 FROM links WHERE links.digest=documents.digest)""")
    if attachments:
        result["documents"] = dict(db.execute("SELECT state,count(*) FROM documents GROUP BY state"))
    return result



def status(db):
    return {"messages": db.execute("SELECT count(*) FROM messages").fetchone()[0],
            "mailboxes": db.execute("SELECT count(*) FROM boxes").fetchone()[0]}


def query(action, value="", limit=20, offset=0, *, sender="", recipient="",
          since="", before="", attachment_type=""):
    with closing(database()) as db:
        if action == "locate":
            from .mail_source import locate
            return locate(db, value)
        if action == "related":
            from .mail_related import related
            return related(db, value, limit, offset)
        if action == "attachments":
            from .mail_documents import search
            return search(db, value, limit, offset)
        if action == "status":
            return status(db)
        args = [value]
        prefix = ""
        condition = "id=?"
        order = "stamp DESC,id"
        if action in ("search", "timeline"):
            if action == "timeline":
                order = "stamp=0,stamp,id"
            terms = value.split()
            if not terms or len(value) > 512:
                raise ValueError("Enter 1–512 characters")
            clauses, args = [], []
            if "han" not in {row[1] for row in db.execute("PRAGMA table_info(content)")}:
                raise ValueError("Run cw mail index to upgrade the mail index")
            for term in terms:
                if term.isascii() and term.isalnum():
                    clauses.append("content MATCH ?")
                    args.append('"' + term + '"')
                else:
                    run = max(_HAN.findall(term), key=len, default="")
                    if run:
                        clauses.append("content MATCH ?")
                        args.append('han : "' + " ".join(run) + '"')
                    clauses.append("instr(lower(subject||' '||sender||' '||recipients||' '||attachments||' '||body),lower(?))>0")
                    args.append(term)
            for field, text in (("sender", sender), ("recipients", recipient)):
                if text:
                    clauses.append(f"instr(lower({field}),lower(?))>0")
                    args.append(text)
            for op, day in ((">=", since), ("<", before)):
                if day:
                    clauses.append(f"stamp<>0 AND stamp {op} ?")
                    args.append(int(datetime.strptime(day, "%Y-%m-%d").timestamp()))
            if attachment_type:
                ext = attachment_type.lstrip(".").lower()
                if not re.fullmatch("[a-z0-9]+", ext):
                    raise ValueError("Expected a file extension")
                clauses.append("instr(lower(attachments)||char(10),?||char(10))>0")
                args.append("." + ext)
            condition = " AND ".join(clauses)
        elif action == "contacts":
            if not value.strip() or len(value) > 512:
                raise ValueError("Enter a contact name or email address")
            condition = "(instr(lower(sender),lower(?))>0 OR instr(lower(recipients),lower(?))>0)"
            args = [value.strip(), value.strip()]
        elif action == "thread":
            prefix = """WITH RECURSIVE chain(key) AS (
                SELECT ? UNION SELECT parent FROM messages JOIN chain ON id=key WHERE parent IS NOT NULL
                UNION SELECT id FROM messages JOIN chain ON parent=key) """
            condition = "id IN (SELECT key FROM chain)"
            order = "stamp,id"
        length = 12000 if action == "read" else 400
        start = max(0, offset) if action == "read" else 0
        if action == "read":
            offset = 0
        context = ""
        if action == "timeline":
            context = """coalesce(parent,'') AS in_reply_to,
                CASE WHEN stamp=0 THEN '' ELSE datetime(stamp,'unixepoch','localtime') END AS local_time,"""
        sql = prefix + f"""SELECT {context} id,date,subject,sender,recipients,attachments,
            substr(body,?,{length}) AS body,length(body) AS body_length,
            (SELECT path FROM copies WHERE copies.id=messages.id LIMIT 1) AS mailbox
            FROM messages JOIN content ON messages.rowid=content.rowid
            WHERE {condition} ORDER BY {order} LIMIT ? OFFSET ?"""
        args.insert(1 if prefix else 0, start + 1)
        args.extend([max(1, min(limit, 50)), max(0, offset)])
        return [dict(r) for r in db.execute(sql, args)]


def cmd_mail(argv):
    parser = argparse.ArgumentParser(prog="cw mail")
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("serve", help="Run the mail-only MCP server on stdio")
    commands.add_parser("add").add_argument("source", type=Path, help="MBOX file or Thunderbird directory")
    locate = commands.add_parser("locate", help="Verify the source and list numbered attachments")
    locate.add_argument("mid", metavar="ID")
    locate.add_argument("--eml", type=Path, help="Save the message as a new EML file")
    locate.add_argument("--open", dest="open_viewer", action="store_true", help="Open a copy in Thunderbird")
    extract = commands.add_parser("extract", help="Export a numbered attachment to a new file")
    extract.add_argument("mid", metavar="ID")
    extract.add_argument("number", type=int)
    extract.add_argument("output", type=Path)
    for action in ("contacts", "index", "status", "search", "read", "thread", "attachments", "timeline", "related"):
        sub = commands.add_parser(action)
        if action in ("search", "timeline"):
            for flag in ("sender", "recipient", "since", "before", "attachment-type"):
                sub.add_argument("--" + flag, default="")
        if action == "index":
            sub.add_argument("--attachments", action="store_true")
        if action in ("contacts", "search", "read", "thread", "attachments", "timeline", "related"):
            sub.add_argument("value", metavar="ID" if action in ("read", "thread") else "QUERY")
            sub.add_argument("--limit", type=int, default=20)
            sub.add_argument("--offset", type=int, default=0)
    args = vars(parser.parse_args(argv))
    try:
        if args["action"] == "serve":
            from .mcp_server import serve_mail
            return serve_mail()
        if args["action"] in ("extract", "locate"):
            from . import mail_source
            fn = mail_source.extract if args.pop("action") == "extract" else mail_source.locate
            with closing(database()) as db:
                result = fn(db, **args)
        elif args["action"] in ("add", "index"):
            with closing(database(True)) as db, db:
                if args["action"] == "add":
                    root = args["source"].resolve(strict=True)
                    if root.is_file():
                        next(boxes(root))
                    elif not root.is_dir():
                        raise ValueError("Expected a Thunderbird directory")
                    db.execute("INSERT OR IGNORE INTO roots VALUES(?)", (str(root),))
                    result = {"registered": str(root)}
                else:
                    result = index(db, attachments=args["attachments"])
        else:
            result = query(**args)
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return 0
    except (OSError, ValueError, sqlite3.Error) as exc:
        print(f"cw mail: {exc}", file=sys.stderr)
        return 1
