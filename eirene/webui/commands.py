"""The terminal's own slash commands, run for a browser conversation.

Every command is written against the terminal application: it says things, asks the user to pick
or type, switches sessions, starts turns. `WebApp` offers those same calls and turns each into
something the page can show, so the commands behave the same in both places and the list never
differs. A few need the terminal itself (quitting, editing the file, switching on full access);
they stay in the list, marked, and say why.
"""

from __future__ import annotations

import asyncio
import tempfile
from pathlib import Path
from typing import Any

from ..commands import commands as command_list, dispatch
from ..core.errors import CommandError

# What only makes sense in the terminal, and what to do here instead.
TERMINAL_ONLY = {
    "exit": "close Eirene in the terminal (ctrl+d)",
    "restart": "restart Eirene from the terminal",
    "config": "use Settings (the gear) here, or edit the file from the terminal",
    "update": "run it in the terminal",
    "permissions": "full access can only be changed in the terminal, never from a browser",
    "companion": "the companion lives in the terminal",
    "snow": "a terminal effect",
    "bg": "it closes the terminal window; run it in the terminal",
}
# Terminal extras a command probes for and does without (it falls back to a plain list).
OPTIONAL = {"ask_session_tree"}
# Done by the page itself, with the same name and the same result.
IN_PAGE = {"help", "keybindings", "theme"}


class _Turn:
    """What commands ask the application about the turn that is running."""

    def __init__(self, session) -> None:
        self._session = session

    def done(self) -> bool:
        task = self._session.task
        return task is None or task.done()

    def __bool__(self) -> bool:
        return not self.done()

    def cancel(self) -> None:
        if self._session.task is not None:
            self._session.task.cancel()


class _Aside:
    """The terminal's pop-up window: here, a block in the conversation."""

    def __init__(self, app: "WebApp") -> None:
        self._app = app
        self.open = False

    def show_content(self, content, *args, **kwargs) -> None:
        self._app.popup(content)

    def close(self) -> None:
        self.open = False


def unframe(text: str) -> str:
    """Terminal boxes drawn with line characters, as plain lines: the window is the frame here."""
    lines: list[str] = []
    for line in str(text).splitlines():
        stripped = line.strip()
        if stripped[:1] in "╭╰├" and stripped[-1:] in "╮╯┤":
            if lines and lines[-1]:
                lines.append("")
            continue
        if stripped[:1] == "│" and stripped[-1:] == "│" and len(stripped) > 1:
            stripped = stripped[1:-1].strip()
            lines.append(stripped)
        else:
            lines.append(line.rstrip())
    while lines and not lines[-1]:
        lines.pop()
    while lines and not lines[0]:
        lines.pop(0)
    return "\n".join(lines)


def text_of(content: Any) -> str:
    """Plain text from whatever a terminal command hands to its widgets."""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    for name in ("plain", "raw", "text", "buffer", "diff_text"):
        value = getattr(content, name, None)
        if isinstance(value, str):
            return value
    inner = getattr(content, "_Static__content", None)
    if inner is not None:
        return text_of(inner)
    if isinstance(content, (list, tuple)):
        return "\n".join(text_of(item) for item in content)
    return str(content)


