"""Tests for `cw mcp service` (crossweave.mcp_service)."""

from __future__ import annotations

import os
import plistlib
import stat
import subprocess

import pytest

from crossweave import mcp_server, mcp_service


def _ok_proc(stdout: str = "") -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(args=[], returncode=0, stdout=stdout, stderr="")


def test_render_systemd_unit_quotes_paths(tmp_path):
    env_path = tmp_path / "mcp.env"
    unit = mcp_service.render_systemd_unit(["/path with spaces/cw"], env_path)
    assert f"EnvironmentFile={env_path}" in unit
    assert 'ExecStart="/path with spaces/cw" mcp' in unit
    assert "WantedBy=default.target" in unit


def test_render_launchd_plist(tmp_path):
    log_path = tmp_path / "mcp.log"
    raw = mcp_service.render_launchd_plist(
        ["/usr/local/bin/cw"],
        {"CW_MCP_ROOT": "/work/demo", "CW_MCP_PORT": "8788", "EMPTY": ""},
        log_path,
    )
    parsed = plistlib.loads(raw)
    assert parsed["Label"] == mcp_service.LAUNCHD_LABEL
    assert parsed["ProgramArguments"] == ["/usr/local/bin/cw", "mcp"]
    assert parsed["EnvironmentVariables"] == {"CW_MCP_ROOT": "/work/demo", "CW_MCP_PORT": "8788"}
    assert parsed["RunAtLoad"] is True
    assert parsed["StandardOutPath"] == str(log_path)


def test_linux_install_reuses_password_and_rotates(tmp_path, monkeypatch, capsys):
    ws = tmp_path / "repo"
    ws.mkdir()
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setattr(mcp_service.sys, "platform", "linux")
    monkeypatch.setattr(mcp_service, "resolve_cw_command", lambda: ["/opt/bin/cw"])
    monkeypatch.setattr(mcp_service.shutil, "which", lambda name: f"/usr/bin/{name}")
    monkeypatch.setattr(mcp_service, "_check_linux_linger", lambda: False)

    calls: list[list[str]] = []
    monkeypatch.setattr(mcp_service, "_run", lambda cmd, check=False: calls.append(cmd) or _ok_proc())

    rc = mcp_server.cmd_mcp([
        "service",
        "install",
        "--root",
        str(ws),
        "--port",
        "8788",
        "--public-url",
        "https://demo.ts.net:8443",
    ])
    assert rc == 0
    out = capsys.readouterr().out
    assert "Generated OAuth login password:" in out
    assert "enable-linger" in out

    env_path = mcp_service.default_env_path()
    unit_path = mcp_service.default_systemd_unit_path()
    assert env_path.is_file()
    assert unit_path.is_file()
    if os.name == "posix":  # Windows has no owner-only mode bits
        assert stat.S_IMODE(env_path.stat().st_mode) == 0o600

    env_data = mcp_service._read_env_file(env_path)
    first_pw = env_data["CW_MCP_PASSWORD"]
    assert first_pw
    assert env_data["CW_MCP_ROOT"] == str(ws.resolve())
    assert env_data["CW_MCP_PUBLIC_URL"] == "https://demo.ts.net:8443"
    assert ["systemctl", "--user", "daemon-reload"] in calls
    assert ["systemctl", "--user", "enable", "--now", mcp_service.SERVICE_NAME] in calls
    assert ["systemctl", "--user", "restart", mcp_service.SERVICE_NAME] in calls

    # Re-install without --password reuses the existing password from mcp.env
    calls.clear()
    rc2 = mcp_service.cmd_mcp_service(["install", "--root", str(ws), "--allow-write"])
    assert rc2 == 0
    out2 = capsys.readouterr().out
    assert "reused from" in out2
    env_data2 = mcp_service._read_env_file(env_path)
    assert env_data2["CW_MCP_PASSWORD"] == first_pw
    assert env_data2["CW_MCP_ALLOW_WRITE"] == "1"

    # --rotate-password generates a different password
    rc3 = mcp_service.cmd_mcp_service(["install", "--root", str(ws), "--rotate-password"])
    assert rc3 == 0
    env_data3 = mcp_service._read_env_file(env_path)
    assert env_data3["CW_MCP_PASSWORD"] != first_pw


