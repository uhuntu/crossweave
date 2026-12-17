"""Tests for crossweave.mcp_tools, mcp_auth, and mcp_server."""

from __future__ import annotations

import asyncio
import base64
import hashlib
import os
import secrets
import threading
import time
from urllib.parse import parse_qs, urlparse

import pytest

from crossweave import mcp_server, mcp_tools, search, sessions


def test_filesystem_tools_and_security(tmp_path):
    root = tmp_path / "ws"
    outside = tmp_path / "out"
    root.mkdir()
    outside.mkdir()

    (root / "app.py").write_text("line1\nhello crossweave\nline3\n", encoding="utf-8")
    (root / ".env").write_text("TOKEN=secret\n", encoding="utf-8")
    (root / "cert.pem").write_text("CERT\n", encoding="utf-8")
    (outside / "secret.txt").write_text("OUTSIDE\n", encoding="utf-8")
    os.symlink(outside / "secret.txt", root / "link.txt")

    listing = mcp_tools.list_dir(root)
    assert "app.py" in listing
    assert ".env" not in listing
    assert "cert.pem" not in listing
    assert "link.txt" not in listing

    text = mcp_tools.read_file(root, "app.py", start_line=2, end_line=3)
    assert "2: hello crossweave" in text
    assert "1: line1" not in text

    found = mcp_tools.search_text(root, r"hello\s+crossweave")
    assert "app.py:2: hello crossweave" in found

    for bad in ("../out/secret.txt", "link.txt", ".env", "cert.pem"):
        with pytest.raises(ValueError):
            mcp_tools.read_file(root, bad)


def test_session_tools_list_and_read(monkeypatch):
    fake_records = [
        {
            "tool": "claude",
            "id": "abc12345-0000-0000-0000-000000000001",
            "ts": time.time() - 120,
            "cwd": "/work/demo",
            "title": "Fix OAuth redirect",
        },
        {
            "tool": "codex",
            "id": "def98765-0000-0000-0000-000000000002",
            "ts": time.time() - 3600,
            "cwd": "/work/other",
            "title": "Refactor parser",
        },
    ]

    monkeypatch.setattr(
        search,
        "gather_candidates",
        lambda tool_filter, show_all=False: [
            r for r in fake_records if tool_filter in (None, r["tool"])
        ],
    )
    monkeypatch.setattr(search, "snippet_for", lambda r: "PKCE token exchange")
    monkeypatch.setattr(
        sessions,
        "resolve_row",
        lambda r: (r["tool"], r["id"], "2m ago", r["id"][:8], r["cwd"], r["title"]),
    )
    monkeypatch.setattr(sessions, "is_tool_started_row", lambda row: False)

    out = mcp_tools.list_sessions(query="oauth")
    assert "abc12345" in out
    assert "Fix OAuth redirect" in out
    assert "def98765" not in out

    monkeypatch.setitem(
        sessions.ID_RESOLVERS,
        "claude",
        lambda prefix: [
            r["id"] for r in fake_records if r["tool"] == "claude" and r["id"].startswith(prefix)
        ],
    )
    monkeypatch.setattr(
        sessions,
        "session_handoff_details",
        lambda tool, sid: (
            {"title": "Fix OAuth redirect"},
            "# Crossweave handoff from claude\n\n## User\nhello\n\n## Assistant\nworld\n",
        ),
    )

    transcript = mcp_tools.read_session("claude", "abc12345", start_line=1, end_line=10)
    assert "claude:abc12345" in transcript
    assert "hello" in transcript

    with pytest.raises(ValueError, match="No claude session"):
        mcp_tools.read_session("claude", "nonexistent")


def test_build_allowed_hosts():
    hosts = mcp_server.build_allowed_hosts("https://hunt-optiplex-7071-1.tail187bfc.ts.net:8443")
    assert "127.0.0.1:*" in hosts
    assert "hunt-optiplex-7071-1.tail187bfc.ts.net:8443" in hosts
    assert "hunt-optiplex-7071-1.tail187bfc.ts.net" in hosts


