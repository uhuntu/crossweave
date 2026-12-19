import json
import os

import pytest

from crossweave import update


@pytest.fixture(autouse=True)
def _no_real_system_package_manager(monkeypatch, request):
    if "system_package_manager" not in request.node.name:
        monkeypatch.setattr(update, "system_package_manager", lambda _exe: None)
    if "run_update_command_pty" not in request.node.name:
        monkeypatch.setattr(update, "_run_pty_confirm", lambda *a, **kw: None)
        monkeypatch.setattr(update, "_is_interactive_tty", lambda: False)


def test_detect_repo_dir_finds_git_root(tmp_path):
    repo = tmp_path / "crossweave"
    (repo / ".git").mkdir(parents=True)
    package_dir = repo / "src" / "crossweave"
    package_dir.mkdir(parents=True)

    assert update.detect_repo_dir(str(package_dir)) == str(repo)


def test_detect_repo_dir_none_for_pip_install(tmp_path):
    # No .git two levels up -- looks like a site-packages install.
    package_dir = tmp_path / "site-packages" / "crossweave"
    package_dir.mkdir(parents=True)

    assert update.detect_repo_dir(str(package_dir)) is None


def test_cmd_update_git_install_runs_git_pull(monkeypatch, capsys):
    monkeypatch.setattr(update, "detect_repo_dir", lambda _pkg: "/some/repo")

    calls = []

    class FakeResult:
        returncode = 0

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    with pytest.raises(SystemExit) as exc_info:
        update.cmd_update([])

    assert exc_info.value.code == 0
    assert calls == [["git", "-C", "/some/repo", "pull", "--ff-only"]]
    assert "Updating git install" in capsys.readouterr().out


def test_cmd_update_pip_install_runs_pip_upgrade(monkeypatch, capsys):
    monkeypatch.setattr(update, "detect_repo_dir", lambda _pkg: None)

    calls = []

    class FakeResult:
        returncode = 0

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)
    monkeypatch.setattr(update.sys, "executable", "/fake/python")

    with pytest.raises(SystemExit) as exc_info:
        update.cmd_update([])

    assert exc_info.value.code == 0
    assert calls == [["/fake/python", "-m", "pip", "install", "--upgrade", "crossweave"]]
    assert "Updating pip install" in capsys.readouterr().out


def test_cmd_update_propagates_nonzero_exit(monkeypatch):
    monkeypatch.setattr(update, "detect_repo_dir", lambda _pkg: "/some/repo")

    class FakeResult:
        returncode = 1

    monkeypatch.setattr(update.subprocess, "run", lambda *a, **kw: FakeResult())

    with pytest.raises(SystemExit) as exc_info:
        update.cmd_update([])
    assert exc_info.value.code == 1


def test_cmd_update_rejects_extra_arguments(capsys):
    with pytest.raises(SystemExit) as exc_info:
        update.cmd_update(["--bogus"])
    assert exc_info.value.code == 1
    assert "unexpected argument" in capsys.readouterr().err


def test_update_self_retries_a_failed_git_pull(monkeypatch):
    """The pull is small, but this network drops TLS connections at random:
    one that died on SSL_ERROR_SYSCALL succeeded on the very next try
    (live 2026-10-07). The self-update used to get a single attempt."""
    monkeypatch.setattr(update, "detect_repo_dir", lambda _pkg: "/some/repo")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult(1 if len(calls) == 1 else 0)  # fails once, then succeeds

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_self() == 0
    assert len(calls) == 2


