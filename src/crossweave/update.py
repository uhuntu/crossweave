"""cw update - update crossweave itself, and optionally the underlying
claude/codex/kimi/step/pi/opencode CLIs, which each ship their own
self-update command.
zcode, codebuddy and workbuddy are absent from TOOL_UPDATE_CMD on purpose --
zcode and workbuddy are desktop apps that update themselves, and codebuddy is
an npm package the user updates through their package manager -- and
`cw update tools` only iterates this dict.

mcode has no --yes flag and requires a TTY "[y/N]" confirmation; on POSIX cw
drives it through a pseudo-terminal and answers the confirmation automatically
(falling back to an interactive terminal or a manual-upgrade report where PTYs
are unavailable).  See TOOL_UPDATE_PTY_CONFIRM and TOOL_UPDATE_MANUAL below."""
import codecs
import errno
import importlib
import json
import os
import re
import select
import shutil
import struct
import subprocess
import sys
from pathlib import Path

TOOL_UPDATE_CMD = {
    "claude": ["claude", "update"],
    "codex": ["codex", "update"],
    # --yes keeps kimi's picker ("Install update now / Continue with current
    # version") from being the thing that fails `cw update`: without a friendly
    # TTY the selection aborts and the whole update errors out ("This operation
    # was aborted"). Confirmed live 2026-09-24.
    "kimi": ["kimi", "update", "--yes"],
    # step's updater answers in one shot -- no picker to dismiss the way
    # kimi's does, and no argument needed ("Usage: step update [version]",
    # checked against the installed binary).
    "step": ["step", "update"],
    # `pi update` with no target updates pi itself and nothing else
    # (extensions need --all) -- checked against `pi update --help`.
    "pi": ["pi", "update"],
    # opencode spells it upgrade (update is an alias); it detects its own
    # install method.
    "opencode": ["opencode", "upgrade"],
    "agy": ["agy", "update"],
    # keyed by the CLI name: a plain "kiro" on PATH is the Kiro IDE launcher.
    # `kiro-cli update --check` reports the version without prompting.
    "kiro-cli": ["kiro-cli", "update"],
    # mcode's updater accepts no flags at all (`mcode update --check` /
    # `--yes` error with "unknown option") and prompts "Install the update now?
    # [y/N] " only when `process.stdin.isTTY && process.stdout.isTTY` (verified
    # in chunks/update-*.js).  TOOL_UPDATE_PTY_CONFIRM drives it in a POSIX PTY
    # so `cw update` completes unattended.
    "mcode": ["mcode", "update"],
}

# Tools whose updater requires an interactive TTY confirmation prompt and has
# no non-interactive flag.  On POSIX cw spawns them attached to a PTY and
# writes the confirmation reply once the prompt appears.
TOOL_UPDATE_PTY_CONFIRM = {
    "mcode": ("Install the update now? [y/N]", "y\n"),
}

# Markers emitted when an updater refuses to install automatically (for example
# on Windows without a TTY, when PTY allocation is unavailable, or when mcode
# cannot identify the installation owner) and still exits 0.  Do NOT match
# "is available on" here -- mcode also prints that line right before a
# successful PTY-confirmed install.
TOOL_UPDATE_MANUAL = {
    "mcode": (
        "No interactive confirmation is available",
        "Update manually with:",
    ),
}

# If this is set, failed updates retry through this proxy. Confirmed live
# 2026-09-24: this network severs TLS transfers past ~60MB while short requests
# pass -- codex's ~146MB asset dies mid-download every time, resume ignored,
# and its GitHub Releases fallback dies the same way. The same transfer through
# a working local proxy completed in under a minute.
UPDATE_PROXY_ENV = "CROSSWEAVE_UPDATE_PROXY"

# claude's updater has no fallback mirror, so it's prone to hitting its own
# internal download deadline on a slow-but-working connection -- confirmed
# 2026-08-19: a failed `claude update` (TelemetrySafeError: exceeded the
# total deadline) succeeded on a bare retry with no other change. kimi needs
# the same treatment for a different reason: its update check
# (code.kimi.com/kimi-code/latest) intermittently hangs at connect time (2 of
# 5 attempts exceeded 10s on 2026-09-24), and a bare retry usually gets through.
# pi needs it for a third reason: it pulls from a single host with no mirror,
# and this network's route to it swings between "stalls at zero bytes" and
# "fast" from one attempt to the next -- confirmed live 2026-11-10 in a single
# `cw update all`: pi's `npm ci` died on read ECONNRESET after a 46s tarball
# fetch and went through on the next attempt via the local proxy (1.5.0 ->
# 1.5.1 in 31s). One more attempt is all it took.
#
# opencode is deliberately absent.  Its retries earned their entry on
# 2026-11-10 (2.2.0 -> 2.2.6 via the proxy on attempt two), but that was when
# the first attempt still went direct and the retry was the one that reached
# the proxy.  With TOOL_UPDATE_NOPROXY_DROP the first attempt is already
# proxied, so a retry re-runs the same download -- and when the route is slow
# it burns opencode's whole deadline (~3.5min, measured 2026-11-11) before the
# installer-script fallback even starts.  One attempt, then the fallback.
TOOL_UPDATE_RETRIES = {"claude": 2, "kimi": 2, "pi": 2}

