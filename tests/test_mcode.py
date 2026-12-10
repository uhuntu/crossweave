"""mcode: MiniMax Code's dated session directories and its state database.

The store is the runtime's own: a session is a directory under
`<data dir>/v2/sessions/<YYYY>/<MM>/<DD>/` holding manifest.json and
messages.jsonl, while the title and the workspace live in
`<data dir>/v2/sqlite/runtime-state.sqlite`. These tests build that shape in
a temp directory -- never the machine's real ~/.minimax -- and hold the
reader to the same contract every other tool meets: labelled records,
titles, turns, last message, snippets, the literal scan, resume, handoff,
and a store that is only ever read.
"""

import base64
import json
import os
import sqlite3

import pytest

from crossweave import cli, delete, doctor, mcode, rename, search, sessions, web

SID = "mvs_399e8d1e9cd84d61b70815e99ded57fe"
SID2 = "mvs_0f4d27eb45274abda418550a06327740"
CWD = "/home/hunt/work/crossweave"

CREATED_MS = 1_796_803_350_781
UPDATED_MS = 1_796_803_428_296

SCHEMA = """
CREATE TABLE local_runtime_sessions (
    session_id TEXT, title TEXT, workspace_dir TEXT,
    created_at_ms INTEGER, updated_at_ms INTEGER,
    archived INTEGER, visibility TEXT, session_kind TEXT,
    parent_session_id TEXT, history_relative_dir TEXT);
"""


def _b64(sid):
    return base64.urlsafe_b64encode(sid.encode("utf-8")).decode("ascii").rstrip("=")


def _msg(role, *blocks, **extra):
    return {"message_id": "msg-%s" % os.urandom(4).hex(), "turn_id": "turn_1",
            "message": {"role": role, "content": list(blocks), **extra}}


def text(t):
    return {"type": "text", "text": t}


def thinking(t):
    return {"type": "thinking", "thinking": t}


def call(name, **arguments):
    return {"type": "toolCall", "id": "call_1", "name": name, "arguments": arguments}


def write_session(root, sid=SID, *, day="2026/12/09", stamp="08-02-30-781",
                  messages=None, manifest=True, created_ms=CREATED_MS, updated_ms=UPDATED_MS):
    """One session directory, named the way the runtime names them."""
    sdir = root / "v2" / "sessions" / day / ("%s-session_%s" % (stamp, _b64(sid)))
    sdir.mkdir(parents=True)
    if manifest:
        (sdir / "manifest.json").write_text(json.dumps({
            "schemaVersion": 1, "sessionId": sid,
            "createdAtMs": created_ms, "updatedAtMs": updated_ms,
            "source": "local-runtime", "layout": "v2-final-dated-session",
        }), encoding="utf-8")
    if messages is None:
        messages = [
            _msg("user", text("set up the mcode reader")),
            _msg("assistant", thinking("check the schema"), call("bash", command="ls v2")),
            _msg("toolResult", text("manifest.json messages.jsonl")),
            _msg("assistant", text("Reader configured.")),
            _msg("user", text("thanks")),
        ]
    with open(sdir / "messages.jsonl", "w", encoding="utf-8") as fh:
        for entry in messages:
            fh.write(json.dumps(entry, ensure_ascii=False, separators=(",", ":")) + "\n")
    return sdir


def write_db(root, rows):
    """The state database, with only the columns the reader asks for."""
    db = root / "v2" / "sqlite" / "runtime-state.sqlite"
    db.parent.mkdir(parents=True, exist_ok=True)
    con = sqlite3.connect(db)
    con.executescript(SCHEMA)
    for row in rows:
        con.execute(
            "INSERT INTO local_runtime_sessions VALUES (?,?,?,?,?,?,?,?,?,?)",
            (row.get("session_id"), row.get("title"), row.get("workspace_dir"),
             row.get("created_at_ms"), row.get("updated_at_ms"),
             row.get("archived", 0), row.get("visibility", "visible"),
             row.get("session_kind", "conversation"), row.get("parent_session_id"),
             row.get("history_relative_dir")))
    con.commit()
    con.close()
    return db


