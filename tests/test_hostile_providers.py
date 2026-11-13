"""A broken or hostile API server must only ever produce a clean Eirene error.

Each provider reads bytes someone else controls. A throwaway local server answers with
garbage in every shape that tends to escape a parser: bad JSON, wrong types, absurd
nesting, invalid UTF-8, a never-ending stream, lies about its length. The provider may
fail, but only with an EireneError the interface knows how to show.
"""

from __future__ import annotations

import asyncio
import json

import pytest

from eirene.core.errors import EireneError
from eirene.providers.anthropic_compat import AnthropicCompatible
from eirene.providers.base import Done, TextDelta, ThinkingDelta, ToolCall, Usage
from eirene.providers.deepseek import DeepSeek
from eirene.providers.gemini import Gemini
from eirene.providers.llamacpp import LlamaCpp
from eirene.providers.ollama import Ollama
from eirene.providers.openai_compat import OpenAICompatible

pytestmark = pytest.mark.asyncio

NEST = "[" * 200000 + "]" * 200000
SSE = "text/event-stream"
NDJSON = "application/x-ndjson"


def sse(*items) -> bytes:
    return "".join(f"data: {item if isinstance(item, str) else json.dumps(item)}\n\n"
                   for item in items).encode("utf-8", "surrogatepass")


def lines(*items) -> bytes:
    return "".join((item if isinstance(item, str) else json.dumps(item)) + "\n"
                   for item in items).encode("utf-8", "surrogatepass")


def bodies(kind: str) -> dict[str, tuple[int, str, bytes]]:
    """name -> (status, content type, body)"""
    stream = SSE if kind != "ollama" else NDJSON
    wrap = sse if kind != "ollama" else lines
    garbage = {
        "not-json": wrap("{not json", "}{", "\x00\x01", "null", "[]", "true", "12", '"text"'),
        "deep-nesting": wrap(NEST),
        "wrong-types": wrap({"choices": "x"}, {"choices": [None, 3, "a", []]}, {"choices": [{"delta": []}]},
                            {"choices": [{"delta": {"content": 5, "tool_calls": "x"}}]},
                            {"choices": [{"delta": {"tool_calls": [None, 7, {"index": "a", "function": []}]}}]},
                            {"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"name": 1, "arguments": 2}}]}}]},
                            {"usage": "lots"}, {"usage": {"prompt_tokens": "x", "completion_tokens": None}},
                            {"candidates": "x"}, {"candidates": [None, 3, {"content": []}]},
                            {"candidates": [{"content": {"parts": "x"}}]},
                            {"candidates": [{"content": {"parts": [None, 3, {"text": 4}, {"functionCall": []}]}}]},
                            {"type": "content_block_delta", "delta": "x"}, {"type": "content_block_start", "content_block": 5},
                            {"type": "content_block_delta", "index": "a", "delta": {"type": "input_json_delta", "partial_json": 3}},
                            {"type": "message_delta", "usage": []}, {"type": "error", "error": "x"},
                            {"type": 5}, {"message": {"content": 5, "tool_calls": [3]}, "done": True},
                            {"message": "x"}, {"message": {"tool_calls": [{"function": {"arguments": []}}]}},
                            {"eval_count": "x", "prompt_eval_count": [], "done": True}),
        "huge-numbers": wrap({"usage": {"prompt_tokens": 10 ** 400, "completion_tokens": -1}},
                             {"eval_count": 10 ** 400, "done": True}, {"usage": {"prompt_tokens": 1e999}}),
        "bad-utf8": b"data: \xff\xfe\xfd {\"choices\":[{\"delta\":{\"content\":\"\xc3\x28\"}}]}\n\n" * 3,
        "surrogates": wrap({"choices": [{"delta": {"content": "\ud800 \udfff"}}]}, '{"x":"\\ud800"}',
                           {"message": {"content": "\\ud800"}, "done": True}),
        "tool-garbage": wrap({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "a", "function": {
            "name": "read_file", "arguments": "{\"path\": "}}]}, "finish_reason": "tool_calls"}]}),
        "no-end": wrap({"choices": [{"delta": {"content": "hi"}}]}),
        "done-repeated": wrap(*(["[DONE]"] * 50)),
        "html": b"<html><script>alert(1)</script></html>",
        "empty": b"",
        "giant-line": b"data: " + b"x" * 5_000_000 + b"\n\n",
        "escape-codes": wrap({"choices": [{"delta": {"content": "\x1b[2J\x1b]52;c;AAAA\x07"}}]}),
    }
    return {name: (200, stream if name != "html" else "text/html", body) for name, body in garbage.items()} | {
        "http-500-html": (500, "text/html", b"<html>boom</html>"),
        "http-401-json": (401, "application/json", b'{"error": {"message": "\\u202e bad key"}}'),
        "http-429-weird": (429, "application/json", b'{"error": [1,2,3]}'),
        "http-400-deep": (400, "application/json", NEST.encode()),
        "http-200-json-not-stream": (200, "application/json", b'{"choices":[{"message":{"content":"x"}}]}'),
    }


