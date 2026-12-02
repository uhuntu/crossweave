"""cw herdr: open a cw command in a new herdr pane. herdr itself is replaced
by a fake runner, so these tests never touch a real herdr server."""
import json
import subprocess

import pytest

from crossweave import herdr


class FakeRunner:
    def __init__(self, split_stdout=None, split_rc=0, run_rc=0):
        self.calls = []
        self.split_stdout = split_stdout if split_stdout is not None else json.dumps(
            {"result": {"pane": {"pane_id": "w1-2"}}})
        self.split_rc = split_rc
        self.run_rc = run_rc

    def __call__(self, argv, **kwargs):
        self.calls.append(argv)
        if argv[:3] == ["herdr", "pane", "split"]:
            return subprocess.CompletedProcess(argv, self.split_rc, self.split_stdout, "")
        return subprocess.CompletedProcess(argv, self.run_rc, "", "")


def test_inside_herdr_needs_herdr_env_1():
    assert herdr.inside_herdr({"HERDR_ENV": "1"}) is True
    assert herdr.inside_herdr({"HERDR_ENV": "0"}) is False
    assert herdr.inside_herdr({}) is False


def test_splits_the_current_pane_and_runs_cw_in_the_new_one():
    fake = FakeRunner()
    pane = herdr.open_in_new_pane(["ui"], cwd="/home/hunt/work/crossweave", runner=fake)
    assert pane == "w1-2"
    assert fake.calls[0] == ["herdr", "pane", "split", "--current", "--direction", "right",
                             "--cwd", "/home/hunt/work/crossweave"]
    assert fake.calls[1] == ["herdr", "pane", "rename", "w1-2", "cw ui"]
    assert fake.calls[2] == ["herdr", "pane", "run", "w1-2", "cw ui"]


def test_a_failed_rename_does_not_stop_the_command():
    class RenameFails(FakeRunner):
        def __call__(self, argv, **kwargs):
            if argv[2:3] == ["rename"]:
                self.calls.append(argv)
                return subprocess.CompletedProcess(argv, 1, "", "no such pane")
            return super().__call__(argv, **kwargs)
    fake = RenameFails()
    assert herdr.open_in_new_pane(["ui"], runner=fake) == "w1-2"
    assert fake.calls[-1] == ["herdr", "pane", "run", "w1-2", "cw ui"]


def test_arguments_are_quoted_for_the_shell():
    fake = FakeRunner()
    herdr.open_in_new_pane(["show", "kiro", "a b;rm"], runner=fake)
    assert fake.calls[2][-1] == "cw show kiro 'a b;rm'"


def test_no_arguments_runs_plain_cw(monkeypatch):
    fake = FakeRunner()
    assert herdr.cmd_herdr([], environ={"HERDR_ENV": "1"}, runner=fake) == 0
    assert fake.calls[-1][-1] == "cw"


def test_refuses_outside_herdr_and_runs_nothing(capsys):
    fake = FakeRunner()
    assert herdr.cmd_herdr(["ui"], environ={}, runner=fake) == 1
    assert fake.calls == []
    assert "not inside a herdr pane" in capsys.readouterr().err


def test_split_failure_is_reported_and_no_command_is_sent(capsys):
    fake = FakeRunner(split_rc=1)
    assert herdr.cmd_herdr(["ui"], environ={"HERDR_ENV": "1"}, runner=fake) == 1
    assert len(fake.calls) == 1
    assert "pane split failed" in capsys.readouterr().err


def test_a_reply_without_a_pane_id_is_an_error():
    fake = FakeRunner(split_stdout=json.dumps({"result": {}}))
    with pytest.raises(herdr.HerdrError):
        herdr.open_in_new_pane(["ui"], runner=fake)


def test_non_json_reply_is_an_error():
    fake = FakeRunner(split_stdout="pane created")
    with pytest.raises(herdr.HerdrError):
        herdr.open_in_new_pane(["ui"], runner=fake)


def test_cli_dispatch_routes_herdr(monkeypatch):
    from crossweave import cli
    monkeypatch.delenv("HERDR_ENV", raising=False)
    monkeypatch.setattr("sys.argv", ["cw", "herdr", "ui"])
    with pytest.raises(SystemExit) as exc:
        cli.main()
    assert exc.value.code == 1
