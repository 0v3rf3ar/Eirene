"""OpenAI chat-completions protocol."""

from __future__ import annotations

import json
import re
from typing import Any, AsyncIterator
from urllib.parse import urlparse

import httpx

from .history import provider_history

from ..core.errors import ProviderError
from .base import (Done, Provider, TextDelta, ThinkingDelta, ToolCall, Usage,
                   loads_arguments, parse_json, raise_for_status, sse_lines,
                   wrap_transport_error, response_json, as_dict, as_list, to_int)


# OpenAI models with Priority processing, which OpenAI now calls Fast mode.
_OPENAI_FAST = re.compile(r"^(gpt-(4\.1|4o|5|6)|o3|o4-mini)(\b|[-.])")


class OpenAICompatible(Provider):
    """Works for OpenAI, Groq, DeepSeek, Kimi, Perplexity and clones."""

    protocol = "openai"

    def __init__(self, api_key, base_url, *, name="openai", supports_tools=True,
                 static_models=(), timeout=300.0, extra_headers=None):
        super().__init__(api_key, base_url, timeout=timeout)
        self.name = name
        self.supports_tools = supports_tools
        self.static_models = list(static_models)
        self.extra_headers = dict(extra_headers or {})
        self._catalog: dict[str, dict] = {}

    @property
    def host(self) -> str:
        return urlparse(self.base_url).netloc or self.base_url

    def headers(self) -> dict[str, str]:
        head = {"Content-Type": "application/json"}
        if self.api_key:
            head["Authorization"] = f"Bearer {self.api_key}"
        head.update(self.extra_headers)
        return head

    def fast_supported(self, model: str) -> bool:
        # Only OpenAI's own API; other OpenAI-shaped hosts reject the field.
        return ((self.name == "chatgpt" or self.host == "api.openai.com")
                and bool(_OPENAI_FAST.match((model or "").lower())))

    def _body(self, messages, model, system, tools, max_tokens) -> dict[str, Any]:
        deepseek = (self.name == "deepseek" or self.host == "api.deepseek.com"
                    or "deepseek" in model.lower())
        payload: dict[str, Any] = {
            "model": model,
            "messages": to_openai_messages(
                provider_history(messages, supports_tools=self.supports_tools), system,
                include_reasoning=self.name in {"deepseek", "kimi", "omniroute", "custom-openai", "llamacpp"},
                require_reasoning=deepseek),
            "stream": True,
            "max_tokens": max_tokens,
        }
        if self.name in {"groq", "chatgpt"} or self.host == "api.openai.com":
            payload["max_completion_tokens"] = payload.pop("max_tokens")
            payload["stream_options"] = {"include_usage": True}
        if self.name == "omniroute":
            payload["stream_options"] = {"include_usage": True}
        if self.fast_active(model):
            # "priority" is accepted by every model with the tier; "fast" only
            # by the newest. Fast and standard share one rate limit.
            payload["service_tier"] = "priority"
        if tools and self.supports_tools:
            payload["tools"] = [{"type": "function", "function": spec} for spec in tools]
            payload["tool_choice"] = "auto"
        if self.host.endswith("openai.com") or self.host.endswith("deepseek.com"):
            payload["stream_options"] = {"include_usage": True}
        return payload

    async def stream(self, messages, model, *, system="", tools=None,
                     max_tokens=8192) -> AsyncIterator:
        from .preflight import validate_history
        validate_history(messages)
        payload = self._body(messages, model, system, tools, max_tokens)
        url = f"{self.base_url}/chat/completions"
        pending: dict[int, dict[str, Any]] = {}
        reasoning = ""
        saw_reasoning = False
        completed = False
        strict = getattr(self, "require_finish_reason", False)
        finish = "" if strict else "stop"
        try:
            async with self._client() as client:
                async with client.stream("POST", url, json=payload,
                                         headers=self.headers()) as response:
                    if response.status_code >= 400:
                        await response.aread()
                        raise_for_status(response, self.host, model)
                    async for _, data in sse_lines(response):
                        if data == "[DONE]":
                            completed = not strict or bool(finish)
                            break
                        chunk = parse_json(data)
                        if not isinstance(chunk, dict):
                            continue
                        if chunk.get("error"):
                            raise ProviderError(str(chunk["error"])[:200])
                        choices = as_list(chunk.get("choices"))
                        delta = as_dict(as_dict(choices[0]).get("delta")) if choices else {}
                        if isinstance(delta.get("reasoning_content"), str):
                            saw_reasoning = True
                            reasoning += delta["reasoning_content"]
                        observe = getattr(self, "observe_chunk", None)
                        if observe is not None:
                            observe(model, chunk)
                        for event in _consume(chunk, pending):
                            yield event
                        reason = _finish_reason(chunk)
                        if reason:
                            finish = reason
                            completed = True
        except httpx.HTTPError as exc:
            raise wrap_transport_error(exc, self.host) from exc

        if not completed:
            raise ProviderError("model response ended before completion; no tools were executed", retryable=True)
        if strict and finish not in {"stop", "length", "tool_calls", "content_filter", "insufficient_system_resource", "aborted"}:
            raise ProviderError(f"{self.host} returned an unknown finish reason {finish!r}; no tools were executed")
        if finish in {"insufficient_system_resource", "aborted"}:
            raise ProviderError(f"{self.host} interrupted generation ({finish}); no tools were executed",
                                retryable=True)
        if finish == "content_filter":
            raise ProviderError(f"{self.host} stopped generation because of its content filter; no tools were executed")
        if strict and finish == "tool_calls" and not pending:
            raise ProviderError(f"{self.host} finished with tool_calls but returned no calls; no tools were executed", retryable=True)
        # A truncated argument string is not an executable tool request.
        for call in ([] if finish in {"length", "content_filter"} else _flush(pending, strict=strict)):
            yield call
        yield Done("tool_use" if pending and finish not in {"length", "content_filter"} else finish,
                   reasoning_content=reasoning if saw_reasoning else None)

    async def models(self) -> list[str]:
        if not self.static_models or self.api_key:
            try:
                async with self._client() as client:
                    response = await client.get(f"{self.base_url}/models",
                                                headers=self.headers())
                    if response.status_code < 400:
                        body = response_json(response)
                        names = _model_names(body)
                        if names:
                            self._catalog = {item["id"]: item for item in body.get("data") or []
                                             if isinstance(item, dict) and isinstance(item.get("id"), str)}
                            return names
                    elif response.status_code in (401, 403):
                        raise_for_status(response, self.host)
            except httpx.HTTPError as exc:
                if not self.static_models:
                    raise wrap_transport_error(exc, self.host) from exc
            except (json.JSONDecodeError, ValueError):
                pass
        if self.static_models:
            return list(self.static_models)
        raise ProviderError(f"{self.host} did not return a model list")


