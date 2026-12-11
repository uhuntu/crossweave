"""User-level background service management for `cw mcp` (`cw mcp service`).

Supports:
- Linux: systemd --user (`~/.config/systemd/user/crossweave-mcp.service`)
- macOS: launchd LaunchAgent (`~/Library/LaunchAgents/com.crossweave.mcp.plist`)
"""

from __future__ import annotations

import argparse
import os
import plistlib
import secrets
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

SERVICE_NAME = "crossweave-mcp.service"
LAUNCHD_LABEL = "com.crossweave.mcp"


def default_env_path() -> Path:
    return Path.home() / ".config" / "crossweave" / "mcp.env"


def default_systemd_unit_path() -> Path:
    return Path.home() / ".config" / "systemd" / "user" / SERVICE_NAME


def default_launchd_plist_path() -> Path:
    return Path.home() / "Library" / "LaunchAgents" / f"{LAUNCHD_LABEL}.plist"


def default_log_path() -> Path:
    return Path.home() / ".local" / "share" / "crossweave" / "mcp.log"


_NATIVE_BIN_MAGICS = (
    b"\x7fELF",  # Linux ELF
    b"\xfe\xed\xfa\xce",  # Mach-O 32-bit BE
    b"\xfe\xed\xfa\xcf",  # Mach-O 64-bit BE
    b"\xce\xfa\xed\xfe",  # Mach-O 32-bit LE
    b"\xcf\xfa\xed\xfe",  # Mach-O 64-bit LE
    b"\xca\xfe\xba\xbe",  # Mach-O fat BE
    b"\xbe\xba\xfe\xca",  # Mach-O fat LE
    b"MZ",  # Windows PE
)


def _is_native_binary(path: Path) -> bool:
    if not path.is_file() or not os.access(path, os.X_OK):
        return False
    try:
        with path.open("rb") as fh:
            head = fh.read(4)
    except OSError:
        return False
    return any(head.startswith(magic) for magic in _NATIVE_BIN_MAGICS)


def resolve_cw_command() -> list[str]:
    """Return an executable command prefix that invokes `cw` in the active environment.

    Prefers the native Rust `cw` binary when available (so `cw mcp` exposes the
    full native toolset including git_status/git_diff without Python runtime
    dependencies), falling back to the Python CLI launcher otherwise.
    """
    exe_name = "cw.exe" if os.name == "nt" else "cw"
    native_candidates: list[Path] = []

    try:
        found = shutil.which("cw")
    except (AttributeError, OSError):
        found = None
    if found:
        native_candidates.append(Path(found))

    home = Path.home()
    native_candidates.append(home / ".local" / "bin" / exe_name)
    parents = Path(__file__).resolve().parents
    if len(parents) > 2:
        native_candidates.append(parents[2] / "rust" / "target" / "release" / exe_name)
    native_candidates.append(
        home / ".local" / "share" / "crossweave" / "rust" / "target" / "release" / exe_name
    )

    for candidate in native_candidates:
        if _is_native_binary(candidate):
            return [str(candidate)]

    venv_cw = Path(sys.executable).resolve().parent / "cw"
    if venv_cw.is_file() and os.access(venv_cw, os.X_OK):
        return [str(venv_cw)]
    sibling_cw = Path(sys.executable).parent / "cw"
    if sibling_cw.is_file() and os.access(sibling_cw, os.X_OK):
        return [str(sibling_cw)]
    if found:
        return [found]
    return [sys.executable, "-c", "from crossweave.cli import main; main()"]