class Hostile:
    """A local server that answers every request with a prepared response."""

    def __init__(self, status: int, content_type: str, body: bytes, *, lie: bool = False):
        self.status, self.content_type, self.body, self.lie = status, content_type, body, lie
        self.server = None
        self.port = 0

    async def __aenter__(self):
        self.server = await asyncio.start_server(self._serve, "127.0.0.1", 0)
        self.port = self.server.sockets[0].getsockname()[1]
        return self

    async def __aexit__(self, *exc):
        self.server.close()
        await self.server.wait_closed()

    async def _serve(self, reader, writer):
        try:
            head = await reader.readuntil(b"\r\n\r\n")
            length = 0
            for line in head.split(b"\r\n"):
                if line.lower().startswith(b"content-length:"):
                    length = int(line.split(b":")[1])
            if length:
                await reader.readexactly(length)
            claimed = len(self.body) + (1000 if self.lie else 0)
            writer.write((f"HTTP/1.1 {self.status} X\r\nContent-Type: {self.content_type}\r\n"
                          f"Content-Length: {claimed}\r\nConnection: close\r\n\r\n").encode() + self.body)
            await writer.drain()
        except (ConnectionError, asyncio.IncompleteReadError, asyncio.LimitOverrunError):
            pass
        finally:
            writer.close()


PROVIDERS = {
    "openai": lambda url: OpenAICompatible("k" * 12, url, name="custom-openai", timeout=5),
    "deepseek": lambda url: DeepSeek("k" * 12, url, name="deepseek", timeout=5),
    "anthropic": lambda url: AnthropicCompatible("k" * 12, url, name="anthropic", timeout=5),
    "gemini": lambda url: Gemini("k" * 12, url, timeout=5),
    "ollama": lambda url: Ollama("k" * 12, url, name="ollama", timeout=5),
    "llamacpp": lambda url: LlamaCpp("k" * 12, url, timeout=5),
}
MESSAGES = [{"role": "user", "content": "hi"}]
TOOLS = [{"name": "read_file", "description": "r", "input_schema": {"type": "object", "properties": {}}}]
CASES = [(provider, name) for provider in PROVIDERS for name in bodies(provider if provider == "ollama" else "sse")]


@pytest.mark.parametrize("provider,name", CASES)
async def test_a_hostile_server_only_ever_produces_clean_errors(provider, name):
    status, kind, body = bodies(provider if provider == "ollama" else "sse")[name]
    async with Hostile(status, kind, body, lie=name == "empty") as server:
        engine = PROVIDERS[provider](f"http://127.0.0.1:{server.port}")
        events = []
        try:
            async def drain():
                async for event in engine.stream(MESSAGES, "m", system="s", tools=TOOLS, max_tokens=64):
                    events.append(event)
            await asyncio.wait_for(drain(), 20)
        except EireneError:
            pass                       # a clean, displayable failure
        for event in events:
            assert isinstance(event, (TextDelta, ThinkingDelta, ToolCall, Usage, Done))
            if isinstance(event, ToolCall):
                assert isinstance(event.arguments, dict) and isinstance(event.name, str)
            if isinstance(event, (TextDelta, ThinkingDelta)):
                assert isinstance(event.text, str)
            if isinstance(event, Usage):
                assert isinstance(event.input_tokens, int) and isinstance(event.output_tokens, int)