@pytest.fixture
def store(tmp_path, monkeypatch):
    root = tmp_path / "minimax"
    root.mkdir()
    monkeypatch.setattr(mcode, "MCODE_HOME", str(root))
    return root


# --- the reader --------------------------------------------------------------


def test_records_are_labelled_mcode_and_join_the_state_db(store):
    write_session(store)
    write_db(store, [{"session_id": SID, "title": "MCode reader", "workspace_dir": CWD,
                     "created_at_ms": CREATED_MS, "updated_at_ms": UPDATED_MS}])
    [r] = mcode.mcode_light_records()
    assert r["tool"] == "mcode"
    assert r["id"] == SID
    assert r["title"] == "MCode reader"
    assert r["cwd"] == CWD
    assert r["ts"] == UPDATED_MS // 1000
    assert r["started"] == CREATED_MS // 1000
    assert r["path"].endswith("session_" + _b64(SID))


def test_without_a_state_db_the_files_alone_answer(store):
    """A missing database is not an error: the title falls back to the first
    genuine prompt, the times come from the manifest, and there is no cwd."""
    write_session(store)
    [r] = mcode.mcode_light_records()
    assert r["title"] == "set up the mcode reader"
    assert r["cwd"] is None
    assert r["ts"] == UPDATED_MS // 1000
    assert mcode.mcode_session_cwd(SID) is None


def test_a_state_db_of_an_unknown_schema_reads_as_absent(store):
    """A future runtime that renames a column is a store this reader cannot
    see -- not a traceback over every command."""
    write_session(store)
    db = store / "v2" / "sqlite" / "runtime-state.sqlite"
    db.parent.mkdir(parents=True, exist_ok=True)
    con = sqlite3.connect(db)
    con.execute("CREATE TABLE local_runtime_sessions (session_id TEXT, something_else TEXT)")
    con.commit()
    con.close()
    assert [r["id"] for r in mcode.mcode_light_records()] == [SID]


def test_the_id_is_decoded_from_the_directory_name_without_a_manifest(store):
    write_session(store, manifest=False)
    [r] = mcode.mcode_light_records()
    assert r["id"] == SID


def test_archived_and_subagent_sessions_need_all(store):
    write_session(store, SID)
    write_session(store, SID2, stamp="06-31-18-464")
    write_db(store, [
        {"session_id": SID, "title": "kept", "workspace_dir": CWD},
        {"session_id": SID2, "title": "archived", "archived": 1},
    ])
    assert [r["id"] for r in mcode.mcode_light_records()] == [SID]
    assert {r["id"] for r in mcode.mcode_light_records(show_all=True)} == {SID, SID2}


def test_a_subagent_session_is_left_out_like_step_s_own(store):
    write_session(store, SID)
    write_session(store, SID2, stamp="06-31-18-464")
    write_db(store, [
        {"session_id": SID, "title": "kept"},
        {"session_id": SID2, "title": "child", "parent_session_id": SID},
    ])
    assert [r["id"] for r in mcode.mcode_light_records()] == [SID]
    assert len(mcode.mcode_light_records(show_all=True)) == 2


def test_a_session_nobody_spoke_in_is_not_listed(store):
    write_session(store, SID, messages=[_msg("assistant", text("hello"))])
    assert mcode.mcode_light_records() == []


def test_corrupt_lines_are_skipped(store):
    sdir = write_session(store)
    with open(sdir / "messages.jsonl", "a", encoding="utf-8") as fh:
        fh.write("{not json\n\n[1, 2]\n" + json.dumps({"message": "str"}) + "\n")
    assert mcode.mcode_session_turns(str(sdir)) == 2
    assert mcode.mcode_handoff_messages(str(sdir))[0] == ("user", "set up the mcode reader")


def test_resolve_matches_with_and_without_the_mvs_prefix(store):
    write_session(store, SID)
    write_session(store, SID2, stamp="06-31-18-464")
    assert mcode.mcode_resolve("mvs_399e") == [SID]
    assert mcode.mcode_resolve("399e") == [SID]
    assert mcode.mcode_resolve("mvs_") == sorted([SID, SID2])
    assert mcode.mcode_resolve("nope") == []


