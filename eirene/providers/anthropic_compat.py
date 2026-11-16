"""Anthropic messages protocol."""

from __future__ import annotations

import copy
import json
from typing import Any, AsyncIterator

import httpx

from .history import provider_history

from ..core.errors import ProviderError
from .base import (ANTHROPIC_FAST_BETA, Done, Provider, TextDelta, ThinkingDelta,
                   ToolCall, Usage, _retry_after, anthropic_fast_model,
                   loads_arguments, parse_json, raise_for_status, sse_lines,
                   wrap_transport_error, response_json, as_dict, as_list, to_int)

API_VERSION = "2023-06-01"


class AnthropicCompatible(Provider):
    """Works for Claude and Anthropic-shaped clones."""

    protocol = "anthropic"

    def __init__(self, api_key, base_url, *, name="anthropic", static_models=(),
                 timeout=300.0, extra_headers=None):
        super().__init__(api_key, base_url, timeout=timeout)
        self.name = name
        self.static_models = list(static_models)
        self.extra_headers = dict(extra_headers or {})

    def headers(self) -> dict[str, str]:
        head = {"Content-Type": "application/json", "anthropic-version": API_VERSION}
        if self.api_key:
            head["x-api-key"] = self.api_key
        head.update(self.extra_headers)
        return head

    def fast_supported(self, model: str) -> bool:
        # Only Anthropic's own API has the fast tier; clones would reject it.
        return self.host == "api.anthropic.com" and bool(anthropic_fast_model(model))

    def _fast_request(self, payload: dict[str, Any], headers: dict[str, str], model: str) -> None:
        payload["speed"] = "fast"
        if anthropic_fast_model(model) != "5-5":
            # Opus 5 and 4.8 still need the research-preview header.
            beta = headers.get("anthropic-beta", "")
            headers["anthropic-beta"] = ",".join(filter(None, (beta, ANTHROPIC_FAST_BETA)))

    @staticmethod
    def _standard_request(payload: dict[str, Any], headers: dict[str, str]) -> None:
        payload.pop("speed", None)
        beta = [part for part in headers.get("anthropic-beta", "").split(",")
                if part and part != ANTHROPIC_FAST_BETA]
        if beta:
            headers["anthropic-beta"] = ",".join(beta)
        else:
            headers.pop("anthropic-beta", None)

    async def stream(self, messages, model, *, system="", tools=None,
                     max_tokens=8192) -> AsyncIterator:
        from .preflight import validate_history
        validate_history(messages)
        payload: dict[str, Any] = {
            "model": model,
            "messages": to_anthropic_messages(messages),
            "max_tokens": max_tokens,
            "stream": True,
        }
        from .preflight import validate_anthropic
        validate_anthropic(payload["messages"])
        if system:
            payload["system"] = system
        if tools:
            payload["tools"] = [{"name": spec["name"],
                                 "description": spec.get("description", ""),
                                 "input_schema": spec.get("parameters", {})}
                                for spec in tools]
        if self.host == "api.anthropic.com":
            # Clones may reject or ignore these fields, so only Anthropic's own API gets them.
            # The top-level field caches the growing conversation; the marker on the system
            # prompt keeps tools and instructions readable whatever happens to the messages.
            payload["cache_control"] = {"type": "ephemeral"}
            if system:
                payload["system"] = [{"type": "text", "text": system,
                                      "cache_control": {"type": "ephemeral"}}]
        headers = self.headers()
        if self.fast_active(model):
            self._fast_request(payload, headers, model)
        blocks: dict[int, dict[str, Any]] = {}
        stop = "stop"
        completed = False
        try:
            async with self._client() as client:
                while True:
                    async with client.stream("POST", f"{self.base_url}/messages",
                                             json=payload, headers=headers,
                                             extensions={"eirene_fast": "speed" in payload}) as response:
                        if response.status_code >= 400:
                            await response.aread()
                            if "speed" in payload and response.status_code in (429, 529):
                                # Fast capacity is separate: carry on at standard
                                # speed and try fast again after the cooldown.
                                self.cool_fast(_retry_after(response))
                                self._standard_request(payload, headers)
                                continue
                            raise_for_status(response, self.host, model)
                        async for name, data in sse_lines(response):
                            chunk = parse_json(data)
                            if not isinstance(chunk, dict):
                                continue
                            kind = chunk.get("type") if isinstance(chunk.get("type"), str) else name
                            if kind == "error":
                                detail = chunk.get("error")
                                raise ProviderError(str(as_dict(detail).get("message") or detail)[:200])
                            for event in _consume(kind, chunk, blocks):
                                yield event
                            if kind == "message_delta":
                                reason = as_dict(chunk.get("delta")).get("stop_reason")
                                stop = reason if isinstance(reason, str) and reason else stop
                            elif kind == "message_stop":
                                completed = True
                                break
                    break
        except httpx.HTTPError as exc:
            raise wrap_transport_error(exc, self.host) from exc

        if not completed:
            raise ProviderError("model response ended before completion; no tools were executed", retryable=True)
        calls = _flush(blocks)
        for call in calls:
            yield call
        content = []
        for index in sorted(blocks):
            slot = blocks[index]
            block = copy.deepcopy(slot["block"])
            if block.get("type") == "tool_use" and slot.get("json"):
                block["input"] = loads_arguments(slot["json"])
            content.append(block)
        yield Done("tool_use" if calls and stop != "max_tokens" else stop,
                   anthropic_blocks=content or None)

    async def models(self) -> list[str]:
        try:
            async with self._client() as client:
                names, seen = [], set()
                params = {"limit": 100}
                while True:
                    response = await client.get(f"{self.base_url}/models",
                                                headers=self.headers(), params=params)
                    if response.status_code in (401, 403):
                        raise_for_status(response, self.host)
                    if response.status_code >= 400:
                        break
                    body = as_dict(response_json(response))
                    listed = [item for item in as_list(body.get("data")) if isinstance(item, dict) and item.get("id")]
                    names.extend(str(item["id"]) for item in listed)
                    # Each entry states max_input_tokens, the model's real context window.
                    self._catalog.update({str(item["id"]): item for item in listed})
                    token = body.get("last_id") if body.get("has_more") else None
                    token = token if isinstance(token, str) else None
                    if not token or token in seen:
                        break
                    seen.add(token)
                    params["after_id"] = token
                if names:
                    return sorted(set(names), reverse=True)
        except httpx.HTTPError as exc:
            if not self.static_models:
                raise wrap_transport_error(exc, self.host) from exc
        except (json.JSONDecodeError, ValueError):
            pass
        if self.static_models:
            return list(self.static_models)
        raise ProviderError(f"{self.host} did not return a model list")