@pytest.mark.parametrize("provider", list(PROVIDERS))
async def test_model_listing_survives_a_hostile_server(provider):
    for payload in (b"{not json", NEST.encode(), b'{"data": "x"}', b'{"data": [null, 3, {"id": 5}]}',
                    b'{"models": [null, {"name": []}]}', b"[]", b"null", b'"x"'):
        async with Hostile(200, "application/json", payload) as server:
            engine = PROVIDERS[provider](f"http://127.0.0.1:{server.port}")
            try:
                found = await asyncio.wait_for(engine.models(), 20)
            except EireneError:
                continue
            assert isinstance(found, list) and all(isinstance(item, str) for item in found)


# -- randomized: valid responses with fields swapped for the wrong type --------------------------

OPENAI_OK = {"choices": [{"delta": {"content": "hi", "reasoning_content": "r", "tool_calls": [
    {"index": 0, "id": "a", "function": {"name": "read_file", "arguments": "{}"}}]},
    "finish_reason": "tool_calls"}], "usage": {"prompt_tokens": 1, "completion_tokens": 2},
    "timings": {"prompt_n": 300, "prompt_ms": 10, "predicted_n": 40, "predicted_ms": 10}}
ANTHROPIC_OK = [
    {"type": "message_start", "message": {"usage": {"input_tokens": 3, "cache_read_input_tokens": 1}}},
    {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": "a"}},
    {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "hi"}},
    {"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t", "name": "read_file", "input": {}}},
    {"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{}"}},
    {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "t"}},
    {"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 4}},
    {"type": "message_stop"}]
GEMINI_OK = {"candidates": [{"content": {"parts": [{"text": "x"}, {"thought": True, "text": "t"},
             {"functionCall": {"name": "read_file", "args": {"path": "a"}}}]}, "finishReason": "STOP"}],
             "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 2}}
OLLAMA_OK = {"message": {"content": "x", "thinking": "t", "tool_calls": [
    {"function": {"name": "read_file", "arguments": {"path": "a"}}}]}, "done": True, "done_reason": "stop",
    "eval_count": 40, "prompt_eval_count": 300, "eval_duration": 10, "prompt_eval_duration": 10,
    "prompt_eval_cached_count": 0}
POOL = [None, True, False, 0, -1, 7, 10 ** 400, 1.5, "", "x", "\ud800", "a" * 3000, [], [None], ["a", 1],
        {}, {"a": 1}, {"type": "text"}, [[[]]], "{}", "{bad", 3.0e300]


def _mutate(rng, node, rate):
    if rng.random() < rate:
        return rng.choice(POOL)
    if isinstance(node, dict):
        return {key: _mutate(rng, value, rate) for key, value in node.items()}
    if isinstance(node, list):
        return [_mutate(rng, value, rate) for value in node]
    return node


FUZZ = {"openai": [OPENAI_OK], "deepseek": [OPENAI_OK], "llamacpp": [OPENAI_OK], "anthropic": ANTHROPIC_OK,
        "gemini": [GEMINI_OK], "ollama": [OLLAMA_OK]}


@pytest.mark.parametrize("provider", list(PROVIDERS))
async def test_randomly_mistyped_responses_never_escape_as_raw_errors(provider):
    import os
    import random
    rng = random.Random(int(os.environ.get("EIRENE_FUZZ_SEED", 20260601)))
    wrap = lines if provider == "ollama" else sse
    kind = NDJSON if provider == "ollama" else SSE
    for round_ in range(int(os.environ.get("EIRENE_FUZZ_ROUNDS", 70))):
        chunks = [_mutate(rng, chunk, 0.18) for chunk in FUZZ[provider] for _ in range(3)]
        if provider in ("openai", "deepseek", "llamacpp"):
            chunks.append("[DONE]")
        body = wrap(*chunks)
        async with Hostile(200, kind, body) as server:
            engine = PROVIDERS[provider](f"http://127.0.0.1:{server.port}")
            try:
                async def drain():
                    return [event async for event in engine.stream(MESSAGES, "m", system="s", tools=TOOLS)]
                events = await asyncio.wait_for(drain(), 20)
            except EireneError:
                continue
            except Exception as exc:                                  # noqa: BLE001
                pytest.fail(f"round {round_}: {type(exc).__name__}: {exc}\n{body[:600]!r}")
            for event in events:
                if isinstance(event, ToolCall):
                    assert isinstance(event.arguments, dict) and isinstance(event.id, str) and isinstance(event.name, str)
                if isinstance(event, (TextDelta, ThinkingDelta)):
                    assert isinstance(event.text, str)
