"""Normalised provider interface."""

from __future__ import annotations

import json
import math
import time
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
import re
from dataclasses import dataclass, field
from contextlib import asynccontextmanager
from typing import Any, AsyncIterator
from urllib.parse import urlparse

import httpx

from ..core.errors import (AuthError, ConnectionFailed, ModelNotFound, ProviderError,
                           RateLimitError)


def transient_tls_error(detail: str) -> bool:
    """Recognize retryable TLS glitches without bypassing certificate failures."""
    detail = detail.lower()
    if any(marker in detail for marker in (
            "certificate", "unknown issuer", "unknown ca", "hostname mismatch")):
        return False
    return any(marker in detail for marker in (
        "bad record mac", "bad_record_mac", "bad decrypt", "bad_decrypt",
        "decryption failed", "decrypt_error", "unexpected eof", "unexpected_eof",
        "tls handshake eof", "ssl_error_syscall", "tls alert internal error",
        "tlsv1 alert internal error", "ssl: bad_value"))


@dataclass
class TextDelta:
    text: str


@dataclass
class ThinkingDelta:
    text: str


@dataclass
class ToolCall:
    id: str
    name: str
    arguments: dict[str, Any] = field(default_factory=dict)


@dataclass
class Usage:
    input_tokens: int = 0
    output_tokens: int = 0
    # The part of input_tokens the provider read from its prompt cache, when it says.
    cached_tokens: int = 0

    def __add__(self, other: "Usage") -> "Usage":
        return Usage(self.input_tokens + other.input_tokens,
                     self.output_tokens + other.output_tokens,
                     self.cached_tokens + other.cached_tokens)

    @property
    def total(self) -> int:
        return self.input_tokens + self.output_tokens


@dataclass
class Done:
    reason: str = "stop"
    response_items: list[dict] | None = None
    gemini_parts: list[dict] | None = None
    reasoning_content: str | None = None
    anthropic_blocks: list[dict] | None = None


Event = TextDelta | ThinkingDelta | ToolCall | Usage | Done