def _read_env_file(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    if not path.is_file():
        return values
    try:
        for raw in path.read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            key, val = line.split("=", 1)
            values[key.strip()] = val.strip()
    except OSError:
        return {}
    return values


def _write_private_file(path: Path, content: str | bytes, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=str(path.parent), prefix=f".{path.name}.", suffix=".tmp")
    try:
        if isinstance(content, bytes):
            with os.fdopen(fd, "wb") as fh:
                fh.write(content)
        else:
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                fh.write(content)
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def _format_env_file(env_vars: dict[str, str]) -> str:
    lines = [f"{k}={v}" for k, v in env_vars.items() if v != ""]
    return "\n".join(lines) + "\n"


def _systemd_quote(arg: str) -> str:
    if any(ch in arg for ch in (' ', '\t', '"', "'", "\\")):
        escaped = arg.replace("\\", "\\\\").replace('"', '\\"')
        return f'"{escaped}"'
    return arg


def render_systemd_unit(cw_cmd: list[str], env_path: Path) -> str:
    exec_start = " ".join(_systemd_quote(part) for part in [*cw_cmd, "mcp"])
    return (
        "[Unit]\n"
        "Description=Crossweave MCP Server (cw mcp)\n"
        "After=network-online.target\n"
        "Wants=network-online.target\n"
        "\n"
        "[Service]\n"
        "Type=simple\n"
        f"EnvironmentFile={env_path}\n"
        f"ExecStart={exec_start}\n"
        "Restart=on-failure\n"
        "RestartSec=3\n"
        "\n"
        "[Install]\n"
        "WantedBy=default.target\n"
    )


def render_launchd_plist(cw_cmd: list[str], env_vars: dict[str, str], log_path: Path) -> bytes:
    payload = {
        "Label": LAUNCHD_LABEL,
        "ProgramArguments": [*cw_cmd, "mcp"],
        "EnvironmentVariables": {k: v for k, v in env_vars.items() if v != ""},
        "RunAtLoad": True,
        "KeepAlive": {"SuccessfulExit": False},
        "StandardOutPath": str(log_path),
        "StandardErrorPath": str(log_path),
    }
    return plistlib.dumps(payload, fmt=plistlib.FMT_XML, sort_keys=True)


def _run(cmd: list[str], *, check: bool = False) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, text=True, check=check)


def _check_linux_linger() -> bool | None:
    if not shutil.which("loginctl"):
        return None
    user = os.environ.get("USER") or ""
    if not user:
        return None
    res = subprocess.run(
        ["loginctl", "show-user", user, "-p", "Linger"],
        text=True,
        capture_output=True,
    )
    if res.returncode != 0:
        return None
    return "Linger=yes" in res.stdout


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="cw mcp service",
        description="Install and manage `cw mcp` as a user-level background service.",
    )
    sub = parser.add_subparsers(dest="action", required=True)

    p_install = sub.add_parser("install", help="Install and enable the user background service")
    p_install.add_argument(
        "--root",
        default=os.environ.get("CW_MCP_ROOT", "."),
        help="Root directory to expose (default: current directory)",
    )
    p_install.add_argument(
        "--host",
        default=os.environ.get("CW_MCP_HOST", "127.0.0.1"),
        help="Bind host (default: 127.0.0.1)",
    )
    p_install.add_argument(
        "--port",
        type=int,
        default=int(os.environ.get("CW_MCP_PORT", "8788")),
        help="Bind port (default: 8788)",
    )
    p_install.add_argument(
        "--public-url",
        default=os.environ.get("CW_MCP_PUBLIC_URL", ""),
        help="Public HTTPS base URL (e.g. https://xxx.ts.net:8443)",
    )
    p_install.add_argument(
        "--password",
        default=os.environ.get("CW_MCP_PASSWORD", ""),
        help="OAuth login password (reuses existing mcp.env password or auto-generates if omitted)",
    )
    p_install.add_argument(
        "--rotate-password",
        action="store_true",
        help="Generate a new random OAuth login password even if mcp.env already has one",
    )
    p_install.add_argument(
        "--bearer",
        default=os.environ.get("CW_MCP_BEARER", ""),
        help="Optional static Bearer token",
    )
    p_install.add_argument(
        "--allow-write",
        action="store_true",
        help="Enable controlled edit_file tool inside --root",
    )
    p_install.add_argument(
        "--no-sessions",
        action="store_true",
        help="Disable crossweave session history tools",
    )
    p_install.add_argument(
        "--no-auth",
        action="store_true",
        help="Disable OAuth (ONLY for local trusted testing)",
    )
    p_install.add_argument(
        "--no-start",
        action="store_true",
        help="Write and enable service files without starting immediately",
    )

    p_uninstall = sub.add_parser("uninstall", help="Stop, disable, and remove the service")
    p_uninstall.add_argument(
        "--purge",
        action="store_true",
        help="Also delete ~/.config/crossweave/mcp.env",
    )

    sub.add_parser("status", help="Show service status and active configuration")
    sub.add_parser("start", help="Start the service")
    sub.add_parser("stop", help="Stop the service")
    sub.add_parser("restart", help="Restart the service")

    p_logs = sub.add_parser("logs", help="Show recent service logs")
    p_logs.add_argument("-f", "--follow", action="store_true", help="Follow log output")
    p_logs.add_argument("-n", "--lines", type=int, default=50, help="Number of lines (default: 50)")

    return parser