def test_turns_last_message_and_handoff_export(store):
    sdir = write_session(store)
    assert mcode.mcode_session_turns(str(sdir)) == 2
    assert mcode.mcode_last_message(str(sdir)) == "thanks"
    # what was said, not what happened: no thinking, no calls, no results
    assert mcode.mcode_handoff_messages(str(sdir)) == [
        ("user", "set up the mcode reader"),
        ("assistant", "Reader configured."),
        ("user", "thanks"),
    ]


def test_the_last_message_walks_past_a_trailing_tool_result(store):
    sdir = write_session(store, messages=[
        _msg("user", text("run it")),
        _msg("assistant", call("bash", command="ls")),
        _msg("toolResult", text("a lot of output")),
    ])
    assert mcode.mcode_last_message(str(sdir)) == "run it"


def test_snippet_carries_what_was_said_and_what_calls_carried(store):
    sdir = write_session(store)
    snippet = mcode.mcode_snippet(str(sdir))
    assert "set up the mcode reader" in snippet
    assert "bash" in snippet and "ls v2" in snippet
    assert "check the schema" not in snippet  # thinking stays out


def test_a_profile_beside_the_default_directory_is_read_too(store, tmp_path):
    write_session(store, SID)
    profile = tmp_path / "minimax-work"
    write_session(profile, SID2, stamp="06-31-18-464")
    assert {r["id"] for r in mcode.mcode_light_records()} == {SID, SID2}


def test_the_reader_never_writes_to_the_store(store):
    sdir = write_session(store)
    db = write_db(store, [{"session_id": SID, "title": "kept", "workspace_dir": CWD}])
    before = sorted((p.name, p.stat().st_mtime_ns) for p in sdir.iterdir())
    db_before = (db.stat().st_mtime_ns, db.stat().st_size)
    mcode.mcode_light_records(show_all=True)
    mcode.mcode_title(str(sdir), "kept")
    mcode.mcode_last_message(str(sdir))
    assert sorted((p.name, p.stat().st_mtime_ns) for p in sdir.iterdir()) == before
    assert (db.stat().st_mtime_ns, db.stat().st_size) == db_before


def test_the_state_db_is_opened_read_only(store, monkeypatch):
    write_session(store)
    write_db(store, [{"session_id": SID, "title": "kept"}])
    seen = []
    real = sqlite3.connect

    def spy(target, *args, **kwargs):
        seen.append((target, kwargs.get("uri")))
        return real(target, *args, **kwargs)

    monkeypatch.setattr(sqlite3, "connect", spy)
    mcode.mcode_light_records()
    assert seen and all("mode=ro" in target for target, _uri in seen)


# --- wiring into sessions.py --------------------------------------------------


def test_mcode_is_a_registered_session_tool():
    assert "mcode" in sessions.TOOLS
    assert "mcode" in cli.TOOLS
    assert "mcode" in sessions.ID_RESOLVERS


def test_listing_row_turns_and_last_message_come_from_the_store(store, tmp_path):
    write_session(store, SID)
    write_db(store, [{"session_id": SID, "title": "MCode reader", "workspace_dir": str(tmp_path)}])
    rec = next(r for r in sessions._all_light_records() if r["id"] == SID)
    assert rec["tool"] == "mcode"
    assert sessions._resolve_title_and_cwd(rec) == ("MCode reader", str(tmp_path))
    assert sessions.session_turns(rec) == 2
    assert sessions.session_last_message(rec) == "thanks"
    assert sessions._transcript_path(rec).endswith("messages.jsonl")


def test_find_record_and_handoff_export(store, tmp_path):
    write_session(store, SID)
    write_db(store, [{"session_id": SID, "title": "MCode reader", "workspace_dir": str(tmp_path)}])
    assert sessions._find_record("mcode", SID)["id"] == SID
    assert sessions._find_record("mcode", "mvs_nope") is None
    cwd, transcript = sessions.session_handoff_details("mcode", SID)
    assert cwd == str(tmp_path)
    assert "# Crossweave handoff from mcode" in transcript
    assert "Reader configured." in transcript
    assert "manifest.json messages.jsonl" not in transcript  # a result is not what was said