class Provider:
    """One API backend."""

    name = ""
    protocol = ""
    supports_tools = True
    # Fast mode: the same model on a faster, pricier serving tier. The agent
    # sets the wish from config; each provider sends it only where supported.
    fast = False
    _fast_cooldown_until = 0.0

    def __init__(self, api_key: str | None, base_url: str, *, timeout: float = 300.0):
        self.api_key = api_key
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self._catalog: dict[str, dict] = {}
        self._window_checked: set[str] = set()

    @property
    def host(self) -> str:
        return urlparse(self.base_url).netloc or self.base_url

    def context_window(self, model: str) -> int:
        """The window this provider advertises for the model, or 0 when it does not say."""
        from ..core.context_window import advertised
        return advertised((self._catalog or {}).get(model))

    async def resolve_context_window(self, model: str) -> int:
        """Like context_window, reading the provider's model list once if that is needed.

        Needed when the model is not in the catalog yet, even if context_window has a
        built-in fallback for it: the live list is the better answer.
        """
        unknown = model not in (self._catalog or {}) or not self.context_window(model)
        if unknown and model not in self._window_checked:
            try:
                await self.models()
            except AuthError:
                raise               # not marked as checked: signing in again deserves a retry
            except (ProviderError, NotImplementedError):
                pass                # a provider that cannot list its models still answers requests
            self._window_checked.add(model)
        return self.context_window(model)

    def fast_supported(self, model: str) -> bool:
        """Whether this backend offers a fast tier for the model."""
        return False

    async def check_fast(self, model: str) -> bool:
        """Like fast_supported, loading whatever catalog the answer needs."""
        return self.fast_supported(model)

    @property
    def fast_cooling(self) -> bool:
        """Fast-tier limits were hit; requests run at standard speed for now."""
        return time.monotonic() < self._fast_cooldown_until

    def fast_active(self, model: str) -> bool:
        """Send the fast tier on this request."""
        return self.fast and not self.fast_cooling and self.fast_supported(model)

    def cool_fast(self, seconds: float | None) -> None:
        """Drop to standard speed until the fast tier has capacity again."""
        wait = FAST_COOLDOWN if seconds is None else min(max(seconds, 1.0), FAST_COOLDOWN_MAX)
        self._fast_cooldown_until = time.monotonic() + wait

    def headers(self) -> dict[str, str]:
        return {"Content-Type": "application/json"}

    @asynccontextmanager
    async def _client(self):
        """Borrow the provider's persistent pool; only close it at teardown."""
        from .request_gate import gate_for
        signature = (_TRANSPORT, self.timeout, getattr(self, "trust_env", True))
        client = getattr(self, "_http_client", None)
        if client is None or client.is_closed or getattr(self, "_http_signature", None) != signature:
            if client is not None and not client.is_closed:
                await client.aclose()
            limits = httpx.Limits(max_connections=8, max_keepalive_connections=4)
            client = httpx.AsyncClient(timeout=httpx.Timeout(self.timeout, connect=20.0),
                                       limits=limits, follow_redirects=True,
                                       transport=_TRANSPORT, trust_env=signature[2])
            self._http_client, self._http_signature = client, signature
            async def observe(response):
                if response.status_code >= 400:
                    await response.aread()
                gate_for(self).observe(response)
            client.event_hooks["response"].append(observe)
        gate = gate_for(self)
        async with gate.slots:
            await gate.wait()
            yield client

    async def close(self):
        client = getattr(self, "_http_client", None)
        if client is not None:
            await client.aclose()
            self._http_client = None

    async def stream(self, messages: list[dict], model: str, *, system: str = "",
                     tools: list[dict] | None = None,
                     max_tokens: int = 8192) -> AsyncIterator[Event]:
        raise NotImplementedError
        yield                       # an async generator, like every override

    async def models(self) -> list[str]:
        raise NotImplementedError

    async def validate(self, model: str = "") -> str:
        """Cheap credential check; returns a note."""
        names = await self.models()
        return f"{len(names)} models available"


FAST_COOLDOWN = 60.0
FAST_COOLDOWN_MAX = 600.0
# Opus models with a fast tier: claude-opus-5-5, claude-opus-5, claude-opus-4-8,
# optionally dated. Claude Code also accepts the bare alias "opus".
_ANTHROPIC_FAST = re.compile(r"^(?:claude-)?opus-(5-5|5|4-8)(?:-\d{8})?$")
ANTHROPIC_FAST_BETA = "fast-mode-2026-02-01"


def anthropic_fast_model(model: str) -> str:
    """The fast-capable Opus generation ("5-5", "5", "4-8"), or empty."""
    match = _ANTHROPIC_FAST.match((model or "").strip().lower())
    return match.group(1) if match else ""


_TRANSPORT: httpx.AsyncBaseTransport | None = None


def set_transport(transport: httpx.AsyncBaseTransport | None) -> None:
    """Inject a transport, used by tests."""
    global _TRANSPORT
    _TRANSPORT = transport


def raise_for_status(response: httpx.Response, host: str, model: str = "") -> None:
    """Map an HTTP error to a typed error."""
    code = response.status_code
    if code < 400:
        return
    detail = _error_detail(response)
    if code in (401, 403):
        raise AuthError(f"API key rejected by {host}" + (f": {detail}" if detail else ""))
    if code == 404:
        if model:
            raise ModelNotFound(model)
        raise ProviderError(f"{host} returned 404" + (f": {detail}" if detail else ""),
                            status=404)
    if code == 429:
        quota = quota_exhaustion(response)
        if quota:
            raise ProviderError(f"{host}: {quota} Check your quota and billing in Google AI Studio, or switch provider with /connect.", status=429)
        try:
            error = response_json(response).get("error", {})
            error_code = error.get("code", "") if isinstance(error, dict) else ""
        except (ValueError, AttributeError):
            error_code = ""
        if error_code in {"insufficient_quota", "billing_hard_limit_reached", "organization_spend_limit_exceeded", "project_spend_limit_exceeded", "organization_usage_limit_exceeded"}:
            raise ProviderError(f"{host}: {detail or error_code}", status=code)
        retry = _retry_after(response)
        note = f"rate limited by {host}"
        if detail:
            note += f": {detail}"
        if retry is not None:
            note += f", retry in {retry:.0f}s"
        raise RateLimitError(note, retry_after=retry)
    if code >= 500 or code == 408:
        error = ProviderError(explain(code, host, detail, model), retryable=True, status=code)
        error.retry_after = _retry_after(response)
        raise error
    raise ProviderError(explain(code, host, detail, model), status=code)


