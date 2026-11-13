"""Context windows are learned, not assumed; an oversized request is recovered, not fatal."""

from __future__ import annotations

import pytest

from eirene.core import context_window as cw
from eirene.core.agent import Notice
from eirene.core.compact import KEEP_RECENT_RESULTS, microcompact
from eirene.core.errors import ProviderError, RateLimitError
from eirene.core.session import Message
from eirene.providers.base import Done, Provider, TextDelta
from test_agent import build, drive


@pytest.fixture(autouse=True)
def home(eirene_home):
    return eirene_home


# where the number comes from

class Advertising:
    def __init__(self, tokens):
        self.tokens = tokens

    def context_window(self, model):
        return self.tokens


def test_the_order_is_config_then_learned_then_provider_then_table_then_assumed():
    provider = Advertising(500_000)
    assert cw.resolve(provider, "p", "claude-x", 12_345) == cw.Window(12_345, "config")
    cw.learn("p", "claude-x", 80_000)
    assert cw.resolve(provider, "p", "claude-x") == cw.Window(80_000, "learned")
    cw.forget("p", "claude-x")
    assert cw.resolve(provider, "p", "claude-x") == cw.Window(500_000, "provider")
    assert cw.resolve(Advertising(0), "p", "claude-x") == cw.Window(200_000, "table")
    unknown = cw.resolve(Advertising(0), "p", "mystery-1")
    assert unknown == cw.Window(cw.ASSUMED, "assumed") and unknown.guessed
    assert cw.resolve(None, "", "mystery-1").source == "assumed"


def test_the_assumed_default_is_not_the_old_sixty_thousand():
    assert cw.ASSUMED == 128_000


@pytest.mark.parametrize("item,expected", [
    ({"max_input_tokens": 1_000_000}, 1_000_000),     # Anthropic
    ({"inputTokenLimit": 1_048_576}, 1_048_576),      # Gemini
    ({"context_length": 262_144}, 262_144),           # OpenRouter, Kimi, Together
    ({"context_window": 131_072}, 131_072),           # Groq
    ({"max_context_length": 32_768}, 32_768),         # Mistral, LM Studio
    ({"max_model_len": 8192}, 8192),                  # vLLM
    ({"max_input_tokens": 0}, 0), ({"context_length": True}, 0), ({}, 0), (None, 0), ("x", 0),
])
def test_what_model_lists_state_is_read(item, expected):
    assert cw.advertised(item) == expected


@pytest.mark.parametrize("model,expected", [
    ("claude-sonnet-4-5", 200_000), ("anthropic/claude-opus-4-1", 200_000), ("gpt-5-mini", 400_000),
    ("gpt-4.1", 1_047_576), ("gpt-4o", 128_000), ("o4-mini", 200_000), ("gpt-oss:20b", 131_072),
    ("gemini-2.5-flash", 1_048_576), ("moonshot-v1-32k", 32_768), ("moonshot-v1-128k", 131_072),
    ("kimi-k2-0905-preview", 262_144), ("llama-3.3-70b-versatile", 131_072), ("nope", 0),
])
def test_the_builtin_table_covers_well_known_models(model, expected):
    assert cw.table(model) == expected


async def test_a_provider_reads_its_model_list_once_to_learn_a_window(monkeypatch):
    calls = []

    class Listed(Provider):
        async def models(self):
            calls.append(1)
            self._catalog = {"m": {"max_input_tokens": 777_000}}
            return ["m"]

    provider = Listed(None, "http://x")
    assert provider.context_window("m") == 0
    assert await provider.resolve_context_window("m") == 777_000
    assert await provider.resolve_context_window("m") == 777_000
    assert len(calls) == 1
    assert await provider.resolve_context_window("other") == 0
    assert len(calls) == 2
    assert await provider.resolve_context_window("other") == 0
    assert len(calls) == 2, "a model the list does not describe is asked about once"


def test_anthropic_and_gemini_keep_the_windows_their_lists_state():
    import asyncio
    import httpx
    from eirene.providers.anthropic_compat import AnthropicCompatible
    from eirene.providers.gemini import Gemini

    def anthropic(request):
        return httpx.Response(200, json={"data": [{"id": "claude-x", "max_input_tokens": 1_000_000}],
                                         "has_more": False})

    def gemini(request):
        return httpx.Response(200, json={"models": [{
            "name": "models/gem-x", "inputTokenLimit": 2_000_000,
            "supportedGenerationMethods": ["generateContent"]}]})

    async def run():
        for provider, handler, model, expected in (
                (AnthropicCompatible("k", "http://a/v1"), anthropic, "claude-x", 1_000_000),
                (Gemini("k", "http://g/v1beta"), gemini, "gem-x", 2_000_000)):
            from eirene.providers import base
            original = base._TRANSPORT
            base._TRANSPORT = httpx.MockTransport(handler)
            try:
                assert await provider.resolve_context_window(model) == expected
            finally:
                base._TRANSPORT = original
                await provider.close()
    asyncio.run(run())


