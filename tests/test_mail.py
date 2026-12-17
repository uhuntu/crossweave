from email.message import EmailMessage

from crossweave import mail


def test_mail(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    root = tmp_path / "Archives.sbd"
    root.mkdir()
    msg = EmailMessage()
    msg["Message-ID"] = "<first@example>"
    msg["Subject"] = "MT7 Rain Mode"
    msg.set_content("<p>新测试邮件</p>", subtype="html")
    msg.add_attachment(b"abc", maintype="application", subtype="pdf", filename="report.pdf")
    box = root / "2025"
    original = b"From -\n" + msg.as_bytes()
    box.write_bytes(original * 2)
    assert mail.cmd_mail(["add", str(tmp_path)]) == 0
    assert mail.cmd_mail(["index"]) == 0
    assert mail.query("status") == {"mailboxes": 1, "messages": 1}
    assert mail.query("search", "MT7 rain 测试 report.pdf")[0]["id"] == "<first@example>"
    assert mail.query("read", "<first@example>", offset=2)[0]["body"].startswith("测试")
    assert box.read_bytes() == original * 2
    with mail.database(True) as db:
        assert mail.index(db)["changed_mailboxes"] == 0
    box.write_bytes(original + b"From -\nMessage-ID: <second@example>\nIn-Reply-To: <first@example>\n\nreply\n")
    assert mail.cmd_mail(["index"]) == 0
    assert len(mail.query("thread", "<second@example>")) == 2
    box.unlink()
    assert mail.cmd_mail(["index"]) == 0
    assert mail.query("status")["messages"] == 0


def test_mail_tools(tmp_path, monkeypatch):
    import asyncio
    import pytest
    from crossweave import mcp_server

    server = pytest.importorskip("mcp.server").MCPServer
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path))
    assert mail.cmd_mail(["add", str(tmp_path)]) == 0
    monkeypatch.setattr(server, "streamable_http_app", lambda self, **kwargs: self)
    for enabled in (False, True):
        app = mcp_server.create_mcp_app(tmp_path, "http://localhost:8788",
                                        enable_auth=False, enable_mail=enabled)
        names = {t.name for t in asyncio.run(app.list_tools()) if t.name.startswith("mail_")}
        assert names == ({"mail_contacts", "mail_locate", "mail_related", "mail_timeline", "mail_attachment_search", "mail_search", "mail_thread", "mail_status", "mail_read"} if enabled else set())
    async def check_status():
        task = asyncio.create_task(app.call_tool("mail_status", {}))
        await asyncio.wait({task}, timeout=0.1)
        return await asyncio.wait_for(task, timeout=3)

    result = asyncio.run(check_status())
    assert '"messages": 0' in result.content[0].text


