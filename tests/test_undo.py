"""/undo puts back what the last turn's file tools changed, and nothing it cannot vouch for."""

import os
import stat
from types import SimpleNamespace

import pytest

from eirene.commands import dispatch
from eirene.core import checkpoints
from eirene.providers.base import Done, TextDelta, ToolCall
from eirene.providers.history import provider_history
from test_agent import Script, build, drive


def app_for(runner):
    said = []
    app = SimpleNamespace(agent=runner, session=runner.session, sandbox=runner.sandbox, config=runner.config,
                          turn=None, say=lambda text, level="info", **_: said.append((level, str(text))))
    return app, said


def edit(call_id, path, old, new):
    return [ToolCall(call_id, "edit_file", {"path": path, "old_string": old, "new_string": new}), Done("tool_use")]


async def test_undo_restores_edits_and_removes_new_files(workdir):
    (workdir / "a.py").write_bytes(b"alpha\r\nbeta\r\n")
    provider = Script(edit("c1", "a.py", "alpha", "ALPHA"),
                      [ToolCall("c2", "write_file", {"path": "new/b.py", "content": "fresh\n"}), Done("tool_use")],
                      edit("c3", "a.py", "beta", "BETA"),
                      [TextDelta("done"), Done("stop")])
    runner = build(workdir, provider)
    await drive(runner)
    assert (workdir / "a.py").read_bytes() == b"ALPHA\r\nBETA\r\n"
    app, said = app_for(runner)
    await dispatch(app, "/undo")
    assert (workdir / "a.py").read_bytes() == b"alpha\r\nbeta\r\n", "line endings come back exactly"
    assert not (workdir / "new" / "b.py").exists()
    assert any("restored a.py" in text and "removed" in text for _, text in said)
    note = provider_history(runner.session.messages)[-1]["content"]
    assert "undid the previous turn" in note and "a.py" in note
    said.clear()
    await dispatch(app, "/undo")
    assert "nothing to undo" in said[0][1]
    runner.session.close()


async def test_undo_goes_back_one_turn_at_a_time(workdir):
    (workdir / "a.txt").write_text("one\n", encoding="utf-8")
    provider = Script(edit("c1", "a.txt", "one", "two"), [TextDelta("ok"), Done("stop")],
                      edit("c2", "a.txt", "two", "three"), [TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider)
    await drive(runner)
    await drive(runner, "again")
    app, said = app_for(runner)
    await dispatch(app, "/undo")
    assert (workdir / "a.txt").read_text(encoding="utf-8") == "two\n"
    assert any("1 left" in text for _, text in said)
    await dispatch(app, "/undo")
    assert (workdir / "a.txt").read_text(encoding="utf-8") == "one\n"
    runner.session.close()


async def test_a_file_changed_since_is_left_alone(workdir):
    (workdir / "a.txt").write_text("one\n", encoding="utf-8")
    (workdir / "b.txt").write_text("one\n", encoding="utf-8")
    provider = Script(edit("c1", "a.txt", "one", "two"), edit("c2", "b.txt", "one", "two"),
                      [TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider)
    await drive(runner)
    (workdir / "a.txt").write_text("mine now\n", encoding="utf-8")
    app, said = app_for(runner)
    await dispatch(app, "/undo")
    assert (workdir / "a.txt").read_text(encoding="utf-8") == "mine now\n"
    assert (workdir / "b.txt").read_text(encoding="utf-8") == "one\n"
    assert any(level == "warn" and "a.txt" in text for level, text in said)
    runner.session.close()


async def test_commands_that_may_write_files_are_named_not_undone(workdir):
    (workdir / "a.txt").write_text("one\n", encoding="utf-8")
    provider = Script(edit("c1", "a.txt", "one", "two"),
                      [ToolCall("c2", "run_command", {"command": "touch made.txt"}), Done("tool_use")],
                      [TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider, execution_isolation="none")
    await drive(runner)
    app, said = app_for(runner)
    await dispatch(app, "/undo")
    assert (workdir / "a.txt").read_text(encoding="utf-8") == "one\n"
    assert any(level == "warn" and "touch made.txt" in text for level, text in said)
    runner.session.close()


async def test_a_turn_that_only_read_leaves_nothing_to_undo(workdir):
    provider = Script([ToolCall("c1", "list_dir", {"path": "."}), Done("tool_use")], [TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider)
    await drive(runner)
    assert checkpoints.pending(runner.session.id) == 0
    runner.session.close()


async def test_undo_waits_for_a_running_turn(workdir):
    runner = build(workdir, Script([TextDelta("ok"), Done("stop")]))
    app, said = app_for(runner)
    app.turn = SimpleNamespace(done=lambda: False)
    await dispatch(app, "/undo")
    assert said[0][0] == "warn" and "wait" in said[0][1]
    runner.session.close()


@pytest.mark.skipif(os.name == "nt", reason="POSIX permission bits")
def test_restore_keeps_the_file_mode(tmp_path):
    target = tmp_path / "run.sh"
    target.write_text("#!/bin/sh\n", encoding="utf-8")
    target.chmod(0o750)
    checkpoints.before("s", [target])
    target.write_text("changed\n", encoding="utf-8")
    target.chmod(0o600)
    checkpoints.after("s", [target])
    report = checkpoints.undo("s")
    assert report.restored == [str(target)]
    assert target.read_text(encoding="utf-8") == "#!/bin/sh\n"
    assert stat.S_IMODE(target.stat().st_mode) == 0o750


def test_a_read_only_file_can_be_restored(tmp_path):
    target = tmp_path / "locked.txt"
    target.write_text("before\n", encoding="utf-8")
    checkpoints.before("s", [target])
    target.write_text("after\n", encoding="utf-8")
    checkpoints.after("s", [target])
    target.chmod(stat.S_IREAD)
    try:
        assert checkpoints.undo("s").restored == [str(target)]
        assert target.read_text(encoding="utf-8") == "before\n"
    finally:
        target.chmod(stat.S_IREAD | stat.S_IWRITE)


def test_only_recent_turns_are_kept(tmp_path):
    target = tmp_path / "f.txt"
    for number in range(checkpoints.KEEP_TURNS + 3):
        target.write_text(str(number), encoding="utf-8")
        checkpoints.begin("s")
        checkpoints.before("s", [target])
    assert checkpoints.pending("s") == checkpoints.KEEP_TURNS
