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
import subprocess
import sys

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


def cmd_herdr(args, environ=None, cwd=None, runner=subprocess.run):
    """`cw herdr [cw-args...]`: run `cw cw-args` in a new herdr pane, beside
    this one. With no arguments it opens the plain session list."""
    if not inside_herdr(environ):
        print("cw herdr: not inside a herdr pane (HERDR_ENV is not 1) -- run it "
              "from a herdr pane", file=sys.stderr)
        return 1
    try:
        pane_id = open_in_new_pane(list(args) or [], cwd=cwd, runner=runner)
    except HerdrError as exc:
        print(f"cw herdr: {exc}", file=sys.stderr)
        return 1
    print(f"cw herdr: opened in pane {pane_id}")
    return 0