class WebApp:
    """The terminal application's surface, as far as commands use it, for one conversation."""

    def __init__(self, hub, session) -> None:
        self._hub = hub
        self._session = session
        self.aside = _Aside(self)
        self._title = ""
        self._editor_recorded = True

    # what the commands read

    @property
    def config(self):
        return self._hub.config

    @property
    def agent(self):
        return self._session.agent

    @property
    def sandbox(self):
        return self._session.agent.sandbox

    @property
    def session(self):
        return self._session.agent.session

    @property
    def theme(self) -> str:
        from ..ui.theme import THEMES
        key = str(self.config.get("theme", "default"))
        return (THEMES.get(key) or THEMES["default"]).name

    @property
    def turn(self):
        return _Turn(self._session)

    @turn.setter
    def turn(self, task) -> None:
        self._session.task = task

    # saying and asking

    def say(self, text: str, kind: str = "info", *, markdown: bool = False) -> None:
        self._hub.emit(self._session, {"t": "notice", "text": str(text), "transient": False,
                                       "kind": kind, "markdown": bool(markdown)})

    def popup(self, content: Any, title: str = "") -> None:
        """The terminal's floating window: the page opens one over the conversation."""
        self._hub.emit(self._session, {"t": "popup", "title": title or self._title,
                                       "text": unframe(text_of(content))})

    async def show(self, content: Any) -> None:
        text = text_of(content).strip()
        if text:
            self.panel(text)

    async def echo_user(self, text: str) -> None:
        self._hub.emit(self._session, {"t": "user", "text": str(text).strip()})

    def settle_status(self) -> None:
        return None

    def panel(self, text: str) -> None:
        self._hub.emit(self._session, {"t": "panel", "text": text})

    async def push(self, block, live: bool = False):
        """The terminal draws widgets; here they become text."""
        name = type(block).__name__
        text = text_of(block).strip()
        if name == "UserBlock":
            self._hub.emit(self._session, {"t": "user", "text": text})
        elif name in ("NoticeBlock",):
            self.say(text)
        elif text:
            self.panel(text)
        return block

    async def ask_choice(self, title: str, options: list, *, on_highlight=None, selected: str = "",
                         right_hint: bool = False, footer: str = "") -> str | None:
        answer = await self._hub.ask(self._session, {"t": "choice", "question": title,
                                                     "items": _items(options), "selected": selected,
                                                     "footer": footer})
        return (answer[1] or None) if answer else None

    async def ask_tabs(self, title: str, tabs: list, *, tab: int = 0, selected: str = "") -> tuple[int, str | None]:
        rows = [{"label": str(entry[0]), "items": _items(entry[1]),
                 "header": str(entry[2]) if len(entry) > 2 else ""} for entry in tabs]
        answer = await self._hub.ask(self._session, {"t": "choice", "question": title, "tabs": rows,
                                                     "tab": tab, "selected": selected})
        if not answer:
            return tab, None
        return answer[0], answer[1] or None

    async def ask_text(self, label: str, secret: bool = False) -> str | None:
        answer = await self._hub.ask(self._session, {"t": "text", "question": label, "secret": bool(secret)})
        return (answer[1] or None) if answer else None

    # doing things

    def refresh_mode_line(self) -> None:
        self._hub.status_soon(self._session)

    def mark_busy(self, busy: bool) -> None:
        return None

    def _save_config(self) -> None:
        self._hub.save_config()

    def spawn(self, coroutine, *, name: str, background: bool = True) -> asyncio.Task:
        return self._hub.spawn(coroutine, name)

    async def _run_turn(self, text: str, *, record_text: str | None = None, attachments=None, files=None) -> None:
        await self._hub.drive(self._session, text, record_text=record_text)

    async def show_compaction(self, stage: str = "preparing"):
        return _Compaction(self, stage)

    async def switch_session(self, session_id: str, *, initial: bool = False) -> None:
        self._hub.emit(self._session, {"t": "navigate", "session": session_id})

    def clear_session(self) -> None:
        if not self.turn.done():
            self.say("still working - stop it first", "warn")
            return
        self._hub.clear(self._session)

    def start_aside(self, question: str) -> None:
        self._hub.aside(self._session, question)

    def copy_to_clipboard(self, text: str) -> None:
        self._hub.emit(self._session, {"t": "copy", "text": text})

    def show_outside(self, *args, **kwargs) -> None:
        return None

    def action_leave(self, *, restart: bool = False) -> None:
        raise CommandError("close Eirene from the terminal")

    def set_prompt_suggestions(self, enabled: bool) -> None:
        return None

    def __getattr__(self, name: str):
        # Anything else is part of the terminal's screen. Private names are optional extras that
        # code probes for with getattr; a public one is a command reaching for the screen itself.
        if name.startswith("_") or name in OPTIONAL:
            raise AttributeError(name)
        raise CommandError("that part of the terminal is not available in the browser")


class _Compaction:
    def __init__(self, app: WebApp, stage: str) -> None:
        self._app = app
        self.set_stage(stage)

    def set_stage(self, stage: str) -> None:
        self._app._hub.emit(self._app._session, {"t": "compaction", "stage": stage})

    async def remove(self) -> None:
        self._app._hub.emit(self._app._session, {"t": "compaction", "stage": "complete"})


