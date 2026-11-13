"""Ollama native protocol."""

from __future__ import annotations

import json
from typing import Any, AsyncIterator
from urllib.parse import urlparse

import httpx

from .history import provider_history

from ..core.errors import ProviderError
from .base import (Done, Provider, TextDelta, ThinkingDelta, ToolCall, Usage,
                   parse_json, raise_for_status, wrap_transport_error, response_json, as_dict, as_list, to_int)
from . import local_speed
from .local_profile import LocalProfile, Measured

DEFAULT_BASE = "https://ollama.com"


class Ollama(Measured, Provider):
    """Ollama's native protocol over HTTP."""

    name = "ollama"
    protocol = "ollama"

    def __init__(self, api_key=None, base_url=DEFAULT_BASE, *, name="ollama",
                 static_models=None, timeout=600.0, think: bool | None = None,
                 local_tier: str = ""):
        super().__init__(api_key, base_url or DEFAULT_BASE, timeout=timeout)
        self.name = name
        self.static_models = list(static_models or [])
        self.think = think
        self.profile = LocalProfile.detect().tuned(forced=local_tier) if name == "ollama-local" else None
        self._model_details: dict[str, dict] = {}
        self._limit = 0

    async def prepare_context(self, model: str) -> int:
        """Resolve the local budget before the agent builds a request."""
        if self.profile is None:
            return 0
        details = await self._details(model)
        self.profile = self.profile.with_model(model, details, local_speed.load(self.name, model))
        advertised = details.get("context_length", 0)
        # A limit the user set for this model is the window to ask for, up to what the model has.
        wanted = self._limit or self.profile.context_tokens
        return min(wanted, advertised) if advertised else wanted

    def set_context_limits(self, limit: int, warning: int = 0) -> None:
        """The agent passes the user's configured limit for the active model."""
        self._limit = max(0, int(limit or 0))

    @property
    def host(self) -> str:
        return urlparse(self.base_url).netloc or self.base_url

    def headers(self) -> dict[str, str]:
        head = {"Content-Type": "application/json"}
        if self.api_key:
            head["Authorization"] = f"Bearer {self.api_key}"
        return head

    async def stream(self, messages, model, *, system="", tools=None,
                     max_tokens=8192) -> AsyncIterator:
        if self.profile is not None:
            context = await self.prepare_context(model)
            if tools is not None:
                system = self.profile.system(system)
            tools = self.profile.tools(tools)
            max_tokens = min(max_tokens, self.profile.max_tokens)
        from .preflight import validate_history
        validate_history(messages)
        payload: dict[str, Any] = {
            "model": model,
            "messages": to_ollama_messages(messages, system),
            "stream": True,
            "options": {"num_predict": max_tokens},
        }
        if self.profile is not None:
            payload["options"]["num_ctx"] = context
        if self.think is not None:
            payload["think"] = self.think
        if tools:
            payload["tools"] = [{"type": "function", "function": spec} for spec in tools]
        calls: list[ToolCall] = []
        reasoning = ""
        saw_reasoning = False
        finish = "stop"
        completed = False
        try:
            async with self._client() as client:
                async with client.stream("POST", f"{self.base_url}/api/chat",
                                         json=payload, headers=self.headers()) as response:
                    if response.status_code >= 400:
                        await response.aread()
                        raise_for_status(response, self.host, model)
                    async for line in response.aiter_lines():
                        line = line.strip()
                        if not line:
                            continue
                        chunk = parse_json(line)
                        if not isinstance(chunk, dict):
                            continue
                        if chunk.get("error"):
                            raise ProviderError(str(chunk["error"])[:200])
                        thinking = as_dict(chunk.get("message")).get("thinking")
                        if isinstance(thinking, str):
                            saw_reasoning = True
                            reasoning += thinking
                        for event in _consume(chunk, calls):
                            yield event
                        if chunk.get("done"):
                            if self.profile is not None:
                                self.observe_speed(
                                    model,
                                    prefill_tokens=_evaluated_tokens(chunk),
                                    prefill_seconds=_seconds(chunk.get("prompt_eval_duration")),
                                    decode_tokens=to_int(chunk.get("eval_count")),
                                    decode_seconds=_seconds(chunk.get("eval_duration")))
                            completed = True
                            reason = chunk.get("done_reason")
                            finish = reason if isinstance(reason, str) and reason else "stop"
                            break
        except httpx.HTTPError as exc:
            raise wrap_transport_error(exc, self.host) from exc

        if not completed:
            raise ProviderError("model response ended before completion; no tools were executed", retryable=True)
        for call in calls:
            yield call
        yield Done("tool_use" if calls and finish != "length" else finish,
                   reasoning_content=reasoning if saw_reasoning else None)

    async def _details(self, model: str) -> dict:
        """Fetch local model size once; model-name parsing remains the fallback."""
        if model in self._model_details:
            return self._model_details[model]
        details: dict = {}
        try:
            async with self._client() as client:
                response = await client.post(f"{self.base_url}/api/show",
                                             json={"model": model},
                                             headers=self.headers(), timeout=10)
                if response.status_code < 400:
                    body = response_json(response)
                    if isinstance(body, dict) and isinstance(body.get("details"), dict):
                        details = dict(body["details"])
                        lengths = [value for key, value in (body.get("model_info") or {}).items()
                                   if key.endswith(".context_length") and isinstance(value, int) and value > 0]
                        if lengths:
                            details["context_length"] = min(lengths)
        except (httpx.HTTPError, json.JSONDecodeError, ValueError):
            pass
        self._model_details[model] = details
        return details

    async def models(self) -> list[str]:
        try:
            async with self._client() as client:
                response = await client.get(f"{self.base_url}/api/tags",
                                            headers=self.headers())
                raise_for_status(response, self.host)
                body = response_json(response)
        except httpx.HTTPError as exc:
            raise wrap_transport_error(exc, self.host) from exc
        except (json.JSONDecodeError, ValueError) as exc:
            raise ProviderError(f"{self.host} returned invalid JSON") from exc
        names = [str(item.get("name")) for item in as_list(as_dict(body).get("models"))
                 if isinstance(item, dict) and item.get("name")]
        if not names:
            if self.static_models:
                return list(self.static_models)
            raise ProviderError(f"{self.host} lists no models")
        return sorted(names)

    async def validate(self, model: str = "") -> str:
        try:
            names = await self.models()
        except ProviderError as exc:
            if exc.status != 404 or not self.static_models:
                raise
            names = self.static_models
        return f"{len(names)} models"


