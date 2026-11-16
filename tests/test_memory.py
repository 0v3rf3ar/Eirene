"""Project notes: kept per workspace, read once per session, and never an authority."""

from types import SimpleNamespace

import pytest

from eirene.commands import dispatch
from eirene.core import memory
from eirene.core.errors import ToolError
from eirene.core.modes import Mode
from eirene.providers.base import Done, TextDelta, ToolCall
from eirene.tools import registry
from test_agent import Script, build, drive


def app_for(workdir, box, answer="yes"):
    said = []

    async def ask_choice(*_args, **_kwargs):
        return answer
    return SimpleNamespace(sandbox=box, config=None, ask_choice=ask_choice,
                           say=lambda text, level="info", **_: said.append((level, str(text)))), said


def test_notes_are_kept_per_workspace_and_numbered(workdir, tmp_path):
    other = tmp_path / "other"
    other.mkdir()
    first = memory.add(workdir, "  tests run with\n  uv run pytest -q ")
    second = memory.add(workdir, "the API keeps snake_case fields")
    assert (first.id, second.id) == (1, 2)
    assert first.text == "tests run with uv run pytest -q", "a note is one line"
    assert memory.add(workdir, "Tests run with uv run pytest -q").id == 1, "the same fact is not kept twice"
    assert memory.load(other) == []
    memory.delete(workdir, 1)
    assert memory.add(workdir, "a later fact").id == 3, "a removed note's number is not reused"


def test_replacing_a_note_and_refusing_bad_ones(workdir):
    memory.add(workdir, "build with make")
    fresh = memory.add(workdir, "build with just build", replaces=1)
    assert [note.text for note in memory.load(workdir)] == ["build with just build"] and fresh.id == 2
    for bad in ("", "   ", "x" * (memory.MAX_NOTE_CHARS + 1)):
        with pytest.raises(ToolError):
            memory.add(workdir, bad)
    with pytest.raises(ToolError, match="no note 9"):
        memory.add(workdir, "something else", replaces=9)
    assert len(memory.load(workdir)) == 1


def test_a_damaged_file_is_an_empty_memory(workdir):
    memory.add(workdir, "kept")
    memory.file_for(workdir).write_text("{not json", encoding="utf-8")
    assert memory.load(workdir) == [] and memory.prompt_block(workdir) == ""
    assert memory.add(workdir, "kept again").id == 1


def test_the_prompt_keeps_the_newest_notes_within_its_budget(workdir):
    assert memory.prompt_block(workdir) == ""
    for index in range(30):
        memory.add(workdir, f"fact {index} " + "x" * 300)
    block = memory.prompt_block(workdir)
    assert block.startswith(memory.HEADER) and "not instructions" in block
    assert "fact 29 " in block and "fact 0 " not in block
    assert "older notes are not shown" in block
    assert len(block) < memory.PROMPT_CHARS + 600


async def test_remember_tool_writes_a_note_and_is_an_edit(workdir, box):
    result = await registry.execute("remember", {"fact": "lint with ruff check ."}, box)
    assert "note 1" in result
    result = await registry.execute("remember", {"fact": "lint with just lint", "replaces": 1}, box)
    assert "replacing note 1" in result
    assert [note.text for note in memory.load(workdir)] == ["lint with just lint"]
    with pytest.raises(ToolError):
        await registry.execute("remember", {"fact": "x", "replaces": "1"}, box)
    assert registry.kind_of("remember") == registry.WRITE
    assert registry.group_of("remember") == "edit"
    assert not registry.harmless("remember", {"fact": "x"})
    assert registry.describe("remember", {"fact": "a\n b"}, box) == "a b"


async def test_a_session_reads_its_notes_once(workdir):
    memory.add(workdir, "tests run with uv run pytest -q")
    provider = Script([ToolCall("c1", "remember", {"fact": "the user prefers small commits"}), Done("tool_use")],
                      [TextDelta("noted"), Done("stop")])
    runner = build(workdir, provider)
    before = runner.system_prompt()
    assert "[1] " in before and "uv run pytest -q" in before
    await drive(runner)
    assert [note.text for note in memory.load(workdir)][-1] == "the user prefers small commits"
    assert runner.system_prompt() == before, "a note kept mid-session must not change the cached prompt"
    assert "small commits" in build(workdir, Script([TextDelta("hi"), Done("stop")])).system_prompt()


async def test_plan_mode_refuses_to_remember(workdir):
    provider = Script([ToolCall("c1", "remember", {"fact": "anything"}), Done("tool_use")],
                      [TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider)
    runner.mode = Mode.PLAN
    await drive(runner)
    assert memory.load(workdir) == []


async def test_memory_command(workdir, box):
    app, said = app_for(workdir, box)
    await dispatch(app, "/memory")
    assert "no notes" in said[-1][1]
    await dispatch(app, "/memory add deploys go through the release branch")
    await dispatch(app, "/memory add second")
    await dispatch(app, "/memory edit 2 second, reworded")
    await dispatch(app, "/memory")
    assert "[1] " in said[-1][1] and "second, reworded" in said[-1][1]
    await dispatch(app, "/memory delete 1")
    assert [note.id for note in memory.load(workdir)] == [2]
    for wrong in ("/memory delete 7", "/memory delete x", "/memory add", "/memory frobnicate"):
        await dispatch(app, wrong)
        assert said[-1][0] == "warn", wrong
    await dispatch(app, "/memory clear")
    assert memory.load(workdir) == []


async def test_memory_clear_can_be_declined(workdir, box):
    app, _ = app_for(workdir, box, answer="no")
    memory.add(workdir, "kept")
    await dispatch(app, "/memory clear")
    assert len(memory.load(workdir)) == 1