# The self-update is a `git pull` (or a pip upgrade) on the same network that
# severs long TLS transfers, and it used to get exactly one attempt: a pull
# that died on SSL_ERROR_SYSCALL was reported as a failure even though the
# very next try succeeds (seen live 2026-10-07). It now gets the same retry
# treatment as the flaky tool updaters.
SELF_UPDATE_RETRIES = 2

# Failures a retry cannot fix. A dirty worktree, a diverged branch or a
# rejected credential fail identically on every attempt, so retrying only
# repeats the same error -- and would earn a network hint for a problem that
# has nothing to do with the network.
GIT_FATAL_MARKERS = (
    "cannot pull with rebase",
    "cannot rebase:",
    "local changes would be overwritten",
    "not possible to fast-forward",
    "unrelated histories",
    "Permission denied",
    "Authentication failed",
    "could not read Username",
)

# claude's updater fetches from a single Google-Cloud-fronted host with no
# fallback mirror (unlike codex, which falls back to GitHub Releases when
# its primary source stalls), so it fails more often -- especially on
# networks that block/throttle Google Cloud IPs. Worth a pointed hint
# rather than just the raw error.
TOOL_UPDATE_HINTS = {
    "claude": (
        "claude's updater has no fallback mirror and can fail on networks that "
        "block/throttle Google Cloud IPs (downloads.claude.ai). If this keeps "
        "happening, try routing the update through a proxy, or download the "
        "release binary directly from "
        "https://downloads.claude.ai/claude-code-releases/<version>/linux-x64/claude "
        "via a proxy and install it manually."
    ),
    "codex": (
        "cw can install the GitHub Releases package for standalone Codex "
        "installs when a recognized installer or installation-detection "
        "failure occurs. Check the error above; if a download failed, set "
        f"{UPDATE_PROXY_ENV}=<proxy-url> and rerun to try a working proxy."
    ),
}

# Codex 0.160.1's native ``codex update`` launches the install script as
# ``curl ... | sh`` without pipefail.  If curl cannot establish TLS, the empty
# shell exits successfully and Codex prints its success banner.  Until the
# upstream updater propagates that failure, recognize curl's diagnostic in the
# captured output so ``cw update`` can report/retry it correctly.
TOOL_UPDATE_FAILURE_MARKERS = {
    "codex": ("curl: (",),
}

# The install script's own way of saying it recovered: when the primary host
# stalls it falls back to GitHub Releases and installs anyway (seen live
# 2026-10-08: `curl: (28) SSL connection timeout` against
# releases.openai.com, then "WARNING: ... falling back to GitHub Releases",
# then "Codex CLI 0.161.0 installed successfully", exit 0).  A curl diagnostic
# that led to a completed install is a broken primary source, not a broken
# update -- reporting the latter would fail `cw update` for a tool that did
# upgrade, and would earn a proxy hint for a network the fallback already
# routed around.
#
# Only install.sh's own progress lines count here.  Codex's own
# "🎉 Update ran successfully! Please restart Codex." banner deliberately does
# NOT: codex prints it either way, which is exactly the failure this whole
# marker mechanism exists to catch -- curl died, the piped shell got empty
# input, exited 0, and codex still printed its banner.  Treating that banner
# as proof of recovery would defeat the check.
TOOL_UPDATE_RECOVERY_MARKERS = {
    "codex": (
        "==> Updating Codex CLI from",
        "installed successfully",
    ),
}

# step's self-updater currently has two platform-specific packaging failures:
# Linux tries to overwrite its running binary (ETXTBSY), while Windows 0.1.3
# rejects the current release layout with "release archive does not contain
# the Step binary".  The official installers handle both layouts correctly,
# so either diagnostic falls back to the installer for the current platform.
#
# codex's updater fails in two observed shapes, and both names are echoed in
# its output: on <=0.163 it bootstraps through OpenAI's install script --
# which answered 404 at chatgpt.com/codex/install.ps1|install.sh on
# 2026-10-24, killing `codex update` before any download. An unrecognized
# installation layout can instead produce "Could not detect the Codex
# installation method. Please update manually". Only those failures route to
# the direct-install fallback; an unrelated codex crash must not trigger a
# ~350MB download.  If codex changes its failure text again the marker
# stops matching and cw is back to the hint.
TOOL_UPDATE_FALLBACK_MARKERS = {
    "step": ("ETXTBSY", "release archive does not contain the Step binary"),
    "codex": ("install.ps1", "install.sh",
              "Could not detect the Codex installation method",
              "Please update manually"),
}