def _consume(chunk: dict, calls: list[ToolCall]) -> list:
    events = []
    message = as_dict(chunk.get("message"))
    if message:
        thinking = message.get("thinking")
        if isinstance(thinking, str) and thinking:
            events.append(ThinkingDelta(thinking))
        content = message.get("content")
        if isinstance(content, str) and content:
            events.append(TextDelta(content))
        for call in as_list(message.get("tool_calls")):
            function = as_dict(as_dict(call).get("function"))
            name = function.get("name")
            if not name or not isinstance(name, str):
                continue
            args = function.get("arguments")
            if isinstance(args, str):
                args = parse_json(args) or {}
            calls.append(ToolCall(f"call_{len(calls)}", str(name),
                                  args if isinstance(args, dict) else {}))
    if chunk.get("done"):
        events.append(Usage(to_int(chunk.get("prompt_eval_count")), to_int(chunk.get("eval_count"))))
    return events


def _evaluated_tokens(chunk: dict) -> int:
    """Prompt tokens the server actually read. Its count includes tokens served from the
    cache, which take no time, so only the rest say how fast the machine is."""
    return max(0, to_int(chunk.get("prompt_eval_count")) - to_int(chunk.get("prompt_eval_cached_count")))


def _seconds(nanoseconds) -> float:
    """Nanoseconds as seconds; anything that is not a sane number counts as no measurement."""
    try:
        return max(0.0, float(nanoseconds or 0) / 1e9)
    except (TypeError, ValueError, OverflowError):
        return 0.0


def to_ollama_messages(messages: list[dict], system: str) -> list[dict]:
    """Convert internal history to Ollama messages."""
    out: list[dict] = []
    if system:
        out.append({"role": "system", "content": system})
    for message in provider_history(messages):
        role = message.get("role")
        if role in ("user", "system"):
            entry = {"role": role, "content": message.get("content", "")}
            if message.get("attachments"):
                entry["images"] = [item["data"] for item in message["attachments"]]
            out.append(entry)
        elif role == "assistant":
            entry: dict[str, Any] = {"role": "assistant",
                                     "content": message.get("content") or ""}
            if message.get("reasoning_content") is not None:
                entry["thinking"] = message["reasoning_content"]
            calls = message.get("tool_calls") or []
            if calls:
                entry["tool_calls"] = [
                    {"function": {"name": call["name"],
                                  "arguments": call.get("arguments") or {}}}
                    for call in calls]
            out.append(entry)
        elif role == "tool":
            out.append({"role": "tool", "content": message.get("content", ""),
                        "tool_name": message.get("name", "")})
    return out