def _install_service(args: argparse.Namespace) -> int:
    root_path = Path(args.root).resolve()
    if not root_path.is_dir():
        print(f"cw mcp service: root directory does not exist: {root_path}", file=sys.stderr)
        return 1

    env_path = default_env_path()
    existing_env = _read_env_file(env_path)

    password = args.password.strip()
    generated_pw = False
    reused_pw = False
    if not args.no_auth:
        if not password:
            if not args.rotate_password and existing_env.get("CW_MCP_PASSWORD"):
                password = existing_env["CW_MCP_PASSWORD"]
                reused_pw = True
            else:
                password = secrets.token_urlsafe(12)
                generated_pw = True

    env_vars: dict[str, str] = {
        "CW_MCP_ROOT": str(root_path),
        "CW_MCP_HOST": args.host,
        "CW_MCP_PORT": str(args.port),
    }
    if args.public_url.strip():
        env_vars["CW_MCP_PUBLIC_URL"] = args.public_url.strip()
    if not args.no_auth and password:
        env_vars["CW_MCP_PASSWORD"] = password
    if args.bearer.strip():
        env_vars["CW_MCP_BEARER"] = args.bearer.strip()
    if args.allow_write:
        env_vars["CW_MCP_ALLOW_WRITE"] = "1"
    if args.no_sessions:
        env_vars["CW_MCP_NO_SESSIONS"] = "1"
    if args.no_auth:
        env_vars["CW_MCP_NO_AUTH"] = "1"

    _write_private_file(env_path, _format_env_file(env_vars), mode=0o600)
    cw_cmd = resolve_cw_command()

    if sys.platform.startswith("linux"):
        if not shutil.which("systemctl"):
            print("cw mcp service: systemctl not found on PATH.", file=sys.stderr)
            return 1
        unit_path = default_systemd_unit_path()
        _write_private_file(unit_path, render_systemd_unit(cw_cmd, env_path), mode=0o644)
        res = _run(["systemctl", "--user", "daemon-reload"])
        if res.returncode != 0:
            return res.returncode
        enable_cmd = ["systemctl", "--user", "enable"]
        if not args.no_start:
            enable_cmd.append("--now")
        enable_cmd.append(SERVICE_NAME)
        res = _run(enable_cmd)
        if res.returncode != 0:
            return res.returncode
        if not args.no_start:
            # Ensure updated env vars take effect even if the service was already running.
            res = _run(["systemctl", "--user", "restart", SERVICE_NAME])
            if res.returncode != 0:
                return res.returncode

        print(f"Installed systemd user service: {unit_path}")
        print(f"Environment file: {env_path}")
        print(f"Root directory ({'read-write' if args.allow_write else 'read-only'}): {root_path}")
        print(f"Endpoint: http://{args.host}:{args.port}/mcp")
        if env_vars.get("CW_MCP_PUBLIC_URL"):
            print(f"Public URL: {env_vars['CW_MCP_PUBLIC_URL']}/mcp")
        if generated_pw:
            print(f"Generated OAuth login password: {password}")
        elif reused_pw:
            print(f"OAuth login password: (reused from {env_path})")
        elif args.no_auth:
            print("WARNING: OAuth is DISABLED (--no-auth)")

        linger = _check_linux_linger()
        if linger is False:
            print(
                "Tip: run 'loginctl enable-linger \"$USER\"' so the service starts at boot before login."
            )
        return 0

    if sys.platform == "darwin":
        if not shutil.which("launchctl"):
            print("cw mcp service: launchctl not found on PATH.", file=sys.stderr)
            return 1
        plist_path = default_launchd_plist_path()
        log_path = default_log_path()
        log_path.parent.mkdir(parents=True, exist_ok=True)
        _write_private_file(
            plist_path,
            render_launchd_plist(cw_cmd, env_vars, log_path),
            mode=0o600,
        )
        domain = f"gui/{os.getuid()}"
        _run(["launchctl", "bootout", domain, str(plist_path)])
        if not args.no_start:
            res = _run(["launchctl", "bootstrap", domain, str(plist_path)])
            if res.returncode != 0:
                return res.returncode

        print(f"Installed launchd LaunchAgent: {plist_path}")
        print(f"Environment file: {env_path}")
        print(f"Log file: {log_path}")
        print(f"Root directory ({'read-write' if args.allow_write else 'read-only'}): {root_path}")
        print(f"Endpoint: http://{args.host}:{args.port}/mcp")
        if env_vars.get("CW_MCP_PUBLIC_URL"):
            print(f"Public URL: {env_vars['CW_MCP_PUBLIC_URL']}/mcp")
        if generated_pw:
            print(f"Generated OAuth login password: {password}")
        elif reused_pw:
            print(f"OAuth login password: (reused from {env_path})")
        elif args.no_auth:
            print("WARNING: OAuth is DISABLED (--no-auth)")
        return 0

    print(
        f"cw mcp service: unsupported platform '{sys.platform}'. "
        "Supported: Linux (systemd --user) and macOS (launchd).",
        file=sys.stderr,
    )
    return 1