def test_linux_uninstall_keep_and_purge(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setattr(mcp_service.sys, "platform", "linux")
    monkeypatch.setattr(mcp_service.shutil, "which", lambda name: f"/usr/bin/{name}")
    monkeypatch.setattr(mcp_service, "_run", lambda cmd, check=False: _ok_proc())

    env_path = mcp_service.default_env_path()
    unit_path = mcp_service.default_systemd_unit_path()
    mcp_service._write_private_file(env_path, "CW_MCP_PORT=8788\n")
    mcp_service._write_private_file(unit_path, "[Unit]\n", mode=0o644)

    assert mcp_service.cmd_mcp_service(["uninstall"]) == 0
    assert not unit_path.exists()
    assert env_path.exists()

    assert mcp_service.cmd_mcp_service(["uninstall", "--purge"]) == 0
    assert not env_path.exists()


def test_linux_control_and_logs(monkeypatch):
    monkeypatch.setattr(mcp_service.sys, "platform", "linux")
    monkeypatch.setattr(mcp_service.shutil, "which", lambda name: f"/usr/bin/{name}")
    calls: list[list[str]] = []
    monkeypatch.setattr(mcp_service, "_run", lambda cmd, check=False: calls.append(cmd) or _ok_proc())

    assert mcp_service.cmd_mcp_service(["status"]) == 0
    assert mcp_service.cmd_mcp_service(["restart"]) == 0
    assert mcp_service.cmd_mcp_service(["logs", "-n", "20", "-f"]) == 0

    assert calls[0] == ["systemctl", "--user", "status", mcp_service.SERVICE_NAME, "--no-pager"]
    assert calls[1] == ["systemctl", "--user", "restart", mcp_service.SERVICE_NAME]
    assert calls[2] == [
        "journalctl",
        "--user",
        "-u",
        mcp_service.SERVICE_NAME,
        "-n",
        "20",
        "--no-pager",
        "-f",
    ]


def test_macos_install_and_uninstall(tmp_path, monkeypatch):
    ws = tmp_path / "repo"
    ws.mkdir()
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setattr(mcp_service.sys, "platform", "darwin")
    monkeypatch.setattr(mcp_service, "resolve_cw_command", lambda: ["/usr/local/bin/cw"])
    monkeypatch.setattr(mcp_service.shutil, "which", lambda name: f"/bin/{name}")
    monkeypatch.setattr(os, "getuid", lambda: 501, raising=False)  # absent on Windows

    calls: list[list[str]] = []
    monkeypatch.setattr(mcp_service, "_run", lambda cmd, check=False: calls.append(cmd) or _ok_proc())

    assert mcp_service.cmd_mcp_service(["install", "--root", str(ws), "--password", "pw123"]) == 0
    plist_path = mcp_service.default_launchd_plist_path()
    assert plist_path.is_file()
    parsed = plistlib.loads(plist_path.read_bytes())
    assert parsed["EnvironmentVariables"]["CW_MCP_PASSWORD"] == "pw123"
    assert ["launchctl", "bootstrap", "gui/501", str(plist_path)] in calls

    assert mcp_service.cmd_mcp_service(["uninstall", "--purge"]) == 0
    assert not plist_path.exists()
    assert not mcp_service.default_env_path().exists()


def test_mcp_server_parse_env_flags(monkeypatch):
    monkeypatch.setenv("CW_MCP_NO_AUTH", "1")
    monkeypatch.setenv("CW_MCP_NO_SESSIONS", "true")
    args = mcp_server._parse_args([])
    assert args.no_auth is True
    assert args.no_sessions is True


def test_cmd_mcp_service_shorthand_actions(monkeypatch):
    monkeypatch.setattr(mcp_service.sys, "platform", "linux")
    monkeypatch.setattr(mcp_service.shutil, "which", lambda name: f"/usr/bin/{name}")
    calls: list[list[str]] = []
    monkeypatch.setattr(mcp_service, "_run", lambda cmd, check=False: calls.append(cmd) or _ok_proc())

    assert mcp_server.cmd_mcp(["status"]) == 0
    assert mcp_server.cmd_mcp(["restart"]) == 0
    assert mcp_server.cmd_mcp(["logs", "-n", "15"]) == 0

    assert calls[0] == ["systemctl", "--user", "status", mcp_service.SERVICE_NAME, "--no-pager"]
    assert calls[1] == ["systemctl", "--user", "restart", mcp_service.SERVICE_NAME]
    assert calls[2] == [
        "journalctl",
        "--user",
        "-u",
        mcp_service.SERVICE_NAME,
        "-n",
        "15",
        "--no-pager",
    ]


@pytest.mark.skipif(os.name != "posix", reason="POSIX venv layout and ELF binary")
def test_resolve_cw_command_prefers_native_rust_binary_over_venv_script(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))

    # Fake venv Python launcher script on PATH and next to sys.executable
    venv_bin = tmp_path / "venv" / "bin"
    venv_bin.mkdir(parents=True)
    fake_py = venv_bin / "python"
    fake_py.write_text("#!/bin/sh\n")
    fake_py.chmod(0o755)
    venv_cw = venv_bin / "cw"
    venv_cw.write_text("#!/usr/bin/env python3\nprint('py')\n")
    venv_cw.chmod(0o755)

    # Native ELF binary installed at ~/.local/bin/cw
    local_bin = tmp_path / ".local" / "bin"
    local_bin.mkdir(parents=True)
    native_cw = local_bin / "cw"
    native_cw.write_bytes(b"\x7fELF\x02\x01\x01\x00")
    native_cw.chmod(0o755)

    monkeypatch.setattr(mcp_service.sys, "executable", str(fake_py))
    monkeypatch.setattr(mcp_service.shutil, "which", lambda _name: str(venv_cw))

    assert mcp_service.resolve_cw_command() == [str(native_cw)]

    # Without any native binary (e.g. pure pip install), falls back to venv script.
    native_cw.unlink()
    fake_pkg = tmp_path / "site-packages" / "crossweave" / "mcp_service.py"
    fake_pkg.parent.mkdir(parents=True)
    fake_pkg.write_text("")
    monkeypatch.setattr(mcp_service, "__file__", str(fake_pkg))

    assert mcp_service.resolve_cw_command() == [str(venv_cw)]


def test_unsupported_platform(tmp_path, monkeypatch, capsys):
    ws = tmp_path / "repo"
    ws.mkdir()
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setattr(mcp_service.sys, "platform", "win32")
    rc = mcp_service.cmd_mcp_service(["install", "--root", str(ws)])
    assert rc == 1
    assert "unsupported platform" in capsys.readouterr().err