def test_resume_opens_the_session_by_id(store, tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    write_session(store, SID)
    write_db(store, [{"session_id": SID, "title": "MCode reader", "workspace_dir": str(tmp_path)}])
    ran = []
    monkeypatch.setattr(sessions, "exec_or_die", ran.append)
    sessions.cmd_resume(["mcode", "399e"])
    assert ran == [["mcode", "--session", SID]]


def test_resume_without_an_id_opens_mcode_s_own_browser(monkeypatch):
    ran = []
    monkeypatch.setattr(sessions, "exec_or_die", ran.append)
    sessions.cmd_resume(["mcode"])
    assert ran == [["mcode", "--session"]]


def test_handoff_into_mcode_is_one_interactive_step(store, tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(sessions, "HANDOFF_DIR", str(tmp_path / "handoffs"))
    write_session(store, SID)
    write_db(store, [{"session_id": SID, "title": "MCode reader", "workspace_dir": str(tmp_path)}])
    launched = []
    monkeypatch.setattr(sessions, "exec_or_die", lambda argv: launched.append(argv))
    sessions.perform_handoff("mcode", SID, "mcode", [])
    assert launched, "mcode was not launched"
    argv = launched[-1]
    # mcode takes a bare positional prompt, so the seed needs no separate run
    assert argv[:2] == ["mcode", argv[1]]
    assert "Read the complete conversation export at" in argv[1]


def test_a_session_mcode_seeded_is_recognized_as_a_handoff(store):
    sdir = write_session(store, SID, messages=[
        _msg("user", text("Continue the work from this claude session (abc123). "
                          "Read the complete conversation export at /tmp/x.md.")),
        _msg("assistant", text("on it")),
    ])
    assert sessions.handoff_source(str(sdir / "messages.jsonl"), "mcode") == ("claude", "abc123")


# --- search ------------------------------------------------------------------


def test_search_gathers_mcode_candidates(store, tmp_path):
    write_session(store, SID)
    write_db(store, [{"session_id": SID, "title": "MCode reader", "workspace_dir": str(tmp_path)}])
    assert {r["id"] for r in search.gather_candidates("mcode")} == {SID}
    assert SID in {r["id"] for r in search.gather_candidates(None)}
    rec = next(r for r in search.gather_candidates("mcode"))
    assert "set up the mcode reader" in search.snippet_for(rec)


def test_the_literal_scan_reads_calls_and_results(store, tmp_path):
    write_session(store, SID, messages=[
        _msg("user", text("hello")),
        _msg("assistant", call("bash", command="grep zebra_marker_77 config.json")),
        _msg("toolResult", text("nothing yet")),
        _msg("assistant", text("the otter_marker_88 is in the result only")),
    ])
    rec = next(r for r in search.gather_candidates("mcode"))
    assert [h["id"] for h in sessions.literal_matches([rec], "zebra_marker_77")] == [SID]
    assert [h["id"] for h in sessions.literal_matches([rec], "otter_marker_88")] == [SID]
    assert sessions.literal_matches([rec], "no_such_term_here") == []


# --- the wrapper -------------------------------------------------------------


def test_build_command_maps_the_common_flags():
    assert cli.build_command("mcode", []) == ["mcode"]
    assert cli.build_command("mcode", ["-p", "hi"]) == ["mcode", "exec", "hi"]
    assert cli.build_command("mcode", ["-c", "-m", "prov/model"]) == ["mcode", "-c", "-m", "prov/model"]
    assert cli.build_command("mcode", ["-p", "-c", "-m", "prov/model", "hi"]) == \
        ["mcode", "exec", "--continue", "--model", "prov/model", "hi"]
    assert cli.wants_context("mcode", [])


def test_mcode_takes_no_yolo_or_add_dir_guesses():
    with pytest.raises(cli.UsageError):
        cli.build_command("mcode", ["-y"])
    with pytest.raises(cli.UsageError):
        cli.build_command("mcode", ["--add-dir", "x"])
    # its own flags ride through untouched
    assert cli.build_command("mcode", ["--", "--permission", "full"]) == \
        ["mcode", "--permission", "full"]


# --- read-only surfaces ------------------------------------------------------


def test_delete_refuses_a_mcode_row(store, tmp_path, capsys):
    sdir = write_session(store, SID)
    record = next(r for r in mcode.mcode_light_records(show_all=True))
    assert delete._paths(record) == []
    with pytest.raises(ValueError):
        delete.delete_record(record)
    assert sdir.exists(), "the session directory must not have moved"


def test_cmd_delete_names_why_it_refuses(store, tmp_path, monkeypatch, capsys):
    write_session(store, SID)
    monkeypatch.setattr(sessions, "LIST_CACHE_FILE", str(tmp_path / "cache.json"))
    monkeypatch.setattr(sessions, "read_list_cache",
                        lambda: [{"tool": "mcode", "id": SID}])
    assert delete.cmd_delete(["1", "-y"]) == 1
    assert "runtime" in capsys.readouterr().err


def test_rename_mcode_updates_state_db_and_marks_manual(store):
    write_session(store, SID)
    db = write_db(store, [{"session_id": SID, "title": "Old title", "updated_at_ms": 1700000000000}])
    con = sqlite3.connect(db)
    con.execute("ALTER TABLE local_runtime_sessions ADD COLUMN extra_data_json TEXT NOT NULL DEFAULT '{}'")
    con.execute(
        "UPDATE local_runtime_sessions SET extra_data_json = ? WHERE session_id = ?",
        (json.dumps({"titleSource": "auto", "titleReviewState": "pending", "origin": "user"}), SID),
    )
    con.commit()
    con.close()

    record = next(r for r in mcode.mcode_light_records(show_all=True))
    assert "mcode" in rename._RENAMABLE
    assert mcode.mcode_has_custom_title(SID) is False
    assert rename._apply(record, "PN722x Android host setup") is True

    con = sqlite3.connect(db)
    title, updated_at_ms, extra_raw = con.execute(
        "SELECT title, updated_at_ms, extra_data_json FROM local_runtime_sessions WHERE session_id = ?",
        (SID,),
    ).fetchone()
    con.close()
    assert title == "PN722x Android host setup"
    assert updated_at_ms == 1700000000000
    extra = json.loads(extra_raw)
    assert extra["titleSource"] == "manual"
    assert extra["titleReviewState"] == "completed"
    assert extra["origin"] == "user"
    assert mcode.mcode_has_custom_title(SID) is True
    assert mcode.mcode_light_records()[0]["title"] == "PN722x Android host setup"

    # Extra-home (read-only) rows are still refused.
    assert rename._apply({**record, "extra_home": "/mnt/win"}, "Blocked") is False


def test_doctor_reports_the_store(store, capsys):
    write_session(store, SID)
    write_db(store, [{"session_id": SID, "title": "MCode reader"}])
    assert doctor.cmd_doctor(["--tool", "mcode"]) == 0
    out = capsys.readouterr().out
    assert "mcode" in out and "ok" in out and "1 session" in out


def test_chat_continues_the_exact_session_headlessly():
    """`cw chat mcode` rides on `mcode exec --session <id>`, verified live
    against an idle session (same id back, the turn in its transcript)."""
    from crossweave import chat

    assert "mcode" in chat.CHAT_TOOLS
    assert chat.turn_command("mcode", SID, "next") == ["mcode", "exec", "--session", SID, "next"]


def test_web_conversation_view_shows_mcode_turns(store):
    sdir = write_session(store, SID)
    record = {"tool": "mcode", "id": SID, "path": str(sdir)}
    assert web._session_messages("mcode", SID, record) == [
        ("user", "set up the mcode reader"),
        ("assistant", "Reader configured."),
        ("user", "thanks"),
    ]