DETAIL_LIMIT = 160
_ANSI = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]")
_CONTROL = re.compile(r"[\x00-\x1f\x7f\u21b5]")
_QUOTED = re.compile(r'"(?:message|error|detail|msg)"\s*:\s*"((?:[^"\\]|\\.)*)"')
_UNTERMINATED = re.compile(r'"(?:message|error|detail|msg)"\s*:\s*"')

TEMPLATE_MARKERS = ("raise_exception", "chat template", "jinja",
                    "no user query", "template:")
MEMORY_MARKERS = ("out of memory", "system memory", "not enough memory",
                  "cuda error", "oom")


def tidy_detail(text: str, limit: int = DETAIL_LIMIT) -> str:
    """Reduce a provider error body to one readable line."""
    body = _ANSI.sub(" ", str(text or ""))
    for escape, plain in ((r"\n", " "), (r"\r", " "), (r"\t", " "),
                          (r"\"", '"'), ("\\\\", "\\")):
        body = body.replace(escape, plain)
    body = _CONTROL.sub(" ", body)
    body = " ".join(body.split()).strip(" -{}\"\\")
    if len(body) <= limit:
        return body
    return body[:limit].rsplit(" ", 1)[0].rstrip(" ,;:") + "…"


def explain(code: int, host: str, detail: str, model: str = "") -> str:
    """Say what went wrong in words a user can act on."""
    lowered = (detail or "").lower()
    named = f"'{model}'" if model else "this model"
    if any(marker in lowered for marker in TEMPLATE_MARKERS):
        return (f"{named} cannot handle this conversation: its chat template "
                "rejected the tool results Eirene sent. Pick another model with "
                "/model, ideally one built for tool use.")
    if any(marker in lowered for marker in MEMORY_MARKERS):
        return (f"{named} needs more memory than {host} has free. Try a smaller "
                "model with /model, or close other programs.")
    if code >= 500:
        base = f"{host} failed while answering (error {code})"
        return f"{base}: {detail}" if detail else f"{base}; try again."
    base = f"{host} rejected the request ({code})"
    return f"{base}: {detail}" if detail else base


def _salvage(text: str) -> str:
    """Pull a message out of a body that would not parse as JSON."""
    body = text or ""
    found = [match.group(1) for match in _QUOTED.finditer(body)]
    if found:
        return max(found, key=len)
    opened = list(_UNTERMINATED.finditer(body))
    return body[opened[-1].end():] if opened else body


def _error_detail(response: httpx.Response) -> str:
    try:
        body = response_json(response)
    except (json.JSONDecodeError, ValueError, UnicodeDecodeError):
        return tidy_detail(_salvage(response.text or ""))
    if isinstance(body, dict):
        error = body.get("error")
        if isinstance(error, dict):
            return tidy_detail(error.get("message") or error.get("type") or "")
        if isinstance(error, str):
            return tidy_detail(error)
        for key in ("message", "detail", "msg"):
            if key in body:
                return tidy_detail(body[key])
    return ""