def _usage(usage: dict) -> Usage:
    # input_tokens excludes cached input, but Eirene's totals and limits count all of it.
    usage = as_dict(usage)
    total = sum(to_int(usage.get(field)) for field in
                ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"))
    return Usage(total, to_int(usage.get("output_tokens")), to_int(usage.get("cache_read_input_tokens")))


def _consume(kind: str, chunk: dict, blocks: dict[int, dict]) -> list:
    events: list = []
    if kind == "message_start":
        events.append(_usage(as_dict(as_dict(chunk.get("message")).get("usage"))))
    elif kind == "content_block_start":
        index = to_int(chunk.get("index"))
        block = as_dict(chunk.get("content_block"))
        blocks[index] = {"type": block.get("type", "text"), "id": block.get("id", ""),
                         "name": block.get("name", ""), "json": "", "block": copy.deepcopy(block)}
        if block.get("type") == "text" and isinstance(block.get("text"), str) and block["text"]:
            events.append(TextDelta(block["text"]))
    elif kind == "content_block_delta":
        index = to_int(chunk.get("index"))
        delta = as_dict(chunk.get("delta"))
        dtype = delta.get("type") if isinstance(delta.get("type"), str) else ""
        slot = blocks.get(index)
        field = {"text_delta": "text", "thinking_delta": "thinking", "signature_delta": "signature"}.get(dtype)
        if slot and field:
            block = slot["block"]
            earlier = block.get(field)
            block[field] = (earlier if isinstance(earlier, str) else "") + str(delta.get(field, ""))
        if dtype == "text_delta":
            events.append(TextDelta(str(delta.get("text", ""))))
        elif dtype == "thinking_delta":
            events.append(ThinkingDelta(str(delta.get("thinking", ""))))
        elif dtype == "input_json_delta":
            slot = blocks.setdefault(index, {"type": "tool_use", "id": "",
                                             "name": "", "json": "", "block": {"type": "tool_use"}})
            slot["json"] += str(delta.get("partial_json", ""))
    elif kind == "message_delta":
        usage = as_dict(chunk.get("usage"))
        if usage:
            events.append(_usage(usage))
    return events


def _flush(blocks: dict[int, dict]) -> list[ToolCall]:
    calls = []
    for index in sorted(blocks):
        slot = blocks[index]
        if slot.get("type") != "tool_use" or not slot.get("name"):
            continue
        calls.append(ToolCall(str(slot.get("id") or f"call_{index}"), str(slot["name"]),
                              loads_arguments(slot["json"]) if slot.get("json") else
                              as_dict(as_dict(slot.get("block")).get("input"))))
    return calls


def to_anthropic_messages(messages: list[dict]) -> list[dict]:
    """Convert internal history to Anthropic blocks."""
    out: list[dict] = []
    for message in provider_history(messages):
        role = message.get("role")
        if role in ("user", "system"):
            blocks = [{"type": "text", "text": message.get("content", "")}]
            for item in message.get("attachments") or []:
                blocks.append({"type": "image", "source": {"type": "base64",
                              "media_type": item.get("mime_type"),
                              "data": item.get("data")}})
            _append(out, "user", blocks)
        elif role == "assistant":
            if message.get("anthropic_blocks"):
                out.append({"role": "assistant", "content": copy.deepcopy(message["anthropic_blocks"])})
                continue
            content: list[dict] = []
            text = message.get("content") or ""
            if text:
                content.append({"type": "text", "text": text})
            for call in message.get("tool_calls") or []:
                content.append({"type": "tool_use", "id": call["id"],
                                "name": call["name"], "input": call.get("arguments") or {}})
            if content:
                out.append({"role": "assistant", "content": content})
        elif role == "tool":
            _append(out, "user", [{"type": "tool_result",
                                   "tool_use_id": message.get("tool_call_id", ""),
                                   "content": message.get("content", "") or "(no output)",
                                   "is_error": bool(message.get("is_error"))}])
    return out


def _append(out: list[dict], role: str, blocks: list[dict]) -> None:
    """Merge into the previous same-role message."""
    if out and out[-1]["role"] == role and isinstance(out[-1]["content"], list):
        out[-1]["content"].extend(blocks)
    else:
        out.append({"role": role, "content": blocks})