# errors

@pytest.mark.parametrize("message,limit", [
    ("This model's maximum context length is 128000 tokens. However, your messages resulted in 150000 tokens.", 128000),
    ("prompt is too long: 210000 tokens > 200000 maximum", 200000),
    ("The input token count (1200000) exceeds the maximum number of tokens allowed (1048576).", 1048576),
    ("request (5000 tokens) exceeds the available context size (4096 tokens), try increasing it", 4096),
    ("maximum context length is 131072 tokens", 131072),
])
def test_overflow_errors_name_their_limit(message, limit):
    assert cw.is_overflow(message) and cw.parse_limit(message) == limit


@pytest.mark.parametrize("message", ["invalid api key", "rate limited by host", "model not found", ""])
def test_other_errors_are_not_overflows(message):
    assert not cw.is_overflow(message) and cw.parse_limit(message) == 0


def test_learned_windows_survive_a_restart_and_a_damaged_file(eirene_home):
    cw.learn("p", "m", 64_000)
    assert cw.learned("p", "m") == 64_000
    cw._cache = (None, {})
    assert cw.learned("p", "m") == 64_000
    cw.learn("p", "tiny", 10)
    assert cw.learned("p", "tiny") == 0, "a nonsense limit is not kept"
    (eirene_home / "context-windows.json").write_text("{broken")
    cw._cache = (None, {})
    assert cw.learned("p", "m") == 0


# clearing old tool results

def history(sizes, artifact=True):
    messages = [Message.user("goal")]
    for index, size in enumerate(sizes):
        call = {"id": f"c{index}", "name": "read_file", "arguments": {"path": f"f{index}"}}
        messages.append(Message.assistant("", [call]))
        tool = Message.tool(f"c{index}", "read_file", ("x" * size) + f"-end{index}")
        if artifact:
            tool["artifact_id"] = f"art{index}"
        messages.append(tool)
    return messages


def test_old_large_results_are_cleared_and_the_newest_stay_whole():
    messages = history([5000] * 10)
    rebuilt, cleared, saved = microcompact(messages)
    tools = [m for m in rebuilt if m["role"] == "tool"]
    assert cleared == 10 - KEEP_RECENT_RESULTS and saved > 3000
    assert all(m.get("microcompacted") for m in tools[:cleared])
    assert "art0" in tools[0]["content"] and "read_output" in tools[0]["content"]
    assert all(not m.get("microcompacted") and len(m["content"]) > 4000 for m in tools[cleared:])
    assert [m["role"] for m in rebuilt] == [m["role"] for m in messages], "the structure is intact"
    assert all(m.get("tool_call_id") for m in tools)
    assert messages[2]["content"].startswith("x" * 100), "the original history is not edited"


def test_clearing_is_idempotent_and_leaves_small_results_alone():
    once, first, _ = microcompact(history([5000] * 10))
    twice, second, _ = microcompact(once)
    assert first and second == 0
    small, cleared, _ = microcompact(history([100] * 10))
    assert cleared == 0
    without_artifact, cleared, _ = microcompact(history([1500] * 10, artifact=False))
    assert cleared == 0, "a result with no saved copy is only shortened when it is really large"
    big, cleared, _ = microcompact(history([9000] * 10, artifact=False))
    assert cleared == 4 and "shortened" in [m for m in big if m["role"] == "tool"][0]["content"]


# recovering from a request that was too large

class Rejects(Provider):
    """Refuses the first request as too large, then answers."""

    supports_tools = True
    protocol = "test"

    def __init__(self, message="This model's maximum context length is 5000 tokens.", status=400, times=1,
                 error=None):
        super().__init__(None, "http://x")
        self.message, self.status, self.times, self.error = message, status, times, error
        self.calls = []

    async def stream(self, messages, model, *, system="", tools=None, max_tokens=8192):
        self.calls.append((system[:20], len(messages)))
        if len(self.calls) <= self.times:
            if self.error:
                raise self.error
            raise ProviderError(self.message, status=self.status)
        yield TextDelta("done")
        yield Done("stop")

    async def models(self):
        return ["m"]