# Installer-script fallbacks, keyed by tool then platform: the tool's own
# updater cannot handle this release, but its official installer can.
# opencode's own updater gives up on its own deadline before a ~116MB GitHub
# Releases asset can arrive: measured 2026-11-11, the direct route moved 9 MiB
# in 60s, and even through the local proxy the transfer needs ~3.5min because
# the proxy core resets it mid-download -- longer than opencode waits, so
# `opencode upgrade --method curl` reports "Timed out" every time.  Its official
# install script downloads the same release from npm with a plain `curl -# -L`
# (no --max-time, no deadline) and mv's it into ~/.opencode/bin, so a timeout
# routes there instead -- same shape as step's ETXTBSY fallback above.
#
# The URL matters: opencode.ai/install is the *OpenCode 1* installer and
# refuses (or silently downgrades to) 1.x -- running it on an OpenCode 2 box
# installed 1.19.5 over 2.2.6, live 2026-11-11.  OpenCode 2 lives at
# opencode.ai/v2/install, which resolves the version from opencode.ai's update
# API and pulls @opencode/cli-<target> from npm.
TOOL_UPDATE_FALLBACK_MARKERS["opencode"] = ("Timed out", "installer failed")

TOOL_UPDATE_FALLBACK_CMD = {
    "step": {
        "posix": ["bash", "-c",
                  "curl -fsSL https://static-openapi.stepfun.com/stepcode/install.sh | bash"],
        "nt": ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command",
               "$ErrorActionPreference = 'Stop'; "
               "irm https://static-openapi.stepfun.com/stepcode/install.ps1 | iex"],
    },
    # opencode ships one install script per major version; the v2 one detects
    # its own platform, so no "nt" entry: on Windows the posix lookup simply
    # misses and opencode keeps its own error and hint.
    "opencode": {
        "posix": ["bash", "-c",
                  "curl -fsSL https://opencode.ai/v2/install | bash"],
    },
}

# Python fallbacks for failures no installer script can fix.  codex's
# install script itself 404s, so cw downloads the GitHub Releases package
# and installs it (lazy import: update.py is on the cw startup path).
TOOL_UPDATE_PY_FALLBACK = {
    "codex": ("crossweave.codexpkg", "install_latest"),
}

# The fallback pipes curl into bash without pipefail, so a dead curl leaves
# the shell reading empty input and exiting 0 -- the same false-success shape
# as codex's own updater, caught the same way.
TOOL_UPDATE_FAILURE_MARKERS["step"] = ("curl: (",)
TOOL_UPDATE_RECOVERY_MARKERS["step"] = ("installed StepCode",)
# opencode's install script pipes nothing -- it curls to a temp file itself --
# but the fallback that reaches it does (`curl -fsSL ... | bash`), and its own
# progress line is the proof the download really started, the same way codex's
# "==> Updating Codex CLI from" is.
TOOL_UPDATE_FAILURE_MARKERS["opencode"] = ("curl: (",)
TOOL_UPDATE_RECOVERY_MARKERS["opencode"] = ("Installing opencode version:",)


# Release-host entries to drop from no_proxy for one specific tool.  codex's
# updater pulls a ~190MB asset from GitHub Releases, and where the direct
# route to GitHub is throttled (measured 2026-11-11: 27 MiB in 180s direct vs
# 100 MiB in 43.7s through the local proxy) that download exceeds the
# installer's own deadline and fails every time -- yet the ambient no_proxy
# lists github.com/githubusercontent.com, so it never reaches the proxy and
# CROSSWEAVE_UPDATE_PROXY only helps on a retry that may never come.  Dropping
# just the release-host entries routes that one download through the proxy
# while every other host keeps the route the user configured (kimi, qoder,
# volcengine, ... all stay bypassed, and the first attempt stays direct for
# every other tool).
#
# opencode's curl installer is the same shape one size down: it fetches
# opencode.ai/install (not in any bypass list, so already proxied) and then a
# ~116MB opencode-linux-<target>.tar.gz from github.com/anomalyco/opencode's
# releases -- measured 2026-11-11: 9 MiB in 60s direct vs 60 MiB in 22.5s
# through the proxy, which is why `opencode upgrade --method curl` times out
# on the direct route and why its retries only helped when a proxy was set.
# Its npm method is a different route (registry.npmjs.org) and is left alone.
TOOL_UPDATE_NOPROXY_DROP = {
    "codex": ("github.com", "githubusercontent.com", "openai.com"),
    # opencode's fallback (below) installs OpenCode 2 from npm, so the registry
    # has to be routable too -- direct stalls at zero bytes on tarballs that big.
    "opencode": ("github.com", "githubusercontent.com", "openai.com",
                 "registry.npmjs.org", ".npmjs.org", ".npmjs.com", ".yarnpkg.com"),
}