def test_oauth_pkce_and_mcp_end_to_end(tmp_path, monkeypatch):
    pytest.importorskip("mcp")
    httpx = pytest.importorskip("httpx")
    uvicorn = pytest.importorskip("uvicorn")
    from mcp import ClientSession
    from mcp.client.streamable_http import streamable_http_client

    (tmp_path / "readme.txt").write_text("crossweave mcp ok\n", encoding="utf-8")
    monkeypatch.setattr(search, "gather_candidates", lambda tool_filter, show_all=False: [])

    port = 18799
    base_url = f"http://127.0.0.1:{port}"
    password = "cw-test-password"

    app = mcp_server.create_mcp_app(
        root_dir=tmp_path,
        public_url=base_url,
        password=password,
        enable_auth=True,
        enable_sessions=True,
    )
    config = uvicorn.Config(app, host="127.0.0.1", port=port, log_level="error")
    server = uvicorn.Server(config)
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()

    client = httpx.Client(trust_env=False)
    try:
        for _ in range(40):
            try:
                if client.get(f"{base_url}/health", timeout=0.5).status_code == 200:
                    break
            except httpx.HTTPError:
                time.sleep(0.1)
        else:
            pytest.fail("Server did not start in time")

        assert client.post(f"{base_url}/mcp", json={}).status_code == 401
        meta = client.get(f"{base_url}/.well-known/oauth-authorization-server").json()

        redirect_uri = "https://example.com/cb"
        reg = client.post(
            meta["registration_endpoint"],
            json={
                "client_name": "CW Test",
                "redirect_uris": [redirect_uri],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            },
        )
        assert reg.status_code == 201
        client_id = reg.json()["client_id"]

        verifier = secrets.token_urlsafe(32)
        challenge = (
            base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest())
            .rstrip(b"=")
            .decode()
        )
        auth_resp = client.get(
            meta["authorization_endpoint"],
            params={
                "response_type": "code",
                "client_id": client_id,
                "redirect_uri": redirect_uri,
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "state": "st1",
                "scope": "mcp:read",
            },
            follow_redirects=False,
        )
        assert auth_resp.status_code == 302
        req_id = parse_qs(urlparse(auth_resp.headers["location"]).query)["req"][0]

        assert (
            client.post(
                f"{base_url}/login",
                data={"req": req_id, "password": "wrong"},
                follow_redirects=False,
            ).status_code
            == 403
        )
        ok_login = client.post(
            f"{base_url}/login",
            data={"req": req_id, "password": password},
            follow_redirects=False,
        )
        assert ok_login.status_code == 302
        code = parse_qs(urlparse(ok_login.headers["location"]).query)["code"][0]

        tok = client.post(
            meta["token_endpoint"],
            data={
                "grant_type": "authorization_code",
                "code": code,
                "redirect_uri": redirect_uri,
                "client_id": client_id,
                "code_verifier": verifier,
            },
        )
        assert tok.status_code == 200
        access_token = tok.json()["access_token"]

        async def run_client():
            headers = {"Authorization": f"Bearer {access_token}"}
            async with httpx.AsyncClient(headers=headers, trust_env=False) as hc:
                async with streamable_http_client(f"{base_url}/mcp", http_client=hc) as (
                    read,
                    write,
                ):
                    async with ClientSession(read, write) as session:
                        await session.initialize()
                        tools_res = await session.list_tools()
                        assert {t.name for t in tools_res.tools} == {
                            "list_dir",
                            "read_file",
                            "search_text",
                            "list_sessions",
                            "read_session",
                        }
                        res = await session.call_tool("read_file", {"path": "readme.txt"})
                        assert "crossweave mcp ok" in res.content[0].text
                        sess = await session.call_tool("list_sessions", {})
                        assert "No matching sessions" in sess.content[0].text

        asyncio.run(run_client())
    finally:
        client.close()
        server.should_exit = True
        thread.join(timeout=3)


def test_oauth_state_persistence(tmp_path):
    pytest.importorskip("mcp")
    from mcp.shared.auth import OAuthClientInformationFull
    from pydantic import AnyUrl

    from crossweave.mcp_auth import PasswordOAuthProvider

    state_file = tmp_path / "oauth_state.json"
    p1 = PasswordOAuthProvider("https://example.ts.net", "pw", state_path=state_file)
    client = OAuthClientInformationFull(
        client_id="cid-1",
        redirect_uris=[AnyUrl("https://example.com/cb")],
    )
    asyncio.run(p1.register_client(client))
    tok = p1._issue_tokens("cid-1", ["mcp:read"], None)

    p2 = PasswordOAuthProvider("https://example.ts.net", "pw", state_path=state_file)
    assert asyncio.run(p2.get_client("cid-1")) is not None
    loaded = asyncio.run(p2.load_access_token(tok.access_token))
    assert loaded is not None
    assert loaded.client_id == "cid-1"


