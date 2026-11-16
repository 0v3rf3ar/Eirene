"""One advertised tool per job; the older names still run for saved sessions, routines and plugins."""

import pytest

from eirene.core import plans
from eirene.core.errors import ToolError
from eirene.tools import registry

OLD_NAMES = {"plan_show", "plan_update", "plan_set_status", "plan_clear", "find_symbol", "find_references"}


def test_every_tool_has_exactly_one_handler():
    assert set(registry.BY_NAME) - set(registry.HANDLERS) == set(registry.AGENT_TOOLS)
    assert set(registry.HANDLERS) <= set(registry.BY_NAME)
    assert set(registry.TOOL_GROUP) <= set(registry.BY_NAME)


def test_old_names_are_not_offered_but_still_known():
    offered = {spec["name"] for spec in registry.specs()}
    assert not offered & OLD_NAMES
    assert {"plan", "search_text", "glob", "list_dir"} <= offered
    for name in OLD_NAMES:
        assert registry.kind_of(name) == registry.READ
        assert name in registry.HANDLERS


async def test_plan_tool_sets_updates_and_clears(box):
    steps = [{"text": "read"}, {"text": "fix"}]
    shown = await registry.execute("plan", {"action": "set", "objective": "ship", "steps": steps}, box, plan_scope="s")
    assert "Objective: ship" in shown and "1. [ ] read" in shown
    shown = await registry.execute("plan", {"action": "status", "index": 2, "status": "in_progress"}, box, plan_scope="s")
    assert "2. [>] fix" in shown
    assert plans.load(box.root, "s").active
    await registry.execute("plan", {"action": "clear"}, box, plan_scope="s")
    assert not plans.load(box.root, "s").active


@pytest.mark.parametrize("args", [
    {"action": "set", "steps": []}, {"action": "status", "index": 1}, {"action": "erase"}])
async def test_plan_tool_explains_a_malformed_call(box, args):
    with pytest.raises(ToolError, match="plan"):
        await registry.execute("plan", args, box, plan_scope="s")


async def test_the_old_plan_names_change_the_same_plan(box):
    await registry.execute("plan_update", {"objective": "ship", "steps": [{"text": "read"}]}, box, plan_scope="s")
    shown = await registry.execute("plan", {"action": "status", "index": 1, "status": "completed"}, box, plan_scope="s")
    assert "1. [x] read" in shown
    assert await registry.execute("plan_show", {}, box, plan_scope="s") == shown


async def test_search_kinds_match_the_old_tools(workdir, box):
    (workdir / "mod.py").write_text("def target():\n    return 1\n\nvalue = target()\n", encoding="utf-8")
    symbol = await registry.execute("search_text", {"pattern": "target", "kind": "symbol"}, box)
    assert symbol == await registry.execute("find_symbol", {"name": "target"}, box)
    assert "mod.py" in symbol
    references = await registry.execute("search_text", {"pattern": "target", "kind": "references"}, box)
    assert references == await registry.execute("find_references", {"symbol": "target"}, box)
    plain = await registry.execute("search_text", {"pattern": "value = "}, box)
    assert "mod.py" in plain
    with pytest.raises(ToolError, match="kind"):
        await registry.execute("search_text", {"pattern": "x", "kind": "semantic"}, box)


def test_plan_calls_have_a_readable_label(box):
    assert registry.describe("plan", {"action": "status", "index": 2, "status": "completed"}, box) == "step 2: completed"
    assert registry.describe("plan", {"action": "set"}, box) == "set the plan"
