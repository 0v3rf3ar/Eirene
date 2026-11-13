"""How many tokens a model can read, and where that number came from.

Eirene used to assume 60,000 tokens for any model that did not say, which made a model
with a million-token window compact its work at a sixtieth of what it could hold. The
window now comes from the best source available, in this order:

1. the limit you set in the config (``window_limits``);
2. a limit learned from the provider's own "request too large" error, remembered
   between sessions;
3. what the provider advertises for the model (Anthropic, Gemini, OpenRouter, Groq and
   most others list it with their models);
4. a built-in table of well-known models, an estimate;
5. an assumed default, said out loud, because the request cannot be sized without one.

A wrong guess is no longer fatal: a request the model rejects as too large is compacted
and retried, and the limit it names is learned.
"""

from __future__ import annotations

import json
import os
import re
import tempfile
from dataclasses import dataclass

from . import paths
from . import safe_json

# Used only when nothing above knows the model. Large enough not to cripple a big model,
# small enough that a rejected request is cheap to recover from.
ASSUMED = 128_000
MIN_WINDOW = 1_024

# Keys under which model lists put the window.
METADATA_KEYS = ("max_input_tokens", "context_window", "context_length", "max_context_length",
                 "inputTokenLimit", "max_model_len", "context_size", "n_ctx")

# Well-known models, matched against the model id without any "vendor/" prefix. These are
# estimates for providers that do not advertise a window; a wrong one is corrected the
# first time the provider rejects a request as too large.
_TABLE = [
    (re.compile(r"gpt-oss"), 131_072),
    (re.compile(r"gpt-4\.1"), 1_047_576),
    (re.compile(r"gpt-5"), 400_000),
    (re.compile(r"gpt-4o|gpt-4-turbo"), 128_000),
    (re.compile(r"^o[134](?:$|-)"), 200_000),
    (re.compile(r"claude"), 200_000),
    (re.compile(r"gemini"), 1_048_576),
    (re.compile(r"moonshot-v1-(\d+)k"), None),   # the size is in the name
    (re.compile(r"kimi-k2.*(?:0905|turbo)|kimi-k2\.\d"), 262_144),
    (re.compile(r"kimi"), 131_072),
    (re.compile(r"llama-3\.[1-3]|llama3\.[1-3]"), 131_072),
    (re.compile(r"qwen3-coder"), 262_144),
]
_PREFIX = re.compile(r"^(?:[a-z0-9_.-]+/)+")

_OVERFLOW = re.compile(
    r"context[ _-]?(?:length|window|size)|maximum context|prompt is too long|too many tokens|"
    r"exceeds? the (?:available )?(?:context|maximum)|input token count|reduce the length|"
    r"request too large|token limit|exceeded .*tokens?", re.I)
_LIMIT_PATTERNS = [
    re.compile(r"maximum context length is (\d[\d,]*)", re.I),
    re.compile(r"(?:context|window|size) (?:length |size )?(?:of|is|limit(?: is)?|:)\s*(\d[\d,]*)", re.I),
    re.compile(r">\s*(\d[\d,]*)\s*maximum", re.I),
    re.compile(r"maximum(?: number)? (?:of )?(?:allowed )?(?:input )?tokens? (?:allowed )?(?:is|:|of)?\s*(\d[\d,]*)", re.I),
    re.compile(r"allowed \((\d[\d,]*)\)", re.I),
    re.compile(r"context size \((\d[\d,]*) tokens\)", re.I),
    re.compile(r"limit(?: of| is)? (\d[\d,]*) tokens", re.I),
]


@dataclass(frozen=True)
class Window:
    tokens: int
    source: str  # config, learned, provider, table or assumed

    @property
    def guessed(self) -> bool:
        return self.source in ("table", "assumed")

    def describe(self) -> str:
        label = {"config": "set in your config", "learned": "learned from the provider's error",
                 "provider": "advertised by the provider", "table": "built-in estimate",
                 "assumed": "assumed, the model did not say"}[self.source]
        return f"{self.tokens:,} tokens ({label})"


def advertised(item) -> int:
    """The window a model-list entry states, or 0."""
    if not isinstance(item, dict):
        return 0
    for key in METADATA_KEYS:
        value = item.get(key)
        if isinstance(value, (int, float)) and not isinstance(value, bool) and value >= MIN_WINDOW:
            return int(value)
    return 0


def table(model: str) -> int:
    """A built-in estimate for well-known models, or 0."""
    name = _PREFIX.sub("", (model or "").strip().lower())
    for pattern, tokens in _TABLE:
        found = pattern.search(name)
        if found:
            if tokens is None:
                return int(found.group(1)) * 1024
            return tokens
    return 0


def resolve(provider, provider_key: str, model: str, configured: int = 0) -> Window:
    """The best-known window for this model, with its source."""
    if configured:
        return Window(int(configured), "config")
    learned_tokens = learned(provider_key, model)
    if learned_tokens:
        return Window(learned_tokens, "learned")
    own = getattr(provider, "context_window", None)
    try:
        tokens = int(own(model)) if own else 0
    except (TypeError, ValueError):
        tokens = 0
    if tokens > 0:
        return Window(tokens, "provider")
    estimate = table(model)
    if estimate:
        return Window(estimate, "table")
    return Window(ASSUMED, "assumed")


# errors

def is_overflow(message: str) -> bool:
    """Whether a provider error says the request was larger than the model can read."""
    return bool(message) and bool(_OVERFLOW.search(message))


def parse_limit(message: str) -> int:
    """The window a "too large" error names, or 0. Takes the smallest sensible number it states."""
    found = []
    for pattern in _LIMIT_PATTERNS:
        for match in pattern.finditer(message or ""):
            try:
                value = int(match.group(1).replace(",", ""))
            except ValueError:
                continue
            if value >= MIN_WINDOW:
                found.append(value)
    # An error often names both the request's size and the limit; the limit is the smaller.
    return min(found) if found else 0


# what was learned

def _file():
    return paths.home() / "context-windows.json"


_cache: tuple = (None, {})


def _read() -> dict:
    """The saved windows. The status line asks often, so the file is read again only when it changes."""
    global _cache
    path = _file()
    try:
        info = path.stat()
        signature = (str(path), info.st_mtime_ns, info.st_size)
    except OSError:
        _cache = (None, {})
        return {}
    if _cache[0] == signature:
        return _cache[1]
    try:
        data = safe_json.loads(path.read_text(encoding="utf-8", errors="replace"))
    except (OSError, ValueError):
        return {}
    data = data if isinstance(data, dict) else {}
    _cache = (signature, data)
    return data


def learned(provider: str, model: str) -> int:
    value = _read().get(f"{provider}|{model}")
    return int(value) if isinstance(value, int) and value >= MIN_WINDOW else 0


def learn(provider: str, model: str, tokens: int) -> None:
    """Remember a window a provider told us, so the next session starts right."""
    if tokens < MIN_WINDOW:
        return
    data = _read()
    if data.get(f"{provider}|{model}") == tokens:
        return
    data[f"{provider}|{model}"] = int(tokens)
    try:
        target = _file()
        target.parent.mkdir(parents=True, exist_ok=True)
        handle, name = tempfile.mkstemp(dir=target.parent, prefix=".context-windows-")
        with os.fdopen(handle, "w", encoding="utf-8") as stream:
            json.dump(data, stream)
        os.replace(name, target)
    except OSError:
        pass


def forget(provider: str, model: str) -> None:
    data = _read()
    if data.pop(f"{provider}|{model}", None) is not None:
        try:
            _file().write_text(json.dumps(data), encoding="utf-8")
        except OSError:
            pass