def _model_names(body: Any) -> list[str]:
    if not isinstance(body, dict):
        return []
    items = body.get("data") or body.get("models") or []
    names = []
    for item in items:
        if isinstance(item, dict):
            name = item.get("id") or item.get("name")
            if name:
                names.append(str(name))
        elif isinstance(item, str):
            names.append(item)
    return sorted(set(names))


def _finish_reason(chunk: dict) -> str:
    choices = as_list(chunk.get("choices"))
    if choices and isinstance(choices[0], dict):
        reason = choices[0].get("finish_reason")
        return reason if isinstance(reason, str) else ""
    return ""


def _consume(chunk: dict, pending: dict[int, dict]) -> list:
    events = []
    usage = chunk.get("usage")
    if isinstance(usage, dict):
        events.append(Usage(to_int(usage.get("prompt_tokens")), to_int(usage.get("completion_tokens"))))
    choices = as_list(chunk.get("choices"))
    if not choices or not isinstance(choices[0], dict):
        return events
    delta = choices[0].get("delta") or {}
    if not isinstance(delta, dict):
        return events
    thinking = delta.get("reasoning_content") or delta.get("reasoning")
    if isinstance(thinking, str) and thinking:
        events.append(ThinkingDelta(thinking))
    content = delta.get("content")
    if isinstance(content, str) and content:
        events.append(TextDelta(content))
    elif isinstance(content, list):
        for part in content:
            if isinstance(part, dict) and part.get("type") == "text":
                events.append(TextDelta(str(part.get("text", ""))))
    for call in as_list(delta.get("tool_calls")):
        if not isinstance(call, dict):
            continue
        index = to_int(call.get("index"))
        slot = pending.setdefault(index, {"id": "", "name": "", "args": ""})
        if call.get("id"):
            slot["id"] = str(call["id"])
        function = as_dict(call.get("function"))
        if function.get("name"):
            slot["name"] = str(function["name"])
        if function.get("arguments"):
            slot["args"] += str(function["arguments"])
    return events


def _flush(pending: dict[int, dict], *, strict=False) -> list[ToolCall]:
    calls = []
    seen = set()
    for index in sorted(pending):
        slot = pending[index]
        if not slot["name"] and not strict:
            continue
        if strict:
            if not slot["id"] or not slot["name"] or slot["id"] in seen:
                raise ProviderError("model returned missing or duplicate tool-call identity; no tools were executed")
            seen.add(slot["id"])
            try:
                arguments = json.loads(slot["args"])
            except (ValueError, TypeError, RecursionError) as exc:
                raise ProviderError("model returned invalid tool arguments; no tools were executed") from exc
            if not isinstance(arguments, dict):
                raise ProviderError("model returned non-object tool arguments; no tools were executed")
        else:
            arguments = loads_arguments(slot["args"])
        calls.append(ToolCall(slot["id"] or f"call_{index}", slot["name"],
                              arguments))
    return calls


def to_openai_messages(messages: list[dict], system: str, *, include_reasoning=False,
                       require_reasoning=False) -> list[dict]:
    """Convert internal history to the OpenAI shape."""
    out: list[dict] = []
    if system:
        out.append({"role": "system", "content": system})
    for message in provider_history(messages):
        role = message.get("role")
        if role == "user":
            content = message.get("content", "")
            attachments = message.get("attachments") or []
            if attachments:
                content = ([{"type": "text", "text": content}] +
                           [{"type": "image_url", "image_url": {"url":
                             f"data:{item.get('mime_type')};base64,{item.get('data')}"}}
                            for item in attachments])
            out.append({"role": "user", "content": content})
        elif role == "system":
            out.append({"role": "system", "content": message.get("content", "")})
        elif role == "assistant":
            entry: dict[str, Any] = {"role": "assistant",
                                     "content": message.get("content") or ""}
            if require_reasoning:
                # DeepSeek thinking mode requires this field on every assistant
                # turn, including host-generated calls and resumed old history.
                # Preserve model reasoning; host messages have none to replay.
                entry["reasoning_content"] = message.get("reasoning_content") or ""
            elif include_reasoning and message.get("reasoning_content") is not None:
                entry["reasoning_content"] = message["reasoning_content"]
            calls = message.get("tool_calls") or []
            if calls:
                entry["tool_calls"] = [
                    {"id": call["id"], "type": "function",
                     "function": {"name": call["name"],
                                  "arguments": json.dumps(call.get("arguments") or {})}}
                    for call in calls]
                if not entry["content"]:
                    entry["content"] = None
            out.append(entry)
        elif role == "tool":
            out.append({"role": "tool", "tool_call_id": message.get("tool_call_id", ""),
                        "content": message.get("content", "")})
    return out