def test_edit_file_and_guards(tmp_path):
    root = tmp_path / "ws"
    root.mkdir()
    (root / "code.py").write_text("alpha = 1\nbeta = 2\n", encoding="utf-8")
    (root / "dup.txt").write_text("same\nsame\n", encoding="utf-8")
    (root / ".env").write_text("SECRET=1\n", encoding="utf-8")
    (root / "bin.dat").write_bytes(b"\x00\x01\x02")
    (root / ".git").mkdir()
    (root / ".git" / "config").write_text("[core]\n", encoding="utf-8")

    res = mcp_tools.edit_file(root, "code.py", "beta = 2", "beta = 42")
    assert "replaced 1 occurrence" in res
    assert (root / "code.py").read_text(encoding="utf-8") == "alpha = 1\nbeta = 42\n"

    for bad_call in (
        lambda: mcp_tools.edit_file(root, "code.py", "", "x"),
        lambda: mcp_tools.edit_file(root, "code.py", "missing", "x"),
        lambda: mcp_tools.edit_file(root, "dup.txt", "same", "x"),
        lambda: mcp_tools.edit_file(root, ".git/config", "[core]", "[x]"),
        lambda: mcp_tools.edit_file(root, ".env", "SECRET=1", "SECRET=2"),
        lambda: mcp_tools.edit_file(root, "bin.dat", "a", "b"),
        lambda: mcp_tools.edit_file(root, "../escape.txt", "a", "b"),
    ):
        with pytest.raises(ValueError):
            bad_call()


@pytest.mark.parametrize(
    ("allow_write", "expected_title"),
    [
        (False, "Crossweave Read-Only MCP"),
        (True, "Crossweave Workspace MCP"),
    ],
)
@pytest.mark.parametrize("enable_mail", [False, True])
def test_mcp_tool_annotations_and_server_title(tmp_path, allow_write, expected_title, enable_mail):
    pytest.importorskip("mcp")
    httpx = pytest.importorskip("httpx")
    uvicorn = pytest.importorskip("uvicorn")
    from mcp import ClientSession
    from mcp.client.streamable_http import streamable_http_client

    port = 18801 if allow_write else 18800
    base_url = f"http://127.0.0.1:{port}"
    app = mcp_server.create_mcp_app(
        root_dir=tmp_path,
        public_url=base_url,
        enable_auth=False,
        enable_sessions=True,
        allow_write=allow_write,
        enable_mail=enable_mail,
    )
    config = uvicorn.Config(app, host="127.0.0.1", port=port, log_level="error")
    server = uvicorn.Server(config)
    thread = threading.Thread(target=server.run, daemon=True)
    thread.start()

    client = httpx.Client(trust_env=False)
    try:
        for _ in range(40):
            try:
                if client.get(f"{base_url}/health", timeout=0.5).status_code == 200:
                    break
            except httpx.HTTPError:
                time.sleep(0.1)
        else:
            pytest.fail("Server did not start in time")

        async def inspect_server():
            async with httpx.AsyncClient(trust_env=False) as hc:
                async with streamable_http_client(f"{base_url}/mcp", http_client=hc) as (
                    read,
                    write,
                ):
                    async with ClientSession(read, write) as session:
                        init = await session.initialize()
                        assert init.server_info.title == expected_title
                        tools_res = await session.list_tools()
                        by_name = {t.name: t for t in tools_res.tools}

                        read_names = (
                            "list_dir",
                            "read_file",
                            "search_text",
                            "list_sessions",
                            "read_session",
                        )
                        mail_names = ("mail_contacts", "mail_locate", "mail_related", "mail_timeline", "mail_attachment_search", "mail_search", "mail_read", "mail_thread", "mail_status")
                        assert all((name in by_name) == enable_mail for name in mail_names)
                        if enable_mail:
                            read_names += mail_names
                        for name in read_names:
                            ann = by_name[name].annotations
                            assert ann is not None
                            assert ann.read_only_hint is True
                            assert ann.destructive_hint is False
                            assert ann.idempotent_hint is True
                            assert ann.open_world_hint is False
                            dumped = ann.model_dump(by_alias=True)
                            assert dumped["readOnlyHint"] is True

                        if allow_write:
                            ann = by_name["edit_file"].annotations
                            assert ann is not None
                            assert ann.read_only_hint is False
                            assert ann.destructive_hint is True
                            assert ann.idempotent_hint is False
                            assert ann.open_world_hint is False
                        else:
                            assert "edit_file" not in by_name

        asyncio.run(inspect_server())
    finally:
        client.close()
        server.should_exit = True
        thread.join(timeout=3)
