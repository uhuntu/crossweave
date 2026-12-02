"""cw herdr. herdr itself is always replaced by fakes here: no test may reach a
real herdr server, start a process, or attach a client, because that would
change the user's live workspaces and take over the terminal."""
import json
import subprocess

import pytest

from crossweave import herdr


def _done(argv, rc=0, stdout="", stderr=""):
    return subprocess.CompletedProcess(argv, rc, stdout, stderr)


class FakeHerdr:
    """Answers the herdr calls cw herdr makes. `running` says whether the
    server reports as running; a popen call flips it on, as a real start would."""

    def __init__(self, running=True, split_stdout=None, split_rc=0,
                 create_rc=0, create_stdout=None, run_rc=0):
        self.calls = []
        self.popen_calls = []
        self.running = running
        self.split_stdout = split_stdout if split_stdout is not None else json.dumps(
            {"result": {"pane": {"pane_id": "w1-2"}}})
        self.split_rc = split_rc
        self.create_rc = create_rc
        self.create_stdout = create_stdout if create_stdout is not None else json.dumps(
            {"result": {"workspace": {"workspace_id": "w9"},
                        "root_pane": {"pane_id": "w9:p1"}}})
        self.run_rc = run_rc

    def __call__(self, argv, **kwargs):
        self.calls.append(argv)
        if argv[:3] == ["herdr", "status", "server"]:
            if self.running:
                return _done(argv, 0, "status: running\n")
            return _done(argv, 1, "")
        if argv[:3] == ["herdr", "pane", "split"]:
            return _done(argv, self.split_rc, self.split_stdout)
        if argv[:3] == ["herdr", "workspace", "create"]:
            return _done(argv, self.create_rc, self.create_stdout)
        return _done(argv, self.run_rc)

    def popen(self, argv, **kwargs):
        self.popen_calls.append(argv)
        self.running = True
        return None


def _no_sleep(_seconds):
    return None


# --- inside herdr: split beside the current pane -----------------------------

def test_inside_herdr_needs_herdr_env_1():
    assert herdr.inside_herdr({"HERDR_ENV": "1"}) is True
    assert herdr.inside_herdr({"HERDR_ENV": "0"}) is False
    assert herdr.inside_herdr({}) is False


def test_splits_the_current_pane_and_runs_cw_in_the_new_one():
    fake = FakeHerdr()
    pane = herdr.open_in_new_pane(["ui"], cwd="/home/hunt/work/crossweave", runner=fake)
    assert pane == "w1-2"
    assert fake.calls[0] == ["herdr", "pane", "split", "--current", "--direction", "right",
                             "--cwd", "/home/hunt/work/crossweave"]
    assert fake.calls[1] == ["herdr", "pane", "rename", "w1-2", "cw ui"]
    assert fake.calls[2] == ["herdr", "pane", "run", "w1-2", "cw ui"]


def test_arguments_are_quoted_for_the_shell():
    fake = FakeHerdr()
    herdr.open_in_new_pane(["show", "kiro", "a b;rm"], runner=fake)
    assert fake.calls[2][-1] == "cw show kiro 'a b;rm'"


def test_a_failed_rename_does_not_stop_the_command():
    class RenameFails(FakeHerdr):
        def __call__(self, argv, **kwargs):
            if argv[:4] == ["herdr", "pane", "rename", "w1-2"]:
                self.calls.append(argv)
                return _done(argv, 1, "", "no such pane")
            return super().__call__(argv, **kwargs)
    fake = RenameFails()
    assert herdr.open_in_new_pane(["ui"], runner=fake) == "w1-2"
    assert fake.calls[-1] == ["herdr", "pane", "run", "w1-2", "cw ui"]


def test_a_reply_without_a_pane_id_is_an_error():
    with pytest.raises(herdr.HerdrError):
        herdr.open_in_new_pane(["ui"], runner=FakeHerdr(split_stdout=json.dumps({"result": {}})))


def test_non_json_split_reply_is_an_error():
    with pytest.raises(herdr.HerdrError):
        herdr.open_in_new_pane(["ui"], runner=FakeHerdr(split_stdout="pane created"))


def test_split_failure_is_reported_and_no_command_is_sent(capsys):
    fake = FakeHerdr(split_rc=1)
    assert herdr.cmd_herdr(["ui"], environ={"HERDR_ENV": "1"}, runner=fake) == 1
    assert len(fake.calls) == 1
    assert "pane split failed" in capsys.readouterr().err


def test_inside_herdr_with_no_args_runs_plain_cw():
    fake = FakeHerdr()
    assert herdr.cmd_herdr([], environ={"HERDR_ENV": "1"}, runner=fake) == 0
    assert fake.calls[-1][-1] == "cw"


# --- outside herdr: start the server if needed, open a workspace, attach -----

def test_outside_herdr_opens_a_workspace_running_cw_ui_and_attaches(monkeypatch):
    monkeypatch.setattr(herdr.shutil, "which", lambda name: "/usr/bin/herdr")
    fake = FakeHerdr(running=True)
    attached = []
    assert herdr.cmd_herdr([], environ={}, cwd="/home/hunt/work/crossweave",
                           runner=fake, popen=fake.popen, attach=lambda: attached.append(1)) == 0
    assert fake.popen_calls == []  # server already running: nothing started
    assert ["herdr", "workspace", "create", "--cwd", "/home/hunt/work/crossweave",
            "--label", "crossweave", "--focus"] in fake.calls
    assert ["herdr", "pane", "run", "w9:p1", "cw ui"] in fake.calls
    assert attached == [1]


def test_outside_herdr_starts_the_server_when_it_is_not_running(monkeypatch):
    monkeypatch.setattr(herdr.shutil, "which", lambda name: "/usr/bin/herdr")
    fake = FakeHerdr(running=False)
    monkeypatch.setattr(herdr.time, "sleep", _no_sleep)
    assert herdr.cmd_herdr(["resume", "kiro", "sess_x"], environ={}, cwd="/tmp",
                           runner=fake, popen=fake.popen, attach=lambda: None) == 0
    assert fake.popen_calls == [["herdr", "server"]]
    assert ["herdr", "pane", "run", "w9:p1", "cw resume kiro sess_x"] in fake.calls


def test_outside_herdr_a_failed_workspace_create_attaches_nothing(monkeypatch, capsys):
    monkeypatch.setattr(herdr.shutil, "which", lambda name: "/usr/bin/herdr")
    fake = FakeHerdr(running=True, create_rc=1, create_stdout="")
    attached = []
    assert herdr.cmd_herdr([], environ={}, runner=fake, popen=fake.popen,
                           attach=lambda: attached.append(1)) == 1
    assert attached == []
    assert "workspace create failed" in capsys.readouterr().err


def test_outside_herdr_without_herdr_on_path_does_nothing(monkeypatch, capsys):
    monkeypatch.setattr(herdr.shutil, "which", lambda name: None)
    fake = FakeHerdr()
    assert herdr.cmd_herdr([], environ={}, runner=fake, popen=fake.popen,
                           attach=lambda: None) == 1
    assert fake.calls == [] and fake.popen_calls == []
    assert "herdr is not on PATH" in capsys.readouterr().err


def test_cli_dispatch_hands_herdr_its_arguments(monkeypatch):
    from crossweave import cli
    seen = []
    monkeypatch.setattr(herdr, "cmd_herdr", lambda args: seen.append(args) or 3)
    monkeypatch.setattr("sys.argv", ["cw", "herdr", "ui"])
    with pytest.raises(SystemExit) as exc:
        cli.main()
    assert exc.value.code == 3
    assert seen == [["ui"]]