def _release_host_env(tool):
    """os.environ minus the release-host no_proxy entries for `tool`, or None
    when there is nothing to drop -- the caller then inherits the environment
    untouched, which is what every tool without an entry above gets.

    Only the listed entries are removed; the rest of the bypass list keeps its
    route, so this cannot change how a host the updater never contacts
    behaves.  Entries are compared with any leading `*.` / `.` stripped, so a
    `*.github.com` spelling is recognized too.  Both spellings of the variable
    are rewritten, since tools are split on which one they read."""
    drop = {name.lstrip(".") for name in TOOL_UPDATE_NOPROXY_DROP.get(tool, ())}
    if not drop:
        return None
    env = dict(os.environ)
    changed = False
    for key in ("no_proxy", "NO_PROXY"):
        value = env.get(key)
        if not value:
            continue
        entries = [e.strip() for e in value.split(",") if e.strip()]
        kept = [e for e in entries if e.lstrip("*.") not in drop]
        if len(kept) != len(entries):
            env[key] = ",".join(kept)
            changed = True
    return env if changed else None


def _platform_name():
    """Small seam for testing platform-specific updater commands."""
    return os.name


def detect_repo_dir(package_dir):
    """If crossweave was installed by symlinking into a git clone (the curl or
    git install path), return that clone's root so it can be `git pull`ed.
    Returns None for a pip install, where the package lives under
    site-packages with no .git anywhere nearby.

    `.git` is checked with exists, not isdir: a git worktree, a submodule and
    a `--separate-git-dir` clone all carry `.git` as a *file*. Taking the pip
    branch for those silently pointed `cw update` at PyPI instead of the
    clone the `cw` launcher actually runs -- and reported success."""
    repo_candidate = os.path.dirname(os.path.dirname(os.path.abspath(package_dir)))
    if os.path.exists(os.path.join(repo_candidate, ".git")):
        return repo_candidate
    return None


def _is_interactive_tty():
    """True when both stdin and stdout are attached to an interactive TTY."""
    try:
        return bool(sys.stdin.isatty() and sys.stdout.isatty())
    except (AttributeError, OSError, ValueError):
        return False


def _run_pty_confirm(command, env, prompt, reply):
    """Run `command` inside a POSIX PTY and send `reply` once `prompt` appears.

    Returns `(exit_code, output)`, or `None` when PTY execution is unavailable
    (non-POSIX or PTY allocation error) so the caller can fall back.
    """
    if _platform_name() != "posix":
        return None
    try:
        import fcntl
        import pty
        import termios
    except ImportError:
        return None
    try:
        master_fd, slave_fd = pty.openpty()
    except OSError:
        return None

    try:
        ws = struct.pack("HHHH", 24, 80, 0, 0)
        if sys.stdout.isatty():
            cur = fcntl.ioctl(sys.stdout.fileno(), termios.TIOCGWINSZ, ws)
            rows, cols = struct.unpack("HHHH", cur)[:2]
            if rows > 0 and cols > 0:
                ws = cur
        fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, ws)
    except (AttributeError, OSError, ValueError):
        pass

    try:
        proc = subprocess.Popen(
            command,
            stdin=slave_fd,
            stdout=slave_fd,
            stderr=slave_fd,
            env=env,
            close_fds=True,
            start_new_session=True,
        )
    except OSError as exc:
        os.close(master_fd)
        os.close(slave_fd)
        print(f"cw update: could not run {command[0]}: {exc}", file=sys.stderr)
        return 127, ""
    except ValueError as exc:
        os.close(master_fd)
        os.close(slave_fd)
        print(f"cw update: invalid command for {command[0]}: {exc}", file=sys.stderr)
        return 127, ""

    os.close(slave_fd)

    decoder = codecs.getincrementaldecoder("utf-8")("replace")
    chunks = []
    output_so_far = ""
    confirmed = False
    reply_bytes = reply.encode("utf-8")

    def _write_reply():
        view = memoryview(reply_bytes)
        written = 0
        while written < len(reply_bytes):
            try:
                n = os.write(master_fd, view[written:])
            except OSError as exc:
                if exc.errno == errno.EINTR:
                    continue
                break
            if n <= 0:
                break
            written += n

    def _handle_bytes(data):
        nonlocal output_so_far, confirmed
        text = decoder.decode(data).replace("\r\n", "\n")
        if not text:
            return
        print(text, end="", flush=True)
        chunks.append(text)
        output_so_far += text
        if not confirmed and prompt in output_so_far:
            _write_reply()
            confirmed = True

    try:
        while True:
            try:
                ready, _, _ = select.select([master_fd], [], [], 0.1)
            except InterruptedError:
                continue
            if ready:
                try:
                    data = os.read(master_fd, 4096)
                except OSError as exc:
                    if exc.errno == errno.EINTR:
                        continue
                    if exc.errno == errno.EIO:
                        break
                    raise
                if not data:
                    break
                _handle_bytes(data)
            elif proc.poll() is not None:
                while True:
                    try:
                        ready, _, _ = select.select([master_fd], [], [], 0)
                    except InterruptedError:
                        continue
                    if not ready:
                        break
                    try:
                        data = os.read(master_fd, 4096)
                    except OSError:
                        break
                    if not data:
                        break
                    _handle_bytes(data)
                break
        tail = decoder.decode(b"", final=True).replace("\r\n", "\n")
        if tail:
            print(tail, end="", flush=True)
            chunks.append(tail)
    finally:
        os.close(master_fd)

    rc = proc.wait()
    output = "".join(chunks)
    if output and not output.endswith("\n"):
        print(flush=True)
    return rc, output