def loaded(runner):
    runner.session.messages = history([20_000] * 9)
    runner.config.set("model_context_limits", {"test-model": 1_000_000})


async def test_a_request_refused_as_too_large_is_compacted_and_retried(workdir):
    provider = Rejects()
    runner = build(workdir, provider)
    loaded(runner)
    before = len(str(runner.session.messages))
    events = await drive(runner)
    assert any(isinstance(e, Notice) and "too large" in e.text for e in events)
    assert "".join(e.text for e in events if hasattr(e, "text") and e.__class__.__name__ == "Answer") == "done"
    assert len(str(runner.session.messages)) < before / 2, "the history was made smaller"
    assert any(call for call in provider.calls[1:]), "and the request was sent again"
    assert cw.learned("test", "test-model") == 5000, "the limit the error named is remembered"
    assert runner.context_window().source in ("config", "learned")


async def test_without_a_named_limit_nothing_is_learned_but_the_request_still_recovers(workdir):
    provider = Rejects(message="request too large for this model")
    runner = build(workdir, provider)
    loaded(runner)
    events = await drive(runner)
    assert cw.learned("test", "test-model") == 0
    assert any(e.__class__.__name__ == "Answer" for e in events)


async def test_recovery_is_tried_twice_and_then_the_error_is_reported(workdir):
    provider = Rejects(times=99)
    runner = build(workdir, provider)
    loaded(runner)
    events = await drive(runner)
    failed = [e for e in events if e.__class__.__name__ == "Failed"]
    assert failed and "maximum context length" in failed[0].text
    assert sum(1 for e in events if isinstance(e, Notice) and "too large" in e.text) == 2


@pytest.mark.parametrize("error", [
    RateLimitError("rate limited: request too large for tokens per minute"),
    ProviderError("request too large for gpt-5 on tokens per min (TPM): Limit 30000", status=429),
    ProviderError("maximum context length is 5000 tokens", status=500),
])
async def test_rate_limits_and_server_errors_are_not_mistaken_for_overflow(workdir, error):
    provider = Rejects(times=99, error=error)
    runner = build(workdir, provider, retry_attempts=1)
    loaded(runner)
    events = await drive(runner)
    assert not any(isinstance(e, Notice) and "too large" in e.text for e in events)
    assert cw.learned("test", "test-model") == 0


async def test_clearing_old_outputs_can_make_room_without_summarising(workdir):
    class Counting(Provider):
        supports_tools = True
        protocol = "test"

        def __init__(self):
            super().__init__(None, "http://x")
            self.prompts = []

        async def stream(self, messages, model, *, system="", tools=None, max_tokens=8192):
            self.prompts.append(system)
            yield TextDelta("ok")
            yield Done("stop")

    provider = Counting()
    runner = build(workdir, provider)
    runner.session.messages = history([30_000] * 12)
    runner.config.set("model_context_limits", {"test-model": 100_000})
    events = await drive(runner)
    notes = [e.text for e in events if isinstance(e, Notice)]
    assert any("cleared" in text and "old tool output" in text for text in notes)
    assert len(provider.prompts) == 1, "no second model call was spent summarising"
    assert any(m.get("microcompacted") for m in runner.session.messages)


async def test_an_unknown_window_is_announced_once_when_it_matters(workdir):
    class Quiet(Provider):
        supports_tools = True
        protocol = "test"

        def __init__(self):
            super().__init__(None, "http://x")

        async def stream(self, messages, model, *, system="", tools=None, max_tokens=8192):
            yield TextDelta("ok")
            yield Done("stop")

    runner = build(workdir, Quiet(), context_warning=20_000)
    runner.session.messages = history([20_000] * 3)
    first = [e.text for e in await drive(runner) if isinstance(e, Notice)]
    second = [e.text for e in await drive(runner, "again") if isinstance(e, Notice)]
    assert sum("is unknown" in t and "128,000" in t for t in first) == 1
    assert not any("is unknown" in t for t in second)


async def test_a_known_window_is_not_announced(workdir):
    runner = build(workdir, Rejects(times=0), context_warning=3000)
    runner.config.set("model_context_limits", {"test-model": 300_000})
    runner.session.messages = history([20_000] * 3)
    notes = [e.text for e in await drive(runner) if isinstance(e, Notice)]
    assert not any("is unknown" in t for t in notes)
