"""How fast a local model really runs on this machine, measured from its own replies.

Hardware specs say what fits in memory, not how quickly it runs: a 512 GB unified-memory
machine and a 128 GB DDR4 server look alike by capacity and differ tenfold in speed. Both
Ollama and llama.cpp report how long they spent reading the prompt and writing the reply,
so Eirene takes its numbers from there and keeps them between sessions.
"""

from __future__ import annotations

import json
import os
import tempfile
from dataclasses import dataclass

from ..core import paths, safe_json

# A sample must be big enough to mean something: a few tokens say nothing about speed.
MIN_PREFILL_TOKENS = 256
MIN_DECODE_TOKENS = 32
# Weight of the newest sample, so one slow request does not rewrite what was learned.
SMOOTHING = 0.5


@dataclass(frozen=True)
class Speed:
    """Tokens per second for reading the prompt (prefill) and writing the reply (decode)."""

    prefill_tps: float = 0.0
    decode_tps: float = 0.0

    @property
    def measured(self) -> bool:
        return self.prefill_tps > 0 or self.decode_tps > 0


def _file():
    return paths.home() / "local-speed.json"


def _read() -> dict:
    try:
        data = safe_json.loads(_file().read_text(encoding="utf-8", errors="replace"))
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def _key(provider: str, model: str) -> str:
    return f"{provider}|{model}"


def load(provider: str, model: str) -> Speed:
    """What was last measured for this model on this server, or nothing."""
    entry = _read().get(_key(provider, model))
    if not isinstance(entry, dict):
        return Speed()
    try:
        return Speed(max(0.0, float(entry.get("prefill_tps") or 0)),
                     max(0.0, float(entry.get("decode_tps") or 0)))
    except (TypeError, ValueError):
        return Speed()


def _blend(old: float, new: float) -> float:
    return new if old <= 0 else old * (1 - SMOOTHING) + new * SMOOTHING


def record(provider: str, model: str, *, prefill_tokens: int = 0, prefill_seconds: float = 0.0,
           decode_tokens: int = 0, decode_seconds: float = 0.0) -> Speed:
    """Fold one reply's timings into the saved speed; samples too small to trust are ignored."""
    current = load(provider, model)
    prefill, decode = current.prefill_tps, current.decode_tps
    if prefill_tokens >= MIN_PREFILL_TOKENS and prefill_seconds > 0:
        prefill = _blend(prefill, prefill_tokens / prefill_seconds)
    if decode_tokens >= MIN_DECODE_TOKENS and decode_seconds > 0:
        decode = _blend(decode, decode_tokens / decode_seconds)
    updated = Speed(prefill, decode)
    if updated == current:
        return current
    data = _read()
    data[_key(provider, model)] = {"prefill_tps": round(prefill, 2), "decode_tps": round(decode, 2)}
    try:
        target = _file()
        target.parent.mkdir(parents=True, exist_ok=True)
        handle, name = tempfile.mkstemp(dir=target.parent, prefix=".local-speed-")
        with os.fdopen(handle, "w", encoding="utf-8") as stream:
            json.dump(data, stream)
        os.replace(name, target)
    except OSError:
        pass  # the measurement still applies to this session
    return updated