def _check_false_success(tool_cmd, code, output, failure_markers, recovery_markers):
    if (
        code == 0
        and any(marker in output for marker in failure_markers)
        and not any(rec in output for rec in recovery_markers)
    ):
        print(
            f"cw update: {tool_cmd} reported success after its installer failed",
            file=sys.stderr,
        )
        return 1
    return code


def run_update_command(argv, env=None, failure_markers=(), recovery_markers=(),
                       capture=False, pty_confirm=None):
    """Run one updater, returning (exit code, captured output).

    Output is only captured when a caller needs to read it (failure markers,
    or `capture`): piped output can't be interactive, and these updaters own
    the terminal otherwise.  When `pty_confirm=(prompt, reply)` is given, on
    POSIX the updater runs inside a PTY that auto-answers `prompt`; if PTYs are
    unavailable (Windows), an interactive terminal is inherited so the user can
    confirm directly, while non-TTY runs fall back to piped capture.

    A Windows npm/global shim (claude.cmd, codex.cmd, kimi.cmd) passes
    `shutil.which` but cannot be spawned directly -- PATH search only appends
    .exe -- so it goes through the shell. Either way a spawn failure becomes
    this tool's exit code rather than an exception that ends `cw update
    tools` before the remaining tools are even attempted."""
    command = list(argv)
    if os.name == "nt":
        found = (shutil.which(argv[0]) or "").lower()
        if found.endswith((".cmd", ".bat")):
            command = [os.environ.get("COMSPEC", "cmd.exe"), "/c", *command]
    if pty_confirm is not None:
        prompt, reply = pty_confirm
        pty_result = _run_pty_confirm(command, env, prompt, reply)
        if pty_result is not None:
            code, output = pty_result
            code = _check_false_success(
                argv[0], code, output, failure_markers, recovery_markers,
            )
            return code, output
        if not failure_markers and _is_interactive_tty():
            capture = False
    try:
        if not failure_markers and not capture:
            return subprocess.run(command, env=env).returncode, ""

        result = subprocess.run(
            command, env=env, stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True, errors="replace",
        )
        output = getattr(result, "stdout", "") or ""
        print(output, end="" if output.endswith("\n") or not output else "\n", flush=True)
        code = _check_false_success(
            argv[0], result.returncode, output, failure_markers, recovery_markers,
        )
        return code, output
    except OSError as exc:
        print(f"cw update: could not run {argv[0]}: {exc}", file=sys.stderr)
        return 127, ""
    except ValueError as exc:
        print(f"cw update: invalid command for {argv[0]}: {exc}", file=sys.stderr)
        return 127, ""


def run_with_retries(argv, retries, proxy, failure_markers=(), give_up_markers=(),
                     recovery_markers=(), capture=False, env=None, pty_confirm=None):
    """Run one updater, retrying up to `retries` times. Returns
    (exit code, gave_up, output) -- `gave_up` marks a failure that a retry
    cannot fix, so callers don't dress it up as something a proxy would help
    with; `output` is the captured stdout (empty unless `capture`, or unless
    give_up_markers need it).

    `env` is the environment for the *first* attempt (None inherits it as-is);
    a per-tool no_proxy adjustment (TOOL_UPDATE_NOPROXY_DROP) travels with it,
    so the narrowed list is what the updater's first try sees too.

    The first attempt is otherwise always direct, so a proxy is only ever a
    fallback -- the loop below forces it for retries by stripping no_proxy
    exemptions, the same way the tool updaters have always done."""
    last_code = 0
    output = ""
    for attempt in range(1 + retries):
        attempt_env = env
        if attempt:
            label = f"retry {attempt}/{retries}"
            if proxy:
                # Force the proxy even where no_proxy would exempt things;
                # a failure already proved the direct path is broken.
                attempt_env = dict(os.environ)
                attempt_env["http_proxy"] = attempt_env["https_proxy"] = proxy
                attempt_env.pop("no_proxy", None)
                attempt_env.pop("NO_PROXY", None)
                label += f" via {proxy}"
            print(f"  {label} ...", flush=True)
        last_code, output = run_update_command(
            argv, env=attempt_env, failure_markers=failure_markers,
            recovery_markers=recovery_markers,
            capture=capture or bool(give_up_markers),
            pty_confirm=pty_confirm,
        )
        if last_code == 0:
            break
        if any(marker in output for marker in give_up_markers):
            return last_code, True, output
    return last_code, False, output