def _uninstall_service(purge: bool) -> int:
    env_path = default_env_path()
    if sys.platform.startswith("linux"):
        if shutil.which("systemctl"):
            _run(["systemctl", "--user", "disable", "--now", SERVICE_NAME])
        unit_path = default_systemd_unit_path()
        if unit_path.exists():
            unit_path.unlink()
            print(f"Removed {unit_path}")
        if shutil.which("systemctl"):
            _run(["systemctl", "--user", "daemon-reload"])
    elif sys.platform == "darwin":
        plist_path = default_launchd_plist_path()
        if shutil.which("launchctl"):
            _run(["launchctl", "bootout", f"gui/{os.getuid()}", str(plist_path)])
        if plist_path.exists():
            plist_path.unlink()
            print(f"Removed {plist_path}")
    else:
        print(f"cw mcp service: unsupported platform '{sys.platform}'.", file=sys.stderr)
        return 1

    if purge and env_path.exists():
        env_path.unlink()
        print(f"Removed {env_path}")
    elif env_path.exists():
        print(f"Kept {env_path} (pass --purge to remove)")
    return 0


def _control_service(action: str) -> int:
    if sys.platform.startswith("linux"):
        if not shutil.which("systemctl"):
            print("cw mcp service: systemctl not found on PATH.", file=sys.stderr)
            return 1
        cmd = ["systemctl", "--user", action, SERVICE_NAME]
        if action == "status":
            cmd.append("--no-pager")
        return _run(cmd).returncode

    if sys.platform == "darwin":
        if not shutil.which("launchctl"):
            print("cw mcp service: launchctl not found on PATH.", file=sys.stderr)
            return 1
        domain = f"gui/{os.getuid()}"
        target = f"{domain}/{LAUNCHD_LABEL}"
        plist_path = default_launchd_plist_path()
        if action == "status":
            return _run(["launchctl", "print", target]).returncode
        if action == "start":
            return _run(["launchctl", "bootstrap", domain, str(plist_path)]).returncode
        if action == "stop":
            return _run(["launchctl", "bootout", domain, str(plist_path)]).returncode
        if action == "restart":
            _run(["launchctl", "bootout", domain, str(plist_path)])
            return _run(["launchctl", "bootstrap", domain, str(plist_path)]).returncode

    print(f"cw mcp service: unsupported platform '{sys.platform}'.", file=sys.stderr)
    return 1


def _logs_service(follow: bool, lines: int) -> int:
    if sys.platform.startswith("linux"):
        if not shutil.which("journalctl"):
            print("cw mcp service: journalctl not found on PATH.", file=sys.stderr)
            return 1
        cmd = ["journalctl", "--user", "-u", SERVICE_NAME, "-n", str(lines), "--no-pager"]
        if follow:
            cmd.append("-f")
        return _run(cmd).returncode

    if sys.platform == "darwin":
        log_path = default_log_path()
        if not log_path.exists():
            print(f"No log file found at {log_path}")
            return 0
        cmd = ["tail", "-n", str(lines)]
        if follow:
            cmd.append("-f")
        cmd.append(str(log_path))
        return _run(cmd).returncode

    print(f"cw mcp service: unsupported platform '{sys.platform}'.", file=sys.stderr)
    return 1


def cmd_mcp_service(argv: list[str]) -> int:
    """CLI entry point for `cw mcp service ...`."""
    parser = _build_parser()
    args = parser.parse_args(argv)

    if args.action == "install":
        return _install_service(args)
    if args.action == "uninstall":
        return _uninstall_service(purge=args.purge)
    if args.action in ("status", "start", "stop", "restart"):
        return _control_service(args.action)
    if args.action == "logs":
        return _logs_service(follow=args.follow, lines=args.lines)
    return 1