def _items(options: list) -> list[dict[str, str]]:
    rows = []
    for option in options or []:
        if isinstance(option, (list, tuple)):
            value = str(option[0])
            label = str(option[1]) if len(option) > 1 else value
            hint = str(option[2]) if len(option) > 2 else ""
        else:
            value = label = str(option)
            hint = ""
        rows.append({"value": value, "label": label, "hint": hint})
    return rows


def listing(app: WebApp) -> list[dict[str, Any]]:
    """The commands the terminal lists, each marked with whether it works here."""
    rows = []
    for command in command_list(app):
        name = command.name
        reason = TERMINAL_ONLY.get(name, "")
        rows.append({"name": name, "summary": command.summary, "usage": command.usage,
                     "args": bool(command.wants_args), "terminal": bool(reason), "reason": reason,
                     "page": name in IN_PAGE})
    # Terminal-only ones the list would hide (such as the companion) are not offered at all.
    return rows


def known(name: str, app: WebApp) -> bool:
    from ..commands import lookup
    return lookup(name, app) is not None


def _usage(app: WebApp) -> None:
    """/usage as numbers the page lays out itself, the same facts the terminal's box shows."""
    from ..core.usage import estimate_messages, human_count, human_duration
    stats = app.agent.usage
    cost = stats.estimated_cost(app.config.get("model_costs", {})) if stats.turns else None
    total = stats.input_tokens + stats.output_tokens
    app._hub.emit(app._session, {
        "t": "usage", "session": str(app.session.id), "input": stats.input_tokens, "output": stats.output_tokens,
        "total": stats.total, "turns": len(stats.turns), "sent": bool(stats.turns),
        "context": estimate_messages(app.session.messages), "open_for": human_duration(stats.elapsed),
        "share": (stats.input_tokens / total) if total else 0,
        "models": [{"name": name, "input": got_in, "output": got_out}
                   for name, (got_in, got_out) in sorted(stats.by_model().items())],
        "cost": cost, "counts": {key: human_count(value) for key, value in
                                 (("input", stats.input_tokens), ("output", stats.output_tokens), ("total", stats.total))}})


async def run(app: WebApp, text: str) -> None:
    """Run one slash command exactly as the terminal would."""
    body = text[1:].strip()
    name = body.split(maxsplit=1)[0].lower() if body else ""
    if name == "plugin":
        name = "plugins"
    if name in TERMINAL_ONLY:
        app.say(f"/{name}: {TERMINAL_ONLY[name]}", "warn")
        return
    if name == "webui":
        app.say("this is the web interface already; /webui stop, in the terminal, closes it")
        return
    if name == "diff":
        await _diff(app)
        return
    app._title = name
    if name == "usage":
        _usage(app)
        return
    await dispatch(app, text)


async def _diff(app: WebApp) -> None:
    """What the terminal's side panel shows: the uncommitted changes."""
    root = Path(app.sandbox.root)

    async def git(*args: str) -> str:
        process = await asyncio.create_subprocess_exec(
            "git", "-C", str(root), *args, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
            stdin=asyncio.subprocess.DEVNULL)
        out, _ = await asyncio.wait_for(process.communicate(), 20)
        return out.decode("utf-8", "replace") if process.returncode == 0 else ""

    try:
        tracked = await git("diff", "HEAD", "--no-color")
        untracked = [line for line in (await git("ls-files", "--others", "--exclude-standard")).splitlines() if line]
    except (OSError, asyncio.TimeoutError):
        tracked, untracked = "", []
    if not tracked and not untracked:
        app.say("no uncommitted changes (or this is not a git folder)")
        return
    lines = tracked.splitlines()
    if len(lines) > 1500:
        lines = lines[:1500] + [f"… {len(tracked.splitlines()) - 1500} more lines"]
    app._hub.emit(app._session, {"t": "diff", "text": "\n".join(lines), "untracked": untracked[:40]})


def export(session_id: str, fmt: str) -> tuple[str, str, bytes]:
    """The conversation as a downloadable file: (filename, content type, bytes)."""
    from ..core.session import export_session
    fmt = "json" if fmt == "json" else "markdown"
    with tempfile.TemporaryDirectory() as folder:
        target = export_session(session_id, Path(folder) / f"eirene-{session_id[:8]}.{'json' if fmt == 'json' else 'md'}", fmt)
        body = target.read_bytes()
        name = target.name
    return name, ("application/json" if fmt == "json" else "text/markdown; charset=utf-8"), body