def update_self():
    """Update the crossweave install itself. Returns a process-style exit code."""
    package_dir = os.path.dirname(os.path.abspath(__file__))
    repo_dir = detect_repo_dir(package_dir)
    proxy = os.environ.get(UPDATE_PROXY_ENV)

    if repo_dir:
        print(f"Updating git install at {repo_dir} ...", flush=True)
        argv = ["git", "-C", repo_dir, "pull", "--ff-only"]
        give_up_markers = GIT_FATAL_MARKERS
    else:
        print("Updating pip install of crossweave ...", flush=True)
        argv = [sys.executable, "-m", "pip", "install", "--upgrade", "crossweave"]
        give_up_markers = ()

    code, gave_up, _output = run_with_retries(argv, SELF_UPDATE_RETRIES, proxy,
                                              give_up_markers=give_up_markers)
    if code != 0 and gave_up:
        print(
            "cw update: this failure isn't transient, so it was not retried "
            "-- the message above is the real error",
            file=sys.stderr,
        )
    elif code != 0 and not proxy:
        print(
            f"  hint: the update itself could not reach its source. If you have a "
            f"working proxy, set {UPDATE_PROXY_ENV}=<proxy-url> and rerun -- failed "
            f"updates retry through it automatically.",
            file=sys.stderr,
        )
    return code


def _is_relative_to(path, other):
    """Python 3.8-compatible equivalent of Path.is_relative_to()."""
    try:
        path.relative_to(other)
        return True
    except ValueError:
        return False


def mise_upgrade_command(tool, executable):
    """Resolve a PATH executable to its active mise package."""
    data_home = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share")
    data_dir = Path(os.environ.get("MISE_DATA_DIR") or data_home / "mise").resolve()
    path = Path(executable).absolute()
    real_path = path.resolve()
    managed_dirs = [data_dir / name for name in ("installs", "shims", "command-wrappers")]
    if not any(_is_relative_to(path, root) or _is_relative_to(real_path, root)
               for root in managed_dirs):
        return None
    mise = shutil.which("mise")
    if mise is None:
        return None

    try:
        resolved = subprocess.check_output(
            [mise, "which", tool], text=True, stderr=subprocess.DEVNULL,
        ).strip()
        packages = json.loads(subprocess.check_output(
            [mise, "ls", "--current", "--json"], text=True, stderr=subprocess.DEVNULL,
        ))
    except (OSError, subprocess.CalledProcessError, ValueError):
        return None

    resolved_path = Path(resolved).resolve()
    installs = data_dir / "installs"
    if (_is_relative_to(path, installs) or _is_relative_to(real_path, installs)) and (
        real_path != resolved_path
    ):
        return None
    for package, versions in packages.items():
        for version in versions:
            if version.get("active") and _is_relative_to(
                resolved_path, Path(version["install_path"]).resolve()
            ):
                return [mise, "upgrade", "--bump", package]
    return None


_NPM_SHIM_TARGET_RE = re.compile(r'(?:"%_prog%"\s+)?"%dp0%\\([^"]+)"\s+%\*')


def npm_upgrade_command(tool, executable):
    """If `opencode` is an npm-installed shim or symlink, return its `npm install -g`
    command.  On Windows, npm's @opencode/cli shim invokes a Bun binary inside
    node_modules and `opencode upgrade` fails with "Could not detect the
    installation method"."""
    if tool != "opencode" or not executable:
        return None

    target = None
    if executable.lower().endswith((".cmd", ".bat")):
        try:
            with open(executable, encoding="utf-8", errors="replace") as fh:
                match = _NPM_SHIM_TARGET_RE.search(fh.read())
        except OSError:
            match = None
        if match:
            target = os.path.join(
                os.path.dirname(executable), *match.group(1).split("\\")
            )
    if target is None:
        target = os.path.realpath(executable)

    parts = Path(target).parts
    nm_indices = [i for i, part in enumerate(parts) if part == "node_modules"]
    if not nm_indices:
        return None
    tail = parts[nm_indices[-1] + 1 :]
    if not tail:
        return None
    if tail[0].startswith("@"):
        if len(tail) < 2:
            return None
        pkg = f"{tail[0]}/{tail[1]}"
    else:
        pkg = tail[0]

    if shutil.which("npm") is None:
        return None
    return ["npm", "install", "-g", f"{pkg}@latest"]


_SYSTEM_PACKAGE_MANAGERS = (
    ("pacman", ("-Qo",), re.compile(r"is owned by (\S+)")),
    ("dpkg-query", ("-S",), re.compile(r"^([^:\s]+):")),
    ("rpm", ("-qf", "--qf", "%{NAME}\n"), re.compile(r"^(\S+)")),
)


def system_package_manager(executable):
    """Return `(manager, package)` if `executable` is owned by a system
    package manager (`pacman`, `dpkg-query`, or `rpm`), else `None`."""
    if os.name != "posix" or not executable or not os.path.exists(executable):
        return None

    real_path = os.path.realpath(executable)
    for binary, args, pattern in _SYSTEM_PACKAGE_MANAGERS:
        mgr = shutil.which(binary)
        if mgr is None:
            continue
        target = executable if binary == "pacman" else real_path
        try:
            out = subprocess.check_output(
                [mgr, *args, target],
                text=True,
                stderr=subprocess.DEVNULL,
            ).strip()
        except (OSError, subprocess.CalledProcessError, ValueError):
            continue
        match = pattern.search(out)
        if match:
            manager_name = "dpkg" if binary == "dpkg-query" else binary
            return manager_name, match.group(1)
    return None