def test_single_mailbox(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    for year in ("2025", "2026"):
        (tmp_path / year).write_bytes(f"From -\nSubject: {year}\n\nbody\n".encode())
    invalid = tmp_path / "2026.msf"
    invalid.write_bytes(b"not mail")
    assert mail.cmd_mail(["add", str(invalid)]) == 1
    assert mail.cmd_mail(["add", str(tmp_path / "2026")]) == 0
    assert mail.cmd_mail(["index"]) == 0
    assert mail.query("status") == {"mailboxes": 1, "messages": 1}
    assert mail.query("search", "body")[0]["subject"] == "2026"


def test_chinese_search(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    box = tmp_path / "2026"
    msg = EmailMessage()
    msg["Subject"] = "测试报告"
    msg.set_content("新版本SDK更新说明")
    msg.add_attachment(b"data", maintype="application", subtype="pdf", filename="性能测试.pdf")
    box.write_bytes(b"From -\n" + msg.as_bytes())
    assert mail.cmd_mail(["add", str(box)]) == 0
    assert mail.cmd_mail(["index"]) == 0
    for q in ("试报", "版本 SDK", "新版本SDK", "更新说明", "能测", "测"):
        assert len(mail.query("search", q)) == 1
    for q in ("测报", "测试说明", "版本更新", "SDK测试"):
        assert mail.query("search", q) == []


def test_wrapped_data_and_upgrade(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    box = tmp_path / "2026"
    data = b"From -\nSubject: report\n\nBefore\n" + (b"A" * 76 + b"\n") * 50 + b"After\n"
    box.write_bytes(data)
    assert mail.cmd_mail(["add", str(box)]) == 0
    with mail.database(True) as db:
        db.execute("DROP TABLE content")
        db.execute("CREATE VIRTUAL TABLE content USING fts5(subject,sender,recipients,attachments,body)")
        db.execute("INSERT INTO boxes VALUES(?,?,?)", (str(box), len(data), box.stat().st_mtime_ns))
    assert mail.cmd_mail(["index"]) == 0
    assert mail.query("search", "Before After")[0]["body"] == "Before\n[encoded block omitted]\nAfter\n"
    assert box.read_bytes() == data


def test_mail_only_server(monkeypatch):
    import asyncio
    import pytest

    server = pytest.importorskip("mcp.server").MCPServer
    def check_server(self, transport):
        assert transport == "stdio"
        tools = asyncio.run(self.list_tools())
        assert {tool.name for tool in tools} == {
            "mail_contacts", "mail_locate", "mail_related", "mail_timeline", "mail_attachment_search", "mail_search", "mail_read", "mail_status", "mail_thread"
        }
        assert all(tool.annotations.read_only_hint for tool in tools)

    monkeypatch.setattr(server, "run", check_server)
    assert mail.cmd_mail(["serve"]) == 0


def test_reimported_headers(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    box = tmp_path / "2026"
    headers = b"Message-ID: <id@example>\r\nSubject: recovered\r\n\r\n>From body\r\n"
    box.write_bytes(b"From -\r\nX-Mozilla-Status: 0000\r\n>>From - Tue Jul 28 2026\r\n" + headers
                    + b"From -\r\n" + headers)
    assert mail.cmd_mail(["add", str(box)]) == 0
    assert mail.cmd_mail(["index"]) == 0
    with mail.database(True) as db:
        db.execute("PRAGMA user_version=0")
        assert mail.index(db)["messages"] == 1
        assert db.execute("SELECT count(*) FROM copies").fetchone()[0] == 2
    assert mail.query("search", "recovered")[0]["body"].startswith(">From body")


def test_attachment_index(tmp_path, monkeypatch):
    import io
    import zipfile
    from crossweave import mail_documents

    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    monkeypatch.setattr(mail_documents.shutil, "which", lambda name: name)
    box = tmp_path / "2026"
    msg = EmailMessage()
    msg.set_content("plain message")
    for suffix, parts in [
        ("docx", {"word/document.xml": "<doc><p><t>MT7 测</t><t>试报告</t></p></doc>"}),
        ("xlsx", {"xl/sharedStrings.xml": "<sst><si><t>RainMode</t></si></sst>",
                  "xl/worksheets/sheet1.xml": '<sheet><row><c t="s"><v>0</v></c><c><v>42</v></c></row></sheet>'}),
    ]:
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as archive:
            for path, xml in parts.items():
                archive.writestr(path, xml)
        msg.add_attachment(data.getvalue(), maintype="application", subtype="octet-stream",
                           filename="sample." + suffix)
    box.write_bytes(b"From -\nMessage-ID: <a>\n" + msg.as_bytes()
                    + b"From -\nMessage-ID: <b>\n" + msg.as_bytes())
    assert mail.cmd_mail(["add", str(tmp_path)]) == 0
    assert mail.cmd_mail(["index", "--attachments"]) == 0
    assert len(mail.query("attachments", "MT7 测试")) == 2
    assert mail.query("attachments", "RainMode")[0]["excerpt"] == "RainMode 42"
    with mail.database(True) as db:
        assert mail.index(db, attachments=True)["scanned_messages"] == 0
        def unexpected_extraction(*args):
            raise AssertionError("existing attachment should be reused")

        monkeypatch.setattr(mail_documents, "extract", unexpected_extraction)
        with box.open("ab") as stream:
            stream.write(b"From -\nMessage-ID: <c>\n" + msg.as_bytes())
        assert mail.index(db, attachments=True)["documents"] == {"indexed": 2}
    assert len(mail.query("attachments", "MT7")) == 3
    box.unlink()
    assert mail.cmd_mail(["index"]) == 0
    assert not mail.query("attachments", "MT7")


def test_append_and_rewrite(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    box = tmp_path / "2026"
    first = b"From -\nMessage-ID: <one>\n\noriginal\n"
    second = b"From -\nMessage-ID: <two>\n\nsecond\n"
    box.write_bytes(first)
    assert mail.cmd_mail(["add", str(box)]) == 0
    parsed = []
    original = mail.parse_message

    def track(data):
        parsed.append(bytes(data))
        return original(data)

    monkeypatch.setattr(mail, "parse_message", track)
    with mail.database(True) as db:
        mail.index(db)
        parsed.clear()
        box.write_bytes(first + second)
        assert mail.index(db)["appended_mailboxes"] == 1
        assert len(parsed) == 1
        assert db.execute("SELECT offset FROM copies WHERE id='<two>'").fetchone()[0] == len(first)
        box.write_bytes(first.replace(b"original", b"modified") + second + b"From -\n\nthird\n")
        assert mail.index(db)["appended_mailboxes"] == 0
        assert db.execute("SELECT count(*) FROM content WHERE content MATCH 'modified'").fetchone()[0] == 1
        box.write_bytes(first)
        assert mail.index(db)["messages"] == 1


def test_search_filters(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    box = tmp_path / "2026"
    msg = EmailMessage()
    msg["From"] = "A@example.org"
    msg["Cc"] = "team@example.org"
    msg["Date"] = "Tue, 01 Dec 2026 12:00:00 +0000"
    msg.set_content("MT7 测试")
    msg.add_attachment(b"x", maintype="application", subtype="pdf", filename="test.PDF")
    box.write_bytes(b"From -\n" + msg.as_bytes())
    assert mail.cmd_mail(["add", str(box)]) == 0
    assert mail.cmd_mail(["index"]) == 0
    assert len(mail.query("search", "MT7 测试", sender="a@", recipient="team",
                          since="2026-11-30", before="2026-12-03", attachment_type=".pdf")) == 1
    for filters in (dict(sender="team"), dict(recipient="a@"), dict(attachment_type="doc"),
                    dict(since="2026-12-03"), dict(before="2026-11-30")):
        assert not mail.query("search", "MT7", **filters)


def test_read_during_refresh(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    with mail.database(True) as writer:
        writer.execute("INSERT INTO messages VALUES('uncommitted',0,'',NULL)")
        writer.execute("PRAGMA cache_size=1")
        writer.execute("INSERT INTO content(body) VALUES(zeroblob(65536))")
        assert mail.query("status")["messages"] == 0
    assert mail.query("status")["messages"] == 1


def test_timeline_and_related(tmp_path, monkeypatch):
    from crossweave import mail_related

    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    box = tmp_path / "2026"
    box.write_bytes(
        b"From -\nMessage-ID: <later>\nDate: Fri, 02 Jan 2026 12:00:00 +0000\n"
        b"In-Reply-To: <first>\nSubject: MT7 Rain Mode\n\ninstaller stuck\n"
        b"From -\nMessage-ID: <unknown>\nSubject: MT7\n\nnotes\n"
        b"From -\nMessage-ID: <first>\nDate: Thu, 01 Jan 2026 12:00:00 +0000\nSubject: MT7\n\nrequest\n"
    )
    assert mail.cmd_mail(["add", str(box)]) == 0
    assert mail.cmd_mail(["index"]) == 0
    events = mail.query("timeline", "MT7")
    assert [e["id"] for e in events] == ["<first>", "<later>", "<unknown>"]
    assert events[-1]["local_time"] == ""
    assert mail.query("timeline", "MT7", 1, 1)[0]["in_reply_to"] == "<first>"
    monkeypatch.setattr(mail_related, "expand", lambda q: ["installer stuck"])
    result = mail.query("related", "安装卡住")
    assert result["mode"] == "local_query_expansion"
    assert result["results"][0]["id"] == "<later>"

    def offline(query):
        raise ConnectionRefusedError()

    monkeypatch.setattr(mail_related, "expand", offline)
    result = mail.query("related", "触摸屏遇水误触")
    assert result["mode"] == "keyword_fallback"
    assert result["results"][0]["id"] == "<later>"


def test_source_exports_and_contacts(tmp_path, monkeypatch):
    from crossweave import mail_source

    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    box = tmp_path / "2026"
    msg = EmailMessage()
    msg["Message-ID"] = "<files@example>"
    msg["From"] = "Alice <alice@example.org>"
    msg["Cc"] = "Team <support@example.net>"
    msg.set_content("onlyinthebody")
    for payload in (b"first", b"second\x00\xff"):
        msg.add_attachment(payload, maintype="application", subtype="octet-stream", filename="../danger.bin")
    raw = msg.as_bytes()
    prefix = b"From -\nSubject: prev\n\nprev\n"
    box.write_bytes(prefix + b"From -\n" + raw)
    assert mail.cmd_mail(["add", str(box)]) == 0
    assert mail.cmd_mail(["index"]) == 0
    mid = msg["Message-ID"]
    for term in ["ALICE", "support@example.net", "example.org"]:
        assert mail.query("contacts", term)[0]["id"] == mid
    assert mail.query("contacts", "onlyinthebody") == []
    location = mail.query("locate", mid)
    assert location["offset"] == len(prefix)
    assert [a["number"] for a in location["attachments"]] == [1, 2]
    dest = tmp_path / "chosen.bin"
    assert mail.cmd_mail(["extract", mid, "2", str(dest)]) == 0
    assert mail.cmd_mail(["extract", mid, "1", str(dest)]) == 1
    assert dest.read_bytes() == b"second\x00\xff"
    assert not (tmp_path.parent / "danger.bin").exists()
    viewer = []
    monkeypatch.setattr(mail_source.shutil, "which", lambda _: "/fake/thunderbird")
    monkeypatch.setattr(mail_source.subprocess, "Popen", viewer.append)
    eml = tmp_path / "copy.eml"
    assert mail.cmd_mail(["locate", mid, "--eml", str(eml), "--open"]) == 0
    assert eml.read_bytes() == raw
    assert viewer == [["/fake/thunderbird", "-file", str(eml)]]
    assert box.read_bytes() == prefix + b"From -\n" + raw
    box.write_bytes(b"From -\n" + raw)
    assert mail.cmd_mail(["extract", mid, "1", str(tmp_path / "stale")]) == 1
    assert not (tmp_path / "stale").exists()


def test_mail_doctor(tmp_path, monkeypatch, capsys):
    import json
    from crossweave import doctor, mail_source

    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path / "cache"))
    monkeypatch.setattr(mail_source, "unit_state",
                        lambda unit, field: "active" if field == "ActiveState" else "success")
    box = tmp_path / "2026"
    box.write_bytes(b"From -\nSubject: test\n\nbody\n")
    assert mail.cmd_mail(["add", str(box)]) == 0
    assert mail.cmd_mail(["index"]) == 0
    capsys.readouterr()
    assert doctor.cmd_doctor(["--mail"]) == 0
    assert json.loads(capsys.readouterr().out)["sqlite"] == "ok"
    box.write_bytes(b"From -\nSubject: changed\n\nbody\n")
    assert doctor.cmd_doctor(["--mail"]) == 1
    assert json.loads(capsys.readouterr().out)["changed"] == [str(box)]
    box.unlink()
    assert doctor.cmd_doctor(["--mail"]) == 1
    assert json.loads(capsys.readouterr().out)["missing"] == [str(box)]