def _retry_after(response: httpx.Response) -> float | None:
    delays = []
    value = response.headers.get("retry-after")
    if value:
        try:
            seconds = float(value)
        except ValueError:
            try:
                seconds = (parsedate_to_datetime(value) - datetime.now(timezone.utc)).total_seconds()
            except (ValueError, TypeError, OverflowError):
                seconds = float("nan")
        if math.isfinite(seconds):
            delays.append(max(0.0, seconds))
    for detail in _rpc_details(response):
        if str(detail.get("@type", "")).endswith("/google.rpc.RetryInfo"):
            duration = detail.get("retryDelay")
            if isinstance(duration, str) and re.fullmatch(r"\d+(?:\.\d{1,9})?s", duration):
                seconds = float(duration[:-1])
                if math.isfinite(seconds):
                    delays.append(seconds)
    return max(delays) if delays else None


def _rpc_details(response):
    try:
        body = response_json(response)
    except (ValueError, UnicodeDecodeError, httpx.ResponseNotRead):
        return []
    error = body.get("error") if isinstance(body, dict) else None
    details = error.get("details") if isinstance(error, dict) else None
    return [item for item in details if isinstance(item, dict)] if isinstance(details, list) else []


def quota_exhaustion(response):
    """Recognize explicit Google quota limits that short retries cannot fix."""
    for detail in _rpc_details(response):
        if not str(detail.get("@type", "")).endswith("/google.rpc.QuotaFailure"):
            continue
        for violation in detail.get("violations") or []:
            if not isinstance(violation, dict):
                continue
            value = violation.get("quotaValue")
            if value in (0, "0"):
                return "No quota is available for this model."
            quota_id = str(violation.get("quotaId", "")).lower()
            if "perday" in quota_id or "per_day" in quota_id or "daily" in quota_id:
                return "The daily quota is exhausted; wait for its reset or increase the quota."
    return ""


def wrap_transport_error(exc: Exception, host: str) -> ProviderError:
    if isinstance(exc, httpx.TimeoutException):
        return ProviderError(f"{host} timed out", retryable=True)
    return ConnectionFailed(host, str(exc)[:120])


async def sse_lines(response: httpx.Response) -> AsyncIterator[tuple[str, str]]:
    """Yield (event, data) pairs from an SSE body."""
    event = ""
    data = []
    async for raw in response.aiter_lines():
        line = raw.rstrip("\r")
        if not line:
            if data:
                yield event, "\n".join(data)
                data = []
            event = ""
            continue
        if line.startswith(":"):
            continue
        if line.startswith("event:"):
            event = line[6:].strip()
            continue
        if line.startswith("data:"):
            value = line[5:]
            data.append(value[1:] if value.startswith(" ") else value)
    if data:
        yield event, "\n".join(data)


def parse_json(text: str) -> Any:
    try:
        return json.loads(text)
    except (json.JSONDecodeError, ValueError, RecursionError):
        return None


def as_dict(value: Any) -> dict:
    """A JSON object, or an empty one: a server may put any type anywhere."""
    return value if isinstance(value, dict) else {}


def as_list(value: Any) -> list:
    return value if isinstance(value, list) else []


def to_int(value: Any, default: int = 0) -> int:
    """A sane non-negative count from whatever the server sent (text, floats, infinity, huge)."""
    if isinstance(value, bool):
        return default
    try:
        number = int(value)
    except (TypeError, ValueError, OverflowError):
        return default
    return number if 0 <= number <= 2 ** 53 else default


def response_json(response) -> Any:
    """response.json() that reports an unreadable body as a ValueError, as every caller expects.

    A server can nest arrays deeper than the parser can follow; that raises RecursionError,
    which nothing downstream would think to catch.
    """
    try:
        return response.json()
    except RecursionError as exc:
        raise ValueError("the response is nested too deeply to read") from exc


def loads_arguments(raw: str) -> dict[str, Any]:
    """Tolerant tool-argument decoding."""
    if not raw or not raw.strip():
        return {}
    try:
        value = json.loads(raw)
    except (json.JSONDecodeError, ValueError, RecursionError):
        repaired = raw.strip()
        for suffix in ("}", '"}', '"}]'):
            try:
                value = json.loads(repaired + suffix)
                break
            except (json.JSONDecodeError, ValueError, RecursionError):
                continue
        else:
            raise ProviderError("model returned malformed tool arguments")
    return value if isinstance(value, dict) else {"value": value}