def test_update_self_retry_goes_via_proxy(monkeypatch):
    monkeypatch.setattr(update, "detect_repo_dir", lambda _pkg: "/some/repo")
    monkeypatch.setenv(update.UPDATE_PROXY_ENV, "http://127.0.0.1:7897")
    monkeypatch.setenv("no_proxy", "example.invalid")

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    envs = []

    def fake_run(argv, **kwargs):
        envs.append(kwargs.get("env"))
        return FakeResult(1 if len(envs) == 1 else 0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_self() == 0
    assert envs[0] is None  # first attempt stays direct
    assert envs[1]["http_proxy"] == "http://127.0.0.1:7897"
    assert envs[1]["https_proxy"] == "http://127.0.0.1:7897"
    assert "no_proxy" not in envs[1]


def test_update_self_gives_up_after_exhausting_retries(monkeypatch):
    monkeypatch.setattr(update, "detect_repo_dir", lambda _pkg: "/some/repo")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        returncode = 1

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_self() != 0
    assert len(calls) == 1 + update.SELF_UPDATE_RETRIES


def test_update_self_does_not_retry_a_failure_a_retry_cannot_fix(monkeypatch, capsys):
    """A dirty worktree fails identically on every attempt: retrying only
    repeats the error, and a network/proxy hint would point at the wrong
    problem entirely."""
    monkeypatch.setattr(update, "detect_repo_dir", lambda _pkg: "/some/repo")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        returncode = 1
        stdout = ("error: cannot pull with rebase: You have unstaged changes.\n"
                  "error: Please commit or stash them.\n")

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_self() != 0
    assert len(calls) == 1  # no retries
    err = capsys.readouterr().err
    assert "not retried" in err
    assert update.UPDATE_PROXY_ENV not in err  # not a network problem


def test_update_self_hints_at_the_proxy_when_it_keeps_failing(monkeypatch, capsys):
    monkeypatch.setattr(update, "detect_repo_dir", lambda _pkg: "/some/repo")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        returncode = 1

    monkeypatch.setattr(update.subprocess, "run", lambda *a, **kw: FakeResult())

    assert update.update_self() != 0
    err = capsys.readouterr().err
    assert "hint:" in err
    assert update.UPDATE_PROXY_ENV in err


# ---------- update_tools ----------

def test_update_tools_skips_missing_binaries(monkeypatch, capsys):
    monkeypatch.setattr(update.shutil, "which", lambda _tool: None)
    calls = []
    monkeypatch.setattr(update.subprocess, "run", lambda argv, **kw: calls.append(argv))

    assert update.update_tools() == 0
    assert calls == []
    out = capsys.readouterr().out
    assert "claude: not installed, skipping" in out
    assert "codex: not installed, skipping" in out
    assert "kimi: not installed, skipping" in out
    assert "step: not installed, skipping" in out


def test_update_tools_runs_each_installed_tools_update_command(monkeypatch):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    calls = []

    class FakeResult:
        returncode = 0

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert calls == [["claude", "update"], ["codex", "update"],
                     ["kimi", "update", "--yes"], ["step", "update"],
                     ["pi", "update"], ["opencode", "upgrade"],
                     ["agy", "update"], ["kiro-cli", "update"],
                     ["mcode", "update"]]


def test_update_tools_prints_hint_when_claude_fails(monkeypatch, capsys):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    codes = {"claude": 1, "codex": 0, "kimi": 0}
    monkeypatch.setattr(update.subprocess, "run",
                        lambda argv, **kw: FakeResult(codes.get(argv[0], 0)))

    update.update_tools()

    err = capsys.readouterr().err
    assert "hint:" in err
    assert "downloads.claude.ai" in err


def test_update_tools_retries_claude_and_succeeds_without_hint(monkeypatch, capsys):
    """Regression test: claude's own updater has no fallback mirror and can
    hit its internal download deadline on a slow-but-working connection --
    confirmed live, a failed claude update succeeded on a bare retry with
    no other change. update_tools should retry claude automatically rather
    than giving up (and printing the hint) after a single failure."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv[0])
        if argv[0] == "claude" and calls.count("claude") == 1:
            return FakeResult(1)  # fails first attempt
        return FakeResult(0)  # succeeds on retry (and codex/kimi succeed normally)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert calls.count("claude") == 2
    assert "hint:" not in capsys.readouterr().err


def test_update_tools_gives_up_after_exhausting_retries(monkeypatch):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        returncode = 1

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv[0])
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() != 0
    # 1 initial attempt + TOOL_UPDATE_RETRIES["claude"] retries, then give up
    assert calls.count("claude") == 1 + update.TOOL_UPDATE_RETRIES["claude"]


def test_update_tools_retries_kimi(monkeypatch):
    """kimi's update check intermittently hangs at connect time; a bare retry
    usually gets through, same failure class as claude."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    seen = []

    def fake_run(argv, **kwargs):
        seen.append(argv[0])
        if argv[0] == "kimi" and seen.count("kimi") == 1:
            return FakeResult(1)  # failed check, then succeeds on retry
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    # failed once, then succeeded on the first retry (didn't need all of them)
    assert seen.count("kimi") == 2


def test_update_tools_first_attempt_is_direct_retry_goes_via_proxy(monkeypatch):
    """With CROSSWEAVE_UPDATE_PROXY set, a failed codex update retries through
    the proxy (and succeeds): this network severs codex's ~146MB direct
    transfer at ~60MB every time, while the proxy path completes in a minute.

    no_proxy here lists no release host, so codex's first attempt is a plain
    inherited one -- see test_update_tools_codex_proxy_retry_still_strips_no_proxy
    for the shape where it does."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setenv(update.UPDATE_PROXY_ENV, "http://127.0.0.1:7897")
    monkeypatch.setenv("no_proxy", "example.invalid")
    monkeypatch.setenv("NO_PROXY", "example.invalid")

    seen = []

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    def fake_run(argv, **kwargs):
        seen.append((argv[0], kwargs.get("env")))
        if argv[0] == "codex" and len([s for s in seen if s[0] == "codex"]) == 1:
            return FakeResult(1)  # direct attempt fails...
        return FakeResult(0)  # ...proxy retry succeeds

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0

    codex_attempts = [env for tool, env in seen if tool == "codex"]
    assert len(codex_attempts) == 2
    # first attempt: direct (env=None means inherit-as-is)
    assert codex_attempts[0] is None
    # retry: forced through the proxy, no_proxy exemptions stripped
    retry_env = codex_attempts[1]
    assert retry_env["http_proxy"] == "http://127.0.0.1:7897"
    assert retry_env["https_proxy"] == "http://127.0.0.1:7897"
    assert "no_proxy" not in retry_env


def test_update_tools_retry_stays_direct_when_no_proxy_configured(monkeypatch):
    """No proxy configured, and no release host to drop either, so every tool
    inherits the environment exactly as it is."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)
    monkeypatch.setenv("no_proxy", "localhost,.kimi.com")
    monkeypatch.setenv("NO_PROXY", "localhost,.kimi.com")

    class FakeResult:
        returncode = 0

    envs = []

    def fake_run(argv, **kwargs):
        envs.append(kwargs.get("env"))
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert envs and all(env is None for env in envs)


def test_release_host_env_none_without_a_drop_entry():
    assert update._release_host_env("claude") is None
    assert update._release_host_env("no-such-tool") is None


def _no_proxy(env):
    """env's no_proxy value. Windows folds environment names to upper case,
    so a copy of os.environ there holds only NO_PROXY."""
    return env["no_proxy"] if "no_proxy" in env else env["NO_PROXY"]


def test_release_host_env_drops_only_the_release_hosts(monkeypatch):
    monkeypatch.setenv("no_proxy",
                       ".kimi.com,localhost,github.com,githubusercontent.com,"
                       ".openai.com,qoder.com.cn,.volcengine.com")
    monkeypatch.setenv("NO_PROXY", os.environ["no_proxy"])

    env = update._release_host_env("codex")

    assert env is not None
    assert _no_proxy(env) == env["NO_PROXY"] == (
        ".kimi.com,localhost,qoder.com.cn,.volcengine.com")
    # the process environment is left alone for the next tool
    assert os.environ["no_proxy"].split(",")[2] == "github.com"


def test_release_host_env_recognizes_a_wildcard_spelling(monkeypatch):
    monkeypatch.setenv("no_proxy", "localhost,*.github.com")

    env = update._release_host_env("codex")

    assert _no_proxy(env) == "localhost"


def test_release_host_env_drops_the_npm_registry_for_opencode(monkeypatch):
    """opencode's fallback installs OpenCode 2 from npm, so the registry has to
    be routable too -- codex never touches it and keeps those entries."""
    monkeypatch.setenv("no_proxy", "localhost,github.com,registry.npmjs.org,.npmjs.org")
    monkeypatch.setenv("NO_PROXY", "localhost,github.com,registry.npmjs.org,.npmjs.org")

    assert _no_proxy(update._release_host_env("opencode")) == "localhost"
    assert _no_proxy(update._release_host_env("codex")) == (
        "localhost,registry.npmjs.org,.npmjs.org")


def test_release_host_env_none_when_nothing_matches(monkeypatch):
    monkeypatch.setenv("no_proxy", "localhost,.kimi.com")
    monkeypatch.setenv("NO_PROXY", "localhost,.kimi.com")

    assert update._release_host_env("codex") is None


def test_update_tools_codex_first_attempt_bypasses_release_hosts(monkeypatch):
    """codex's ~190MB GitHub Releases asset is what a throttled direct route
    kills, so its first attempt drops just the release hosts from no_proxy and
    keeps the rest of the user's bypass list (kimi, qoder, ...) intact."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setenv("no_proxy",
                       ".kimi.com,localhost,github.com,githubusercontent.com,"
                       ".openai.com,qoder.com.cn")
    monkeypatch.setenv("NO_PROXY", os.environ["no_proxy"])

    seen = []

    class FakeResult:
        returncode = 0

    monkeypatch.setattr(update.subprocess, "run",
                        lambda argv, **kw: seen.append((argv[0], kw.get("env")))
                        or FakeResult())

    assert update.update_tools() == 0

    envs = dict(seen)
    # every tool with a release-host entry gets the narrowed list, ...
    for tool in update.TOOL_UPDATE_NOPROXY_DROP:
        assert _no_proxy(envs[tool]) == ".kimi.com,localhost,qoder.com.cn"
        assert envs[tool]["NO_PROXY"] == ".kimi.com,localhost,qoder.com.cn"
    # ... and every other tool inherits the environment untouched
    for tool, _argv in update.TOOL_UPDATE_CMD.items():
        if tool not in update.TOOL_UPDATE_NOPROXY_DROP:
            assert envs[tool] is None


def test_update_tools_codex_proxy_retry_still_strips_no_proxy(monkeypatch):
    """The narrowed first attempt does not weaken the proxy retry: it still
    forces the proxy and strips every exemption."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setenv(update.UPDATE_PROXY_ENV, "http://127.0.0.1:7897")
    monkeypatch.setenv("no_proxy", "localhost,github.com,.kimi.com")
    monkeypatch.setenv("NO_PROXY", "localhost,github.com,.kimi.com")

    seen = []

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    def fake_run(argv, **kwargs):
        seen.append((argv[0], kwargs.get("env")))
        if argv[0] == "codex" and len([s for s in seen if s[0] == "codex"]) == 1:
            return FakeResult(1)
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0

    first, retry = [env for tool, env in seen if tool == "codex"]
    assert _no_proxy(first) == "localhost,.kimi.com"
    assert retry["http_proxy"] == "http://127.0.0.1:7897"
    assert "no_proxy" not in retry
    assert "NO_PROXY" not in retry


# ---------- opencode's timeout fallback ----------

def test_update_tools_proxy_retry_skips_tools_with_an_installer_fallback(
    monkeypatch
):
    """The implicit "one more attempt via the proxy" belongs to the command
    that actually downloads.  opencode has an installer-script fallback and
    gets the proxy retry there (fb_retries), so its own updater must not be
    re-run first -- each attempt costs opencode's whole deadline."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setattr(update, "_platform_name", lambda: "posix")
    monkeypatch.setenv(update.UPDATE_PROXY_ENV, "http://127.0.0.1:7897")

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        if argv[0] == "opencode" and argv[1] == "upgrade":
            return FakeResult(1, "Timed out\n")
        return FakeResult(0, "Installing opencode version: 2.2.7\n")

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert [c for c in calls if c[0] == "opencode"] == [["opencode", "upgrade"]]
    assert len([c for c in calls if c[0] == "bash"]) == 1


def test_update_tools_codex_still_earns_the_implicit_proxy_retry(monkeypatch):
    """codex has no installer-script fallback (its fallback is the Python
    GitHub-Releases install), so the implicit proxy retry still applies."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setenv(update.UPDATE_PROXY_ENV, "http://127.0.0.1:7897")
    monkeypatch.setenv("no_proxy", "example.invalid")
    monkeypatch.setenv("NO_PROXY", "example.invalid")

    seen = []

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    def fake_run(argv, **kwargs):
        seen.append((argv[0], kwargs.get("env")))
        if argv[0] == "codex" and len([s for s in seen if s[0] == "codex"]) == 1:
            return FakeResult(1)
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert len([s for s in seen if s[0] == "codex"]) == 2


def test_update_tools_falls_back_to_install_script_when_opencode_times_out(
    monkeypatch, capsys
):
    """opencode's own updater waits less long than a ~116MB GitHub Releases
    asset needs on a throttled route (live 2026-11-11: "Timed out" on every
    attempt, direct and through the proxy).  Its install script downloads the
    same asset with no deadline, so a timeout routes there."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setattr(update, "_platform_name", lambda: "posix")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        if argv[0] == "opencode" and argv[1] == "upgrade":
            return FakeResult(1, "The OpenCode installer failed\nTimed out\n")
        return FakeResult(0, "Installing opencode version: 2.2.7\n")

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    # exactly one attempt of its own updater, then the fallback: opencode's
    # deadline is the expensive part, so retrying it only delays the installer
    assert [c for c in calls if c[0] == "opencode"] == [["opencode", "upgrade"]]
    bash_calls = [c for c in calls if c[0] == "bash"]
    assert len(bash_calls) == 1
    assert bash_calls[0][:2] == ["bash", "-c"]
    # the v2 installer: opencode.ai/install is OpenCode 1's and would downgrade
    assert "opencode.ai/v2/install" in bash_calls[0][2]
    out = capsys.readouterr().out
    assert "install script" in out


def test_update_tools_no_install_script_fallback_for_other_opencode_failures(
    monkeypatch
):
    """A timeout is not every failure: an unrelated opencode error must not
    trigger a ~116MB download through the installer."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setattr(update, "_platform_name", lambda: "posix")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        if argv[0] == "opencode":
            return FakeResult(1, "Upgrade failed: permission denied\n")
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() != 0
    assert [c for c in calls if c[0] == "bash"] == []


def test_update_tools_no_hint_when_kimi_fails(monkeypatch, capsys):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    codes = {"claude": 0, "codex": 0, "kimi": 1}
    monkeypatch.setattr(update.subprocess, "run",
                        lambda argv, **kw: FakeResult(codes.get(argv[0], 0)))

    update.update_tools()

    assert "hint:" not in capsys.readouterr().err


def test_update_tools_prints_proxy_hint_when_codex_fails(monkeypatch, capsys):
    """codex's ~146MB asset dies at ~60MB on networks that sever long transfers;
    the failure hint should point at the proxy escape hatch."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    codes = {"claude": 0, "codex": 1, "kimi": 0}
    monkeypatch.setattr(update.subprocess, "run",
                        lambda argv, **kw: FakeResult(codes.get(argv[0], 0)))

    update.update_tools()

    err = capsys.readouterr().err
    assert "hint:" in err
    assert update.UPDATE_PROXY_ENV in err


def test_update_tools_detects_codex_curl_failure_hidden_by_zero_exit(monkeypatch, capsys):
    """Codex 0.160.1 pipes curl into sh without pipefail, then prints a
    success banner even when curl's TLS connection failed."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        returncode = 0
        stdout = ""

    def fake_run(argv, **kwargs):
        result = FakeResult()
        if argv[0] == "codex":
            result.stdout = (
                "curl: (35) TLS connect error: unexpected eof while reading\n"
                "🎉 Update ran successfully! Please restart Codex.\n"
            )
        return result

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() != 0
    captured = capsys.readouterr()
    assert "reported success after its installer failed" in captured.err
    assert update.UPDATE_PROXY_ENV in captured.err
    assert "curl: (35)" in captured.out


def test_update_tools_ignores_codex_curl_failure_when_the_install_recovered(
    monkeypatch, capsys
):
    """A curl diagnostic against the primary host is not a failed update when
    install.sh falls back to GitHub Releases and installs anyway.  Seen live
    2026-10-08: `curl: (28) SSL connection timeout`, then the fallback warning,
    then a real install of 0.161.0, exit 0 -- `cw update` must not fail codex
    for that, nor print the proxy hint for a network the fallback routed around.

    Note what is absent from this fixture: install.sh never ran, so there is no
    "==> Updating Codex CLI from" line -- which is what separates this from the
    recovered case, since codex's own success banner appears in both."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        returncode = 0
        stdout = ""

    def fake_run(argv, **kwargs):
        result = FakeResult()
        if argv[0] == "codex":
            result.stdout = (
                "curl: (28) SSL connection timeout\n"
                "WARNING: releases.openai.com is unavailable; falling back to "
                "GitHub Releases.\n"
                "==> Updating Codex CLI from 0.160.1 to 0.161.0\n"
                "==> Detected platform: Linux (x64)\n"
                "==> Codex CLI 0.161.0 installed successfully.\n"
                "\n"
                "🎉 Update ran successfully! Please restart Codex.\n"
            )
        return result

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    captured = capsys.readouterr()
    assert "reported success after its installer failed" not in captured.err
    assert "hint:" not in captured.err
    # the updater's own output is still shown, curl diagnostic included
    assert "curl: (28)" in captured.out


def test_update_tools_reports_worst_exit_code_but_keeps_going(monkeypatch):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    # An ambient proxy must not change the call count: the proxy retry is a
    # fallback that only exists when UPDATE_PROXY_ENV is configured, and the
    # first attempt is always direct.
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code):
            self.returncode = code

    codes = {"claude": 0, "codex": 3, "kimi": 0, "step": 0}
    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult(codes.get(argv[0], 0))

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 3
    # every installed tool still ran despite codex failing
    assert len(calls) == len(update.TOOL_UPDATE_CMD)


# ---------- step's busy-binary fallback ----------

def test_update_tools_falls_back_to_install_script_when_step_binary_is_busy(
    monkeypatch, capsys
):
    """step's self-updater writes over its own running executable and dies with
    ETXTBSY on every run (live 2026-10-13). update_tools should recognize that
    failure and rerun the update through step's install script, which downloads
    to a temp file and mv's into place."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setattr(update, "_platform_name", lambda: "posix")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        if argv[0] == "step":
            return FakeResult(1, "Step update failed: ETXTBSY: text file is "
                                 "busy, open '/home/hunt/.stepcode/bin/step'\n")
        # the fallback install script succeeds
        return FakeResult(0, "installed StepCode 0.1.4 to /home/hunt/.stepcode/bin/step\n")

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert [c for c in calls if c[0] == "step"] == [["step", "update"]]
    bash_calls = [c for c in calls if c[0] == "bash"]
    assert len(bash_calls) == 1
    assert bash_calls[0][:2] == ["bash", "-c"]
    assert "install.sh" in bash_calls[0][2]
    out = capsys.readouterr().out
    assert "install script" in out


@pytest.mark.parametrize("pwsh", ["C:/Program Files/PowerShell/7/pwsh.exe", None])
def test_update_tools_falls_back_to_powershell_installer_for_windows_archive(
    monkeypatch, capsys, pwsh
):
    """Step 0.1.3 cannot recognize the current Windows release archive, but
    the official PowerShell installer can, so cw should use it as a fallback."""
    monkeypatch.setattr(
        update.shutil, "which",
        lambda tool: pwsh if tool == "pwsh.exe" else f"C:/bin/{tool}.exe",
    )
    monkeypatch.setattr(update, "_platform_name", lambda: "nt")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        if argv[0] == "step":
            return FakeResult(1, "Step update failed: release archive does not contain the Step binary\n")
        return FakeResult(0, "installed StepCode 0.1.4\n")

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    ps_calls = [c for c in calls if c[0] == (pwsh or "powershell.exe")]
    assert len(ps_calls) == 1
    assert "install.ps1" in ps_calls[0][-1]
    assert "install script" in capsys.readouterr().out


def test_update_tools_no_fallback_when_step_fails_for_other_reasons(monkeypatch):
    """Only the busy-binary marker triggers the fallback; an ordinary step
    failure (network, auth, ...) must not silently rerun an install script."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    calls = []

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult(1, "Step update failed: network unreachable\n")

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() != 0
    assert [c[0] for c in calls].count("step") == 1
    assert not any(c[0] == "bash" for c in calls)


def test_update_tools_step_fallback_detects_curl_failure_hidden_by_zero_exit(
    monkeypatch, capsys
):
    """The fallback pipes curl into bash without pipefail: a dead curl leaves
    bash reading empty input, exiting 0 -- same false-success shape as codex's
    own updater, and it must not count as an updated step."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.setattr(update, "_platform_name", lambda: "posix")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    def fake_run(argv, **kwargs):
        if argv[0] == "step":
            return FakeResult(1, "Step update failed: ETXTBSY: text file is busy\n")
        return FakeResult(0, "curl: (28) SSL connection timeout\n")

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() != 0
    captured = capsys.readouterr()
    assert "reported success after its installer failed" in captured.err


# ---------- codex's dead-install-script fallback ----------

CODEX_DEAD_SCRIPT_OUTPUT = (
    "Updating Codex via `powershell -ExecutionPolicy Bypass -c "
    "'$env:CODEX_NON_INTERACTIVE=1; irm https://chatgpt.com/codex/install.ps1 | iex'`...\n"
    "irm : Remote server returned error: (404) Not Found.\n"
)

CODEX_UNDETECTED_INSTALL_OUTPUT = (
    "Error: Could not detect the Codex installation method. "
    "Please update manually: https://developers.openai.com/codex/cli/\n"
)


def test_update_tools_codex_404_install_script_runs_direct_install(monkeypatch, capsys):
    """OpenAI's install script 404s (live 2026-10-24), so `codex update` dies
    before any download.  cw should recognize the script-shaped failure and
    install the GitHub Releases package itself."""
    _assert_codex_failure_runs_direct_install(monkeypatch, capsys,
                                              CODEX_DEAD_SCRIPT_OUTPUT)


def test_update_tools_codex_undetected_install_method_runs_direct_install(
    monkeypatch, capsys
):
    """0.164+'s updater no longer runs the install script; it fails to detect
    this install and asks for a manual update instead (live 2026-10-24).  The
    fallback must cover that shape too."""
    _assert_codex_failure_runs_direct_install(monkeypatch, capsys,
                                              CODEX_UNDETECTED_INSTALL_OUTPUT)


def _assert_codex_failure_runs_direct_install(monkeypatch, capsys, codex_output):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    def fake_run(argv, **kwargs):
        if argv[0] == "codex":
            return FakeResult(1, codex_output)
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    from crossweave import codexpkg
    calls = []
    monkeypatch.setattr(codexpkg, "install_latest", lambda proxy=None: calls.append(proxy) or 0)

    assert update.update_tools() == 0
    assert calls == [None]
    out = capsys.readouterr().out
    assert "cannot install this release" in out
    assert "GitHub Releases" in out


def test_update_tools_codex_direct_install_failure_still_reports_and_hints(
    monkeypatch, capsys
):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    def fake_run(argv, **kwargs):
        if argv[0] == "codex":
            return FakeResult(1, CODEX_DEAD_SCRIPT_OUTPUT)
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    from crossweave import codexpkg
    monkeypatch.setattr(codexpkg, "install_latest", lambda proxy=None: 1)

    assert update.update_tools() != 0
    err = capsys.readouterr().err
    assert "hint:" in err
    assert update.UPDATE_PROXY_ENV in err


def test_update_tools_codex_failure_without_script_marker_gets_no_direct_install(
    monkeypatch, capsys
):
    """Only the script-shaped failure triggers a ~350MB download; an ordinary
    codex crash (here: a segfault) must not."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    def fake_run(argv, **kwargs):
        if argv[0] == "codex":
            return FakeResult(1, "Segmentation fault (core dumped)\n")
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    from crossweave import codexpkg
    monkeypatch.setattr(codexpkg, "install_latest",
                        lambda proxy=None: pytest.fail("direct install attempted"))

    assert update.update_tools() != 0
    assert "GitHub Releases" not in capsys.readouterr().out


# ---------- cmd_update dispatch modes ----------

def test_cmd_update_tools_mode_only_updates_tools(monkeypatch):
    self_calls = []
    tools_calls = []
    monkeypatch.setattr(update, "update_self", lambda: self_calls.append(1) or 0)
    monkeypatch.setattr(update, "update_tools", lambda: tools_calls.append(1) or 0)

    with pytest.raises(SystemExit) as exc_info:
        update.cmd_update(["tools"])

    assert exc_info.value.code == 0
    assert self_calls == []
    assert tools_calls == [1]


def test_cmd_update_all_mode_updates_both(monkeypatch):
    self_calls = []
    tools_calls = []
    monkeypatch.setattr(update, "update_self", lambda: self_calls.append(1) or 0)
    monkeypatch.setattr(update, "update_tools", lambda: tools_calls.append(1) or 0)

    with pytest.raises(SystemExit) as exc_info:
        update.cmd_update(["all"])

    assert exc_info.value.code == 0
    assert self_calls == [1]
    assert tools_calls == [1]


def test_cmd_update_bare_mode_only_updates_self(monkeypatch):
    self_calls = []
    tools_calls = []
    monkeypatch.setattr(update, "update_self", lambda: self_calls.append(1) or 0)
    monkeypatch.setattr(update, "update_tools", lambda: tools_calls.append(1) or 0)

    with pytest.raises(SystemExit) as exc_info:
        update.cmd_update([])

    assert exc_info.value.code == 0
    assert self_calls == [1]
    assert tools_calls == []


def test_cmd_update_rejects_unknown_target(capsys):
    with pytest.raises(SystemExit) as exc_info:
        update.cmd_update(["bogus"])
    assert exc_info.value.code == 1
    assert "unexpected argument" in capsys.readouterr().err


# ---------- mise_upgrade_command ----------

def test_mise_upgrade_command_returns_none_for_non_mise_binary(monkeypatch, tmp_path):
    monkeypatch.setenv("MISE_DATA_DIR", str(tmp_path / "mise"))
    assert update.mise_upgrade_command("codex", str(tmp_path / "usr/bin/codex")) is None


def test_mise_upgrade_command_resolves_active_mise_install(monkeypatch, tmp_path):
    mise_dir = tmp_path / "mise"
    install_dir = mise_dir / "installs" / "npm-openai-codex" / "1.0.0"
    exe = install_dir / "bin" / "codex"
    exe.parent.mkdir(parents=True)
    exe.write_text("")

    monkeypatch.setenv("MISE_DATA_DIR", str(mise_dir))
    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/mise" if name == "mise" else None)

    def fake_check_output(argv, **kwargs):
        if argv[1] == "which":
            return str(exe) + "\n"
        if argv[1] == "ls":
            return update.json.dumps({
                "npm:@openai/codex": [
                    {"active": True, "install_path": str(install_dir)},
                ]
            })
        raise AssertionError(f"unexpected argv: {argv}")

    monkeypatch.setattr(update.subprocess, "check_output", fake_check_output)

    assert update.mise_upgrade_command("codex", str(exe)) == [
        "/usr/bin/mise", "upgrade", "--bump", "npm:@openai/codex"
    ]


def test_mise_upgrade_command_ignores_inactive_mise_install(monkeypatch, tmp_path):
    mise_dir = tmp_path / "mise"
    old_dir = mise_dir / "installs" / "npm-openai-codex" / "0.9.0"
    new_dir = mise_dir / "installs" / "npm-openai-codex" / "1.0.0"
    old_exe = old_dir / "bin" / "codex"
    new_exe = new_dir / "bin" / "codex"
    old_exe.parent.mkdir(parents=True)
    new_exe.parent.mkdir(parents=True)
    old_exe.write_text("")
    new_exe.write_text("")

    monkeypatch.setenv("MISE_DATA_DIR", str(mise_dir))
    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/mise" if name == "mise" else None)

    def fake_check_output(argv, **kwargs):
        if argv[1] == "which":
            return str(new_exe) + "\n"
        if argv[1] == "ls":
            return update.json.dumps({
                "npm:@openai/codex": [
                    {"active": True, "install_path": str(new_dir)},
                ]
            })
        raise AssertionError(f"unexpected argv: {argv}")

    monkeypatch.setattr(update.subprocess, "check_output", fake_check_output)

    assert update.mise_upgrade_command("codex", str(old_exe)) is None


# ---------- npm_upgrade_command ----------

def test_npm_upgrade_command_detects_opencode_windows_cmd_shim(monkeypatch, tmp_path):
    prefix = tmp_path / "node22"
    prefix.mkdir()
    shim = prefix / "opencode.cmd"
    shim.write_text(
        '@ECHO off\r\n'
        '"%dp0%\\node_modules\\@opencode\\cli\\bin\\opencode.exe"   %*\r\n',
        encoding="utf-8",
    )
    monkeypatch.setattr(update.shutil, "which", lambda name: str(prefix / "npm.cmd") if name == "npm" else None)

    assert update.npm_upgrade_command("opencode", str(shim)) == [
        "npm", "install", "-g", "@opencode/cli@latest"
    ]


def test_npm_upgrade_command_detects_unscoped_node_modules_target(monkeypatch, tmp_path):
    target = tmp_path / "lib" / "node_modules" / "opencode-ai" / "bin" / "opencode"
    target.parent.mkdir(parents=True)
    target.write_text("", encoding="utf-8")
    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/npm" if name == "npm" else None)

    assert update.npm_upgrade_command("opencode", str(target)) == [
        "npm", "install", "-g", "opencode-ai@latest"
    ]


def test_npm_upgrade_command_ignores_other_tools_and_missing_npm(monkeypatch, tmp_path):
    prefix = tmp_path / "node22"
    prefix.mkdir()
    shim = prefix / "pi.cmd"
    shim.write_text('"%dp0%\\node_modules\\@mariozechner\\pi-coding-agent\\cli.js" %*\r\n')
    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/npm" if name == "npm" else None)
    assert update.npm_upgrade_command("pi", str(shim)) is None

    monkeypatch.setattr(update.shutil, "which", lambda _name: None)
    oc_shim = prefix / "opencode.cmd"
    oc_shim.write_text('"%dp0%\\node_modules\\@opencode\\cli\\bin\\opencode.exe" %*\r\n')
    assert update.npm_upgrade_command("opencode", str(oc_shim)) is None


def test_update_tools_updates_npm_installed_opencode_via_npm(monkeypatch, tmp_path, capsys):
    prefix = tmp_path / "node22"
    prefix.mkdir()
    shim = prefix / "opencode.cmd"
    shim.write_text('"%dp0%\\node_modules\\@opencode\\cli\\bin\\opencode.exe" %*\r\n')
    npm_cmd = prefix / "npm.cmd"
    npm_cmd.write_text("")

    def fake_which(name):
        if name == "opencode":
            return str(shim)
        if name == "npm":
            return str(npm_cmd)
        return None

    monkeypatch.setattr(update.shutil, "which", fake_which)
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)
    monkeypatch.setenv("no_proxy", "localhost,registry.npmjs.org")

    calls = []

    class FakeResult:
        returncode = 0

    def fake_run(argv, **kwargs):
        calls.append((argv, kwargs.get("env")))
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert len(calls) == 1
    argv, env = calls[0]
    assert argv[-4:] == ["npm", "install", "-g", "@opencode/cli@latest"]
    no_proxy = (env or {}).get("no_proxy") or (env or {}).get("NO_PROXY") or ""
    assert env is not None and "registry.npmjs.org" not in no_proxy and "localhost" in no_proxy
    assert "Updating opencode via npm" in capsys.readouterr().out


# ---------- system_package_manager ----------

def test_system_package_manager_detects_pacman_dpkg_and_rpm(monkeypatch, tmp_path):
    exe = tmp_path / "claude"
    exe.write_text("")
    monkeypatch.setattr(update.os, "name", "posix")

    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/pacman" if name == "pacman" else None)
    monkeypatch.setattr(
        update.subprocess, "check_output",
        lambda argv, **kw: f"{exe} is owned by claude-code 2.1.337-1\n",
    )
    assert update.system_package_manager(str(exe)) == ("pacman", "claude-code")

    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/dpkg-query" if name == "dpkg-query" else None)
    monkeypatch.setattr(
        update.subprocess, "check_output",
        lambda argv, **kw: f"opencode: {exe}\n",
    )
    assert update.system_package_manager(str(exe)) == ("dpkg", "opencode")

    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/rpm" if name == "rpm" else None)
    monkeypatch.setattr(
        update.subprocess, "check_output",
        lambda argv, **kw: "openai-codex\n",
    )
    assert update.system_package_manager(str(exe)) == ("rpm", "openai-codex")


def test_system_package_manager_returns_none_for_unowned_or_missing(monkeypatch, tmp_path):
    exe = tmp_path / "custom"
    exe.write_text("")
    monkeypatch.setattr(update.os, "name", "posix")
    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/pacman" if name == "pacman" else None)

    def fail(*args, **kwargs):
        raise update.subprocess.CalledProcessError(1, args[0])

    monkeypatch.setattr(update.subprocess, "check_output", fail)
    assert update.system_package_manager(str(exe)) is None
    assert update.system_package_manager(str(tmp_path / "nonexistent")) is None


def test_update_tools_skips_system_package_managed_tools(monkeypatch, capsys):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}" if tool in ("claude", "kimi") else None)
    monkeypatch.setattr(
        update, "system_package_manager",
        lambda exe: ("pacman", "claude-code") if exe.endswith("/claude") else None,
    )
    monkeypatch.setattr(update, "_check_pacman_updates", lambda _pkgs: {})
    calls = []

    class FakeResult:
        returncode = 0

    def fake_run(argv, **kwargs):
        calls.append(argv)
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert calls == [["kimi", "update", "--yes"]]
    out = capsys.readouterr().out
    assert "claude: managed by pacman (claude-code), skipping" in out


@pytest.mark.skipif(os.name != "posix", reason="omarchy dispatchers are Linux shell scripts")
def test_update_tools_unwraps_omarchy_dispatcher_before_system_package_check(monkeypatch, tmp_path, capsys):
    wrapper_dir = tmp_path / "dispatchers"
    real_dir = tmp_path / "usr_bin"
    wrapper_dir.mkdir()
    real_dir.mkdir()

    wrapper = wrapper_dir / "claude"
    wrapper.write_text("#!/bin/bash\nexec omarchy-agent-account-exec claude \"$@\"\n", encoding="utf-8")
    wrapper.chmod(0o755)
    real_claude = real_dir / "claude"
    real_claude.write_text("#!/bin/bash\n", encoding="utf-8")
    real_claude.chmod(0o755)

    monkeypatch.setenv("PATH", f"{wrapper_dir}{os.pathsep}{real_dir}")
    seen = []

    def fake_sys_pkg(exe):
        seen.append(exe)
        if exe == str(real_claude):
            return ("pacman", "claude-code")
        return None

    monkeypatch.setattr(update, "system_package_manager", fake_sys_pkg)
    monkeypatch.setattr(update, "_check_pacman_updates", lambda _pkgs: {})
    calls = []
    monkeypatch.setattr(update.subprocess, "run", lambda argv, **kw: calls.append(argv))

    assert update.update_tools() == 0
    assert seen == [str(real_claude)]
    assert calls == []
    assert "claude: managed by pacman (claude-code), skipping" in capsys.readouterr().out


def test_check_pacman_updates_parses_checkupdates_and_filters_packages(monkeypatch):
    monkeypatch.setattr(update.shutil, "which", lambda name: "/usr/bin/checkupdates" if name == "checkupdates" else None)

    class FakeProc:
        returncode = 0
        stdout = (
            "mise-bin 2026.12.2-1 -> 2026.12.3-1\n"
            "claude-code 2.1.337-1 -> 2.1.338-1\n"
        )

    monkeypatch.setattr(update.subprocess, "run", lambda argv, **kw: FakeProc())
    assert update._check_pacman_updates(["claude-code", "opencode"]) == {
        "claude-code": ("2.1.337-1", "2.1.338-1"),
    }


def test_update_tools_reports_available_pacman_updates(monkeypatch, capsys):
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}" if tool == "claude" else None)
    monkeypatch.setattr(update, "system_package_manager", lambda _exe: ("pacman", "claude-code"))
    monkeypatch.setattr(
        update, "_check_pacman_updates",
        lambda _pkgs: {"claude-code": ("2.1.337-1", "2.1.338-1")},
    )

    assert update.update_tools() == 0
    out = capsys.readouterr().out
    assert "Updates available via pacman:" in out
    assert "claude (claude-code): 2.1.337-1 -> 2.1.338-1" in out
    assert "sudo pacman -Syu" in out


# ---------- mcode: PTY auto-confirm with manual fallback ----------

# Verbatim from the 0.8.7/0.8.8 bundle (chunks/update-*.js): what mcode prints
# when it finds a newer version but has no TTY to confirm in.
MCODE_NON_INTERACTIVE_OUTPUT = (
    "MCode 0.8.8 is available on @latest (current 0.8.7, "
    "installed through npm).\n"
    "Command: npm install -g @minimax-ai/code@latest\n"
    "No interactive confirmation is available. Run: "
    "npm install -g @minimax-ai/code@latest\n"
)

# What mcode prints when it completes an interactive / PTY-confirmed install.
# Notice it still contains "is available on" -- manual_markers must NOT trigger.
MCODE_INSTALLED_OUTPUT = (
    "MCode 0.8.8 is available on @latest (current 0.8.7, "
    "installed through npm-prefix).\n"
    "Command: /usr/bin/npm install ...\n"
    "Install the update now? [y/N] y\n"
    "MCode 0.8.8 is installed.\n"
)

MCODE_CURRENT_OUTPUT = "MCode 0.8.7 is current on @latest.\n"


def test_update_tools_mcode_non_interactive_fallback_reports_manual_upgrade(monkeypatch, capsys):
    """When PTY is unavailable and stdout is not a TTY, mcode prints 'No
    interactive confirmation is available' and exits 0.  cw must report the
    manual upgrade and return non-zero rather than claiming success."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    def fake_run(argv, **kwargs):
        if argv[0] == "mcode":
            return FakeResult(0, MCODE_NON_INTERACTIVE_OUTPUT)
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() != 0
    out = capsys.readouterr().out
    assert "mcode has a newer version available" in out
    assert "mcode update" in out


def test_update_tools_mcode_pty_success_is_not_flagged_as_manual(monkeypatch, capsys):
    """After PTY auto-confirmation succeeds, mcode's output still contained
    'is available on' from the announcement line -- cw must treat exit 0 as
    success."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)
    monkeypatch.setattr(
        update,
        "_run_pty_confirm",
        lambda cmd, env, prompt, reply: (0, MCODE_INSTALLED_OUTPUT),
    )

    class FakeResult:
        returncode = 0
        stdout = ""

    monkeypatch.setattr(update.subprocess, "run", lambda argv, **kw: FakeResult())

    assert update.update_tools() == 0
    out = capsys.readouterr().out
    assert "has a newer version available" not in out


def test_update_tools_mcode_current_is_not_reported_as_pending(monkeypatch, capsys):
    """Nothing to install means nothing to complain about -- and the run
    must still succeed."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)

    class FakeResult:
        def __init__(self, code, stdout=""):
            self.returncode = code
            self.stdout = stdout

    def fake_run(argv, **kwargs):
        if argv[0] == "mcode":
            return FakeResult(0, MCODE_CURRENT_OUTPUT)
        return FakeResult(0)

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    out = capsys.readouterr().out
    assert "has a newer version available" not in out


def test_update_tools_mcode_non_pty_tty_fallback_inherits_terminal(monkeypatch):
    """When PTY is unavailable (e.g. Windows) but cw is attached to a real
    interactive TTY, mcode update inherits the terminal so the user can answer
    [y/N] directly instead of being forced into piped non-interactive mode."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)
    monkeypatch.setattr(update, "_run_pty_confirm", lambda *a, **kw: None)
    monkeypatch.setattr(update, "_is_interactive_tty", lambda: True)

    captured = {}

    class FakeResult:
        returncode = 0
        stdout = ""

    def fake_run(argv, **kwargs):
        if argv[0] == "mcode":
            captured.update(kwargs)
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    assert update.update_tools() == 0
    assert "stdout" not in captured


def test_update_tools_mcode_non_pty_non_tty_captures_output(monkeypatch):
    """When neither PTY nor an interactive TTY is available, mcode's output is
    piped so cw can detect 'No interactive confirmation is available'."""
    monkeypatch.setattr(update.shutil, "which", lambda tool: f"/usr/bin/{tool}")
    monkeypatch.delenv(update.UPDATE_PROXY_ENV, raising=False)
    monkeypatch.setattr(update, "_run_pty_confirm", lambda *a, **kw: None)
    monkeypatch.setattr(update, "_is_interactive_tty", lambda: False)

    captured = {}

    class FakeResult:
        returncode = 0
        stdout = MCODE_NON_INTERACTIVE_OUTPUT

    def fake_run(argv, **kwargs):
        if argv[0] == "mcode":
            captured.update(kwargs)
        return FakeResult()

    monkeypatch.setattr(update.subprocess, "run", fake_run)

    update.update_tools()
    assert captured.get("stdout") is update.subprocess.PIPE


@pytest.mark.skipif(os.name != "posix", reason="POSIX PTY required")
def test_run_update_command_pty_auto_confirms_mcode_prompt(capsys):
    """Real POSIX PTY integration test: child verifies stdin & stdout are TTYs,
    prints the mcode confirmation prompt, receives 'y' automatically, and exits 0."""
    import sys

    script = (
        "import sys\n"
        "assert sys.stdin.isatty() and sys.stdout.isatty(), 'not a tty'\n"
        "print('MCode 0.8.8 is available on @latest (current 0.8.7, installed through npm-prefix).')\n"
        "ans = input('Install the update now? [y/N] ').strip().lower()\n"
        "if ans in ('y', 'yes'):\n"
        "    print('MCode 0.8.8 is installed.')\n"
        "    sys.exit(0)\n"
        "print('Update cancelled.')\n"
        "sys.exit(2)\n"
    )
    code, output = update.run_update_command(
        [sys.executable, "-c", script],
        capture=True,
        pty_confirm=update.TOOL_UPDATE_PTY_CONFIRM["mcode"],
    )
    assert code == 0, f"unexpected exit {code}, output={output!r}"
    assert "MCode 0.8.8 is installed." in output
    assert not any(m in output for m in update.TOOL_UPDATE_MANUAL["mcode"])


@pytest.mark.skipif(os.name != "posix", reason="POSIX PTY required")
def test_run_update_command_pty_already_current_exits_cleanly(capsys):
    """When mcode is already up to date, no prompt appears and PTY exits 0."""
    import sys

    script = (
        "import sys\n"
        "assert sys.stdin.isatty() and sys.stdout.isatty()\n"
        "print('MCode 0.8.8 is current on @latest.')\n"
    )
    code, output = update.run_update_command(
        [sys.executable, "-c", script],
        capture=True,
        pty_confirm=update.TOOL_UPDATE_PTY_CONFIRM["mcode"],
    )
    assert code == 0
    assert "MCode 0.8.8 is current on @latest." in output
