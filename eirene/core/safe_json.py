"""json.loads that reports nesting too deep to read as the ordinary "not valid JSON" error.

Python's decoder raises RecursionError on thousands of nested brackets. Nothing that reads a
damaged file or a stranger's reply expects that, so it would end the turn or stop startup;
callers already handle JSONDecodeError (a ValueError) for bad input.
"""

from __future__ import annotations

import json
from typing import Any


def loads(text: str | bytes, **options: Any) -> Any:
    try:
        return json.loads(text, **options)
    except RecursionError as exc:
        sample = text if isinstance(text, str) else text.decode("utf-8", "replace")
        raise json.JSONDecodeError("nested too deeply to read", sample[:40], 0) from exc


def response(reply) -> Any:
    """reply.json() for an httpx response, with the same guarantee."""
    try:
        return reply.json()
    except RecursionError as exc:
        raise json.JSONDecodeError("nested too deeply to read", "", 0) from exc