def _unwrap_path_dispatcher(tool, executable):
    """If `executable` is a thin PATH dispatcher (such as Omarchy's
    `omarchy-agent-account-exec` wrapper) that delegates to the next `tool` on
    `PATH`, resolve past its directory so `mise`, `npm`, and system-package
    checks inspect the underlying binary."""
    if not executable or not os.path.isfile(executable):
        return executable
    try:
        if os.path.getsize(executable) > 1024:
            return executable
        with open(executable, encoding="utf-8", errors="replace") as fh:
            content = fh.read()
    except OSError:
        return executable
    if "omarchy-agent-account-exec" not in content:
        return executable

    wrapper_dirs = {
        os.path.normcase(os.path.abspath(os.path.dirname(executable))),
        os.path.normcase(os.path.realpath(os.path.dirname(executable))),
    }
    filtered = [
        entry for entry in os.environ.get("PATH", "").split(os.pathsep)
        if entry and os.path.normcase(os.path.abspath(entry)) not in wrapper_dirs
        and os.path.normcase(os.path.realpath(entry)) not in wrapper_dirs
    ]
    if not filtered:
        return executable
    return shutil.which(tool, path=os.pathsep.join(filtered)) or executable


_PACMAN_UPDATE_RE = re.compile(r"^(\S+)\s+(\S+)\s+->\s+(\S+)")


def _check_pacman_updates(packages):
    """Return `{pkg: (old_ver, new_ver)}` for `packages` with available
    pacman updates, or `None` if the check could not be performed."""
    wanted = set(packages)
    if not wanted:
        return {}

    checkupdates = shutil.which("checkupdates")
    if checkupdates:
        argv = [checkupdates, "--nocolor"]
        ok_codes = (0, 2)
    else:
        pacman = shutil.which("pacman")
        if not pacman:
            return None
        argv = [pacman, "-Qu"]
        ok_codes = (0, 1)

    try:
        proc = subprocess.run(
            argv,
            text=True,
            capture_output=True,
            timeout=15,
        )
    except (OSError, subprocess.SubprocessError):
        return None

    if proc.returncode not in ok_codes:
        return None

    updates = {}
    for line in proc.stdout.splitlines():
        match = _PACMAN_UPDATE_RE.match(line.strip())
        if match and match.group(1) in wanted:
            updates[match.group(1)] = (match.group(2), match.group(3))
    return updates


