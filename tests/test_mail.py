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
        assert names == ({"mail_search", "mail_thread", "mail_status", "mail_read"} if enabled else set())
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
            "mail_search", "mail_read", "mail_status", "mail_thread"
        }
        assert all(tool.annotations.read_only_hint for tool in tools)

    monkeypatch.setattr(server, "run", check_server)
    assert mail.cmd_mail(["serve"]) == 0
