"""The system prompt stays byte-identical for a session; what changes is recorded in the conversation."""

from eirene.core.modes import Mode
from eirene.core.session import Session
from eirene.providers.base import Done, TextDelta, ToolCall
from eirene.providers.history import provider_history
from eirene.providers.preflight import validate_history
from test_agent import Script, build, drive, wire


def states(history) -> list[str]:
    return [m["context_state"] for m in history if m.get("context_state")]


async def test_plan_updates_and_mode_switches_leave_the_system_prompt_and_tools_unchanged(workdir):
    steps = [{"text": "read the code"}, {"text": "fix it"}]
    provider = Script(
        [ToolCall("p1", "plan_update", {"objective": "ship", "steps": steps}), Done("tool_use")],
        [ToolCall("p2", "plan_set_status", {"index": 1, "status": "completed"}), Done("tool_use")],
        [TextDelta("done"), Done("stop")],
        [TextDelta("again"), Done("stop")])
    runner = build(workdir, provider)
    await drive(runner)
    runner.mode = Mode.MANUAL
    await drive(runner, "and now?")
    assert len(provider.systems) == 4
    assert len(set(provider.systems)) == 1, "one plan step or mode switch must not change the prompt prefix"
    assert all(tools == provider.tools_seen[0] for tools in provider.tools_seen)
    for word in ("Mode is", "Durable session plan", "Permissions:"):
        assert word not in provider.systems[0]
    runner.session.close()


async def test_state_travels_with_the_request_and_is_recorded_once(workdir):
    provider = Script([ToolCall("c1", "list_dir", {"path": "."}), Done("tool_use")],
                      [TextDelta("ok"), Done("stop")],
                      [TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider)
    await drive(runner)
    await drive(runner, "more")
    history = runner.session.messages
    assert len(states(history)) == 1, "unchanged state is not repeated"
    assert [m["role"] for m in history] == ["user", "assistant", "tool", "assistant", "user", "assistant"]
    first = provider_history(provider.histories[0])[0]["content"]
    assert first.startswith("go\n\nEirene session state")
    assert "Mode: auto - " in first and "Permissions: sandboxed" in first and "Date: " in first
    assert history[0]["content"] == "go", "what the user typed is stored as typed"
    runner.session.close()


async def test_a_change_is_appended_and_earlier_requests_stay_a_prefix(workdir):
    provider = Script([TextDelta("one"), Done("stop")], [TextDelta("two"), Done("stop")],
                      [ToolCall("p1", "plan_update", {"objective": "ship", "steps": [{"text": "a"}]}),
                       Done("tool_use")],
                      [TextDelta("three"), Done("stop")])
    runner = build(workdir, provider)
    await drive(runner)
    runner.mode = Mode.PLAN
    await drive(runner, "look around")
    assert "Mode: plan - " in wire(provider.histories[1])
    assert len(states(runner.session.messages)) == 2
    runner.mode = Mode.AUTO
    await drive(runner, "plan it")
    sent = [provider_history(history) for history in provider.histories]
    for earlier, later in zip(sent, sent[1:]):
        assert later[:len(earlier)] == earlier, "history is only ever added to"
    for history in provider.histories:
        validate_history(history)
    runner.session.close()


async def test_state_changed_while_working_becomes_its_own_message(workdir):
    provider = Script([ToolCall("c1", "list_dir", {"path": "."}), Done("tool_use")],
                      [TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider)
    original = runner._permission_guidance
    runner._permission_guidance = lambda: original() if provider.calls == 0 else "Permissions: changed."
    await drive(runner)
    last = provider_history(provider.histories[1])[-1]
    assert last["role"] == "user" and last["content"].startswith("Eirene session state")
    assert "Permissions: changed." in last["content"]
    validate_history(provider.histories[1])
    runner.session.close()


async def test_state_survives_resume(workdir):
    provider = Script([TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider)
    await drive(runner)
    runner.session.close()
    resumed = Session.resume(runner.session.id)
    assert states(resumed.messages) == states(runner.session.messages)
    assert provider_history(resumed.messages) == provider_history(runner.session.messages)
    resumed.close()


async def test_small_local_profiles_keep_the_mode_in_their_own_prompt(workdir):
    from eirene.providers.local_profile import LocalProfile
    provider = Script([TextDelta("ok"), Done("stop")])
    provider.profile = LocalProfile("compact", 3, 8, 4, 0)
    runner = build(workdir, provider, mode=Mode.MANUAL)
    await drive(runner)
    assert "Mode is manual." in runner.system_prompt()
    assert "Mode: manual" in provider.profile.system(runner.system_prompt())
    assert not states(runner.session.messages)
    runner.session.close()


async def test_cached_input_is_counted_and_priced(workdir):
    from eirene.providers.base import Usage
    provider = Script([TextDelta("ok"), Usage(1000, 10, 800), Done("stop")])
    runner = build(workdir, provider)
    events = await drive(runner)
    assert events[-1].usage.cached_input_tokens == 800
    assert runner.usage.cached_input_tokens == 800
    rates = {"input_per_million": 10.0, "output_per_million": 0.0}
    assert runner.usage.estimated_cost({"test-model": rates}) == 1000 * 10 / 1e6
    priced = {"test-model": {**rates, "cached_input_per_million": 1.0}}
    assert abs(runner.usage.estimated_cost(priced) - (200 * 10 + 800 * 1) / 1e6) < 1e-12
    runner.session.close()


def test_providers_report_what_they_read_from_cache():
    from eirene.providers import anthropic_compat, gemini, openai_compat
    usage = anthropic_compat._usage({"input_tokens": 5, "cache_read_input_tokens": 90,
                                     "cache_creation_input_tokens": 5, "output_tokens": 7})
    assert (usage.input_tokens, usage.output_tokens, usage.cached_tokens) == (100, 7, 90)
    [usage] = openai_compat._consume({"usage": {"prompt_tokens": 100, "completion_tokens": 7,
                                                "prompt_tokens_details": {"cached_tokens": 64}}}, {})
    assert usage.cached_tokens == 64
    [usage] = openai_compat._consume({"usage": {"prompt_tokens": 100, "completion_tokens": 7}}, {})
    assert usage.cached_tokens == 0
    [usage] = gemini._consume({"usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 7,
                                                 "cachedContentTokenCount": 40}}, [])
    assert usage.cached_tokens == 40
