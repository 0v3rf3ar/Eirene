"""The settings the browser can change: the same keys and limits as Eirene's config file."""

from __future__ import annotations

from typing import Any

from ..core.config import INTEGER_LIMITS, VALID_MODES

# group, key (as Eirene names it inside), label, kind, details, help. Order is the order shown.
SETTINGS: list[dict[str, Any]] = [
    {"group": "Appearance", "key": "theme", "label": "Theme", "kind": "theme",
     "help": "Shared with the terminal: it is the theme in your config file."},
    {"group": "Agent", "key": "mode", "label": "Mode for new sessions", "kind": "choice",
     "choices": [["manual", "manual · asks before every change and command"],
                 ["accept", "accept-edits · runs tools, asks before file changes"],
                 ["auto", "auto · acts without asking inside the sandbox"],
                 ["plan", "plan · reads only, makes no changes"]]},
    {"group": "Agent", "key": "max_iterations", "label": "Most steps in one turn", "kind": "int",
     "help": "0 means no limit."},
    {"group": "Agent", "key": "max_tokens", "label": "Reply length (tokens)", "kind": "int"},
    {"group": "Agent", "key": "shell_timeout", "label": "Command time limit (seconds)", "kind": "int"},
    {"group": "Agent", "key": "fast_mode", "label": "Fast mode", "kind": "bool",
     "help": "The same model on a faster, pricier tier, where the provider has one."},
    {"group": "Context", "key": "auto_compact", "label": "Compact automatically", "kind": "bool",
     "help": "Summarise older history before the model's context fills."},
    {"group": "Context", "key": "context_warning", "label": "Compact at (tokens)", "kind": "int",
     "help": "0 sizes it from the model's window."},
    {"group": "Context", "key": "local_tier", "label": "Local model profile", "kind": "choice",
     "choices": [["auto", "auto · measure this machine"], ["compact", "compact"], ["balanced", "balanced"],
                 ["full", "full"]], "help": "For Ollama and llama.cpp."},
    {"group": "Connection", "key": "request_timeout", "label": "Provider time limit (seconds)", "kind": "int"},
    {"group": "Connection", "key": "retry_attempts", "label": "Attempts per request", "kind": "int"},
]
BY_KEY = {row["key"]: row for row in SETTINGS}


class BadSetting(ValueError):
    """The value is not acceptable; the message says why."""


def describe(config) -> list[dict[str, Any]]:
    rows = []
    for row in SETTINGS:
        item = {**row, "value": config.get(row["key"])}
        if row["kind"] == "int":
            low, high = INTEGER_LIMITS[row["key"]]
            item.update(min=low, max=high)
        rows.append(item)
    return rows


def clean(key: str, value: Any, themes: set[str]) -> Any:
    """The value to store, or BadSetting."""
    row = BY_KEY.get(key)
    if row is None:
        raise BadSetting(f"'{key}' is not a setting you can change here")
    kind = row["kind"]
    if kind == "bool":
        if not isinstance(value, bool):
            raise BadSetting(f"{row['label']} must be on or off")
        return value
    if kind == "int":
        if isinstance(value, bool) or not isinstance(value, (int, float, str)):
            raise BadSetting(f"{row['label']} must be a whole number")
        try:
            number = int(float(value))
        except (TypeError, ValueError) as exc:
            raise BadSetting(f"{row['label']} must be a whole number") from exc
        low, high = INTEGER_LIMITS[key]
        if not low <= number <= high:
            raise BadSetting(f"{row['label']} must be between {low:,} and {high:,}")
        return number
    if kind == "choice":
        allowed = {choice[0] for choice in row["choices"]}
        if key == "mode":
            allowed &= VALID_MODES
        if value not in allowed:
            raise BadSetting(f"{row['label']} must be one of: {', '.join(sorted(allowed))}")
        return value
    if kind == "theme":
        if value not in themes:
            raise BadSetting("unknown theme")
        return value
    raise BadSetting("unsupported setting")
