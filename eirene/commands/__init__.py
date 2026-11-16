"""Slash command registry and dispatch."""

from __future__ import annotations

import difflib
from dataclasses import dataclass
from typing import Awaitable, Callable

from ..core.errors import CommandError, EireneError

Handler = Callable[[object, str], Awaitable[None]]


@dataclass
class Command:
    """One slash command."""

    name: str
    summary: str
    usage: str
    handler: Handler
    wants_args: bool = False
    hidden: bool = False


REGISTRY: dict[str, Command] = {}


def register(name: str, summary: str, usage: str = "", wants_args: bool = False,
             *, hidden: bool = False):
    def wrap(handler: Handler) -> Handler:
        REGISTRY[name] = Command(name, summary, usage or f"/{name}", handler,
                                 wants_args, hidden)
        return handler
    return wrap


def lookup(name: str, app=None) -> Command | None:
    _load()
    if name == "plugin":
        name = "plugins"
    return REGISTRY.get(name) or next((command for command in _plugin_commands(app) if command.name == name), None)


def _load() -> None:
    from . import (agents, bg, btw, clear, compact, companion, config, connect, diff, exit as exit_cmd, plan, plugins,
                   help as help_cmd, keybindings, mcp, memory, model, notification, pwd, restart, schedule, sessions, skills,
                   fast, permissions, recap, review, sandbox, search_api, snow, subagents, prompt_suggest, routines, theme, think, undo, update, usage, webui)  # noqa: F401


async def dispatch(app, text: str) -> None:
    """Route a slash command."""
    _load()
    body = text[1:].strip()
    if not body:
        app.say("type /help to see the commands", "warn")
        return
    parts = body.split(maxsplit=1)
    name, args = parts[0], parts[1] if len(parts) > 1 else ""
    name = name.lower()
    if name == "plugin":
        name = "plugins"
    if name == "udpate":
        name = "update"
    available = {**{command.name: command for command in _plugin_commands(app)}, **REGISTRY}
    command = available.get(name)
    if command is None:
        from .plugin_commands import inactive_hint
        hint = inactive_hint(name, app.config) if hasattr(app, "config") else ""
        if hint:
            app.say(hint, "warn")
            return
        close = difflib.get_close_matches(name, [c.name for c in commands(app)], n=1, cutoff=0.5)
        hint = f" - did you mean /{close[0]}?" if close else " - try /help"
        app.say(f"unknown command /{name}{hint}", "warn")
        return
    try:
        await command.handler(app, args.strip())
    except CommandError as exc:
        app.say(f"/{name}: {exc.user_message()}", "warn")
    except EireneError as exc:
        app.say(exc.user_message(), "fail")
    except Exception as exc:  # noqa: BLE001 - one command's bug must not end the session
        from ..core import crash
        report = crash.record(exc, where=f"/{name}")
        detail = f" (details: {report})" if report is not None else ""
        app.say(f"/{name} failed: {crash.summary(exc)}{detail}", "fail")


def _plugin_commands(app=None) -> list[Command]:
    """Every runnable plugin command, including namespaced forms hidden from menus."""
    from .plugin_commands import commands as plugin_commands
    return plugin_commands(getattr(app, "config", None))


def commands(app=None) -> list[Command]:
    _load()
    visible = sorted(name for name, command in REGISTRY.items() if not command.hidden)
    if app is None or getattr(app.config, "provider", None) not in {"ollama-local", "llamacpp"}:
        visible = [name for name in visible if name != "think"]
    fast = getattr(getattr(app, "agent", None), "fast_supported", None)
    if fast is None or not fast():
        # Only models with a provider fast tier; /fast off still works typed.
        visible = [name for name in visible if name != "fast"]
    if getattr(app, "_companion_renderer", None) is None:
        visible = [name for name in visible if name != "companion"]
    return [REGISTRY[name] for name in visible] + [c for c in _plugin_commands(app) if not c.hidden]