def update_tools():
    """Update the underlying CLIs through mise or their own updater, skipping any
    that aren't installed. Returns 0 unless one that IS installed fails.

    A failed update is retried (per-tool counts in TOOL_UPDATE_RETRIES), and
    when UPDATE_PROXY_ENV is set the retries go through that proxy -- the
    first attempt is otherwise direct, so a proxy is only ever a fallback.  A
    tool listed in TOOL_UPDATE_NOPROXY_DROP also has its release hosts lifted
    out of no_proxy for the first attempt, so a throttled direct route cannot
    starve a download the proxy would have carried (codex's ~190MB asset).  A
    self-updater whose failure matches a marker in TOOL_UPDATE_FALLBACK_MARKERS
    is routed onward: step gets its official install script
    (TOOL_UPDATE_FALLBACK_CMD), codex gets a direct GitHub Releases install
    (TOOL_UPDATE_PY_FALLBACK -- OpenAI's install script itself 404s)."""
    worst = 0
    system_managed = []
    for tool, argv in TOOL_UPDATE_CMD.items():
        executable = shutil.which(tool)
        if executable is None:
            print(f"{tool}: not installed, skipping")
            continue
        executable = _unwrap_path_dispatcher(tool, executable)

        proxy = os.environ.get(UPDATE_PROXY_ENV)
        mise_argv = mise_upgrade_command(tool, executable)
        if mise_argv:
            print(f"Updating {tool} via mise ...", flush=True)
            retries = TOOL_UPDATE_RETRIES.get(tool, int(bool(proxy)))
            code, _, _ = run_with_retries(mise_argv, retries, proxy)
            worst = max(worst, code)
            continue

        npm_argv = npm_upgrade_command(tool, executable)
        if npm_argv:
            print(f"Updating {tool} via npm ...", flush=True)
            retries = TOOL_UPDATE_RETRIES.get(tool, int(bool(proxy)))
            code, _, _ = run_with_retries(
                npm_argv, retries, proxy, env=_release_host_env(tool),
            )
            worst = max(worst, code)
            continue

        sys_pkg = system_package_manager(executable)
        if sys_pkg:
            manager, package = sys_pkg
            system_managed.append((tool, manager, package))
            print(f"{tool}: managed by {manager} ({package}), skipping")
            continue

        retries = TOOL_UPDATE_RETRIES.get(tool, 0)
        if retries == 0 and proxy and tool not in TOOL_UPDATE_FALLBACK_CMD:
            # No per-tool retry policy, but the proxy fallback still earns one
            # attempt -- without this, codex (0 retries) could never reach it.
            # A tool with an installer-script fallback is excluded: that command
            # is the one that actually downloads, and it gets the proxy retry
            # itself (fb_retries below), so spending it re-running the tool's
            # own updater only delays the fallback.
            retries = 1
        print(f"Updating {tool} ...", flush=True)
        # Tools with fallback markers get their output captured even with no
        # retry policy, so known updater defects can be routed to the official
        # platform installer.  Tools with manual markers also capture output
        # when not running interactively so a zero-exit "no TTY" message is not
        # mistaken for a completed install.
        fallback_markers = TOOL_UPDATE_FALLBACK_MARKERS.get(tool, ())
        manual_markers = TOOL_UPDATE_MANUAL.get(tool, ())
        pty_confirm = TOOL_UPDATE_PTY_CONFIRM.get(tool)
        env = _release_host_env(tool)
        last_code, _gave_up, output = run_with_retries(
            argv, retries, proxy,
            failure_markers=TOOL_UPDATE_FAILURE_MARKERS.get(tool, ()),
            recovery_markers=TOOL_UPDATE_RECOVERY_MARKERS.get(tool, ()),
            capture=bool(fallback_markers) or bool(manual_markers),
            env=env,
            pty_confirm=pty_confirm,
        )

        if manual_markers and any(marker in output for marker in manual_markers):
            # The updater found a newer version but cannot install it without
            # a terminal.  Say so plainly and fail the run: reporting success
            # here would be a lie, since nothing was installed.
            print(
                f"  {tool} has a newer version available, but its updater only "
                f"installs from a terminal.",
                flush=True,
            )
            print(
                f"  run `{tool} update` in an interactive terminal to install it.",
                flush=True,
            )
            last_code = max(last_code, 1)

        fallback_cmd = TOOL_UPDATE_FALLBACK_CMD.get(tool, {}).get(_platform_name())
        if (
            last_code != 0
            and any(marker in output for marker in fallback_markers)
            and fallback_cmd
        ):
            print(f"  {tool}'s own updater cannot install this release; "
                  f"trying its install script instead ...", flush=True)
            if tool == "step" and fallback_cmd[0] == "powershell.exe":
                # A PowerShell 7 parent can pass module paths that Windows
                # PowerShell cannot use to load the installer's cmdlets.
                pwsh = shutil.which("pwsh.exe")
                if pwsh:
                    fallback_cmd = [pwsh, *fallback_cmd[1:]]
            fb_retries = 1 if proxy else 0
            last_code, _gave_up, _output = run_with_retries(
                fallback_cmd, fb_retries, proxy,
                failure_markers=TOOL_UPDATE_FAILURE_MARKERS.get(tool, ()),
                recovery_markers=TOOL_UPDATE_RECOVERY_MARKERS.get(tool, ()),
                env=env,
            )

        py_fallback = TOOL_UPDATE_PY_FALLBACK.get(tool)
        if (
            last_code != 0
            and py_fallback
            and any(marker in output for marker in fallback_markers)
        ):
            print(f"  {tool}'s own updater cannot install this release; "
                  f"installing the GitHub Releases package directly ...", flush=True)
            module = importlib.import_module(py_fallback[0])
            last_code = getattr(module, py_fallback[1])(proxy=proxy)

        if last_code != 0:
            worst = max(worst, last_code)
            hint = TOOL_UPDATE_HINTS.get(tool)
            if hint:
                print(f"  hint: {hint}", file=sys.stderr)

    pacman_tools = [(tool, pkg) for tool, mgr, pkg in system_managed if mgr == "pacman"]
    if pacman_tools:
        updates = _check_pacman_updates([pkg for _, pkg in pacman_tools])
        if updates:
            print("Updates available via pacman:")
            for tool, pkg in pacman_tools:
                if pkg in updates:
                    old_ver, new_ver = updates[pkg]
                    print(f"  {tool} ({pkg}): {old_ver} -> {new_ver}")
            print("Run 'sudo pacman -Syu' (or 'omarchy-update') to update system-managed tools.")
        elif updates == {}:
            print("All pacman-managed tools are up to date.")

    return worst


def cmd_update(argv):
    if not argv:
        target = "self"
    elif argv == ["tools"]:
        target = "tools"
    elif argv == ["all"]:
        target = "all"
    else:
        print(f"cw update: unexpected argument '{argv[0]}' (expected 'tools' or 'all')", file=sys.stderr)
        sys.exit(1)

    worst = 0
    if target in ("self", "all"):
        worst = max(worst, update_self())
    if target in ("tools", "all"):
        worst = max(worst, update_tools())

    sys.exit(worst)
