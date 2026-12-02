"""Open a crossweave command in a new herdr pane.

herdr sets HERDR_ENV=1 in every pane it runs. From such a pane, `pane split`
creates a sibling pane and reports its id as .result.pane.pane_id, and
`pane run` submits a command there. `cw herdr <args...>` uses those two calls
to run `cw <args...>` beside the current pane, so the list or session stays
visible while the new pane runs. Outside herdr it refuses and changes nothing.
"""
import json
import os
import shlex
import shutil
import subprocess
import sys
import time

HERDR_ENV = "HERDR_ENV"


class HerdrError(Exception):
    """herdr is missing, the split failed, or its reply had no pane id."""


def inside_herdr(environ=None):
    env = os.environ if environ is None else environ
    return env.get(HERDR_ENV) == "1"


def _pane_id_from(stdout):
    try:
        reply = json.loads(stdout)
    except (TypeError, ValueError):
        raise HerdrError(f"herdr split did not return JSON: {stdout!r:.200}")
    pane_id = ((reply.get("result") or {}).get("pane") or {}).get("pane_id")
    if not isinstance(pane_id, str) or not pane_id:
        raise HerdrError(f"herdr split reply had no pane id: {stdout!r:.200}")
    return pane_id


def open_in_new_pane(argv, cwd=None, runner=subprocess.run):
    """Split the current pane and run `cw <argv>` in the new one. Returns the
    new pane id. `runner` is subprocess.run, replaceable in tests."""
    split_argv = ["herdr", "pane", "split", "--current", "--direction", "right"]
    if cwd:
        split_argv += ["--cwd", cwd]
    try:
        split = runner(split_argv, capture_output=True, text=True, check=False)
    except FileNotFoundError:
        raise HerdrError("herdr is not on PATH")
    if split.returncode != 0:
        raise HerdrError(f"herdr pane split failed ({split.returncode}): "
                         f"{(split.stderr or split.stdout).strip()[:200]}")
    pane_id = _pane_id_from(split.stdout)
    # Name the pane after its command so the herdr title bar says what it runs.
    # Best effort: a failed rename leaves the pane unnamed, nothing more.
    label = ("cw " + " ".join(argv)).strip()[:60]
    runner(["herdr", "pane", "rename", pane_id, label],
           capture_output=True, text=True, check=False)
    command = shlex.join(["cw", *argv])
    run = runner(["herdr", "pane", "run", pane_id, command],
                 capture_output=True, text=True, check=False)
    if run.returncode != 0:
        raise HerdrError(f"herdr pane run failed ({run.returncode}): "
                         f"{(run.stderr or run.stdout).strip()[:200]}")
    return pane_id


def server_running(runner=subprocess.run):
    """True when `herdr status server` reports a running server."""
    try:
        status = runner(["herdr", "status", "server"], capture_output=True, text=True,
                        check=False)
    except FileNotFoundError:
        return False
    return status.returncode == 0 and "status: running" in (status.stdout or "")


def start_server(runner=subprocess.run, popen=subprocess.Popen, wait=None, timeout=10.0):
    """Start the headless herdr server detached, then wait until it answers."""
    popen(["herdr", "server"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
          stderr=subprocess.DEVNULL, start_new_session=True)
    sleep = wait or time.sleep
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if server_running(runner):
            return True
        sleep(0.2)
    raise HerdrError("herdr server did not start within %.0fs" % timeout)


def open_workspace(argv, cwd, runner=subprocess.run):
    """New herdr workspace on cwd, with `cw <argv>` in its root pane. Returns
    the pane id. Used outside herdr, before attaching to it."""
    create = runner(["herdr", "workspace", "create", "--cwd", cwd,
                     "--label", "crossweave", "--focus"],
                    capture_output=True, text=True, check=False)
    if create.returncode != 0:
        raise HerdrError(f"herdr workspace create failed ({create.returncode}): "
                         f"{(create.stderr or create.stdout).strip()[:200]}")
    try:
        reply = json.loads(create.stdout)
        pane_id = reply["result"]["root_pane"]["pane_id"]
    except (TypeError, ValueError, KeyError):
        raise HerdrError(f"herdr workspace create reply had no root pane: {create.stdout!r:.200}")
    command = shlex.join(["cw", *argv])
    run = runner(["herdr", "pane", "run", pane_id, command],
                 capture_output=True, text=True, check=False)
    if run.returncode != 0:
        raise HerdrError(f"herdr pane run failed ({run.returncode}): "
                         f"{(run.stderr or run.stdout).strip()[:200]}")
    return pane_id


def cmd_herdr(args, environ=None, cwd=None, runner=subprocess.run,
              popen=subprocess.Popen, attach=None):
    """`cw herdr [cw-args...]`.

    Inside a herdr pane: run `cw cw-args` in a new pane beside this one.
    Outside herdr: make sure the herdr server runs, open a workspace on the
    current directory with `cw cw-args` (default `cw ui`) in it, and attach
    the herdr client to that workspace."""
    if inside_herdr(environ):
        try:
            pane_id = open_in_new_pane(list(args), cwd=cwd, runner=runner)
        except HerdrError as exc:
            print(f"cw herdr: {exc}", file=sys.stderr)
            return 1
        print(f"cw herdr: opened in pane {pane_id}")
        return 0
    if not shutil.which("herdr"):
        print("cw herdr: herdr is not on PATH", file=sys.stderr)
        return 1
    argv = list(args) or ["ui"]
    try:
        if not server_running(runner):
            start_server(runner=runner, popen=popen)
        open_workspace(argv, cwd or os.getcwd(), runner=runner)
    except HerdrError as exc:
        print(f"cw herdr: {exc}", file=sys.stderr)
        return 1
    print("cw herdr: opened a workspace; attaching herdr", file=sys.stderr)
    (attach or (lambda: os.execvp("herdr", ["herdr"])))()
    return 0
