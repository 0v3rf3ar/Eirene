"""Conversations behind the browser: one agent per session, a log of what it did, and approvals.

Each session opened in the browser gets its own agent, so the browser and the terminal never
share a conversation. The agent's events go to a per-session log that any number of browser
tabs can follow from any point, which is what lets a reloaded page pick a running turn up
again instead of losing it.
"""

from __future__ import annotations

import asyncio
import copy
import os
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

from ..core import agent as agent_mod
from ..core import paths, user_shell
from ..core.attachments import MAX_DROPPED_FILES, attachment_manifest, store_attachment_bytes
from ..core.config import Config
from ..core.errors import EireneError, ProviderError
from ..core.modes import Mode
from ..core.session import (Session, clean_title, list_sessions, read_records, replay,
                            search_sessions)
from ..tools.sandbox import Sandbox
from . import render

LOG_LIMIT = 6000
MAX_OPEN = 12
GIT_TIMEOUT = 4.0
SKIP_DIRS = {".git", "node_modules", "__pycache__", ".venv", "venv", ".mypy_cache", ".pytest_cache",
             "dist", "build", ".tox", "target", ".idea", ".next"}
MODE_NAMES = {"manual": "manual", "accept": "accept-edits", "auto": "auto", "plan": "plan"}


class Busy(EireneError):
    """The session is already working."""


class NotReady(EireneError):
    """There is no provider to talk to."""


class ReadOnly(EireneError):
    """The session belongs to the terminal."""


class EventLog:
    """Everything a session's agent did, numbered, so a viewer can resume from any point."""

    def __init__(self) -> None:
        self.events: list[dict] = []
        self.base = 0
        self._waiters: list[asyncio.Future] = []

    @property
    def next(self) -> int:
        return self.base + len(self.events)

    def append(self, event: dict) -> int:
        self.events.append(event)
        if len(self.events) > LOG_LIMIT:
            drop = len(self.events) - LOG_LIMIT
            del self.events[:drop]
            self.base += drop
        waiters, self._waiters = self._waiters, []
        for waiter in waiters:
            if not waiter.done():
                waiter.set_result(None)
        return self.next - 1

    def since(self, index: int) -> list[tuple[int, dict]]:
        start = max(index, self.base)
        return [(start + offset, event) for offset, event in enumerate(self.events[start - self.base:])]

    async def wait(self, index: int, timeout: float) -> None:
        if self.next > index:
            return
        waiter = asyncio.get_running_loop().create_future()
        self._waiters.append(waiter)
        try:
            await asyncio.wait_for(waiter, timeout)
        except asyncio.TimeoutError:
            pass
        finally:
            if waiter in self._waiters:
                self._waiters.remove(waiter)


@dataclass(eq=False)
class WebSession:
    id: str
    agent: agent_mod.Agent
    log: EventLog = field(default_factory=EventLog)
    task: asyncio.Task | None = None       # the turn that is running
    command: asyncio.Task | None = None    # a slash command that is running
    turn_base: int = 0          # saved messages before the running turn began
    turn_start: int = 0         # first log index of the running turn
    pending: dict[str, asyncio.Future] = field(default_factory=dict)
    diffs: dict[str, str] = field(default_factory=dict)
    uploads: dict[str, dict] = field(default_factory=dict)   # files attached to the next message
    titled: bool = False
    touched: float = field(default_factory=time.monotonic)
    external: Any = None        # the terminal application, when this is the terminal's own conversation
    encoder: Any = None         # translates the terminal's turn events while it mirrors one

    @property
    def running(self) -> bool:
        if self.external is not None:
            return self.external.busy_for_web()
        return any(t is not None and not t.done() for t in (self.task, self.command))


class Encoder:
    """Turns one turn's agent events into the page's messages, whoever is running the turn."""

    def __init__(self, ws: WebSession) -> None:
        self.ws = ws
        self.names: dict[str, str] = {}        # tool call id -> tool
        self.background: dict[str, str] = {}   # managed process id -> the command's tool call id
        self.reply = ""

    def feed(self, event) -> list[dict]:
        ws, names, background = self.ws, self.names, self.background
        if isinstance(event, agent_mod.ToolFinished) and event.name == "poll_process":
            # A hidden poll. Its final report is the end of the command it asked about.
            done = render.process_result(event.result)
            link = background.get(done[0]) if done else None
            if not link:
                return []
            name = names.get(link, "run_command")
            failed = render.process_failed(event.result)
            return [{"t": "tool_end", "id": link, "name": name, "verb": render.verb(name),
                     "label": "", "error": failed, "seconds": round(event.seconds, 2),
                     "output": render.shown_output(name, event.result), "reused": False,
                     "detail": render.summary(name, event.result, failed), "diff": "",
                     "running": False}]
        data = render.encode(event)
        if data is None:
            return []
        if data["t"] == "tool_start":
            names[data["id"]] = data["name"]
        elif data["t"] == "tool_preview":
            ws.diffs[data["id"]] = data["diff"]
        elif data["t"] == "tool_end":
            result = data.pop("_result", "")
            diff = ws.diffs.get(data["id"], "")
            data["detail"] = render.summary(data["name"], result, data["error"], diff)
            data["diff"] = diff
            started = render.pending_process(result) if data["name"] in render.SHELL_TOOLS else ""
            if started:
                background[started] = data["id"]
                data["running"] = True
                data["detail"] = "running in the background"
        elif data["t"] == "answer":
            self.reply += data["text"]
        return [data]


class Hub:
    def __init__(self, config, workspace: Path, *, reserved: Callable[[], set[str]] | None = None,
                 terminal: Any = None):
        self.terminal = terminal
        self.config = config
        self.workspace = Path(workspace)
        self.reserved = reserved or (lambda: set())
        self.sessions: dict[str, WebSession] = {}
        self._models: dict[str, tuple[float, list[str]]] = {}
        self._git: dict[str, tuple[float, dict]] = {}
        self._files: dict[str, tuple[float, list[str]]] = {}
        self._background: set[asyncio.Task] = set()

    # sessions

    def _settings(self) -> Config:
        """A private copy of the settings for one conversation.

        An agent changes settings while it works (a host-access grant lasts one response), and
        that must never reach the terminal's own conversation. A copy also always starts
        sandboxed, whatever the terminal was switched to.
        """
        clone = Config(copy.deepcopy(self.config.data), self.config.path)
        clone.data["permissions"] = "sandboxed"
        return clone

    def _build_provider(self, key: str, agent) -> None:
        from ..providers import registry
        config = agent.config
        model = (config.provider_config(key).get("model") or config.model or registry.default_model(key))
        agent.use(registry.build(key, config), key, model)

    def _make(self, session: Session) -> WebSession:
        box = Sandbox(session.sandbox)
        agent = agent_mod.Agent(session, self._settings(), box)
        agent.reload_skills()
        web = WebSession(session.id, agent, titled=bool(session.name))
        agent.approve = lambda *args: self._approve(web, *args)
        agent.choose = lambda question, options: self._choose(web, question, options)
        key = self.config.provider
        if key:
            try:
                self._build_provider(key, agent)
            except EireneError:
                pass  # shown as "not connected"; browsing sessions still works
        return web

    def _evict(self) -> None:
        idle = sorted((ws for ws in self.sessions.values() if not ws.running and not ws.pending),
                      key=lambda ws: ws.touched)
        while len(self.sessions) > MAX_OPEN and idle:
            old = idle.pop(0)
            self.sessions.pop(old.id, None)
            self._later(self._close(old))

    @staticmethod
    async def _close(ws: WebSession) -> None:
        try:
            await ws.agent.close()
            ws.agent.session.close()
        except Exception:  # noqa: BLE001 - closing one conversation must not block the rest
            from ..core.logging import ignored
            ignored("web interface: closing a session")

    def _later(self, coroutine) -> None:
        task = asyncio.ensure_future(coroutine)
        self._background.add(task)
        task.add_done_callback(self._background.discard)

    def is_reserved(self, session_id: str) -> bool:
        """Open in a terminal, or working in the background: either way not this page's to drive."""
        return session_id in self.reserved() or session_id in self._background_sessions()

    def _background_sessions(self) -> set[str]:
        """Sessions a background worker owns right now (read at most every couple of seconds)."""
        now = time.monotonic()
        cached = getattr(self, "_bg_cache", None)
        if cached is None or now - cached[0] > 2.0:
            from ..core import background
            cached = (now, background.running_ids())
            self._bg_cache = cached
        return cached[1]

    def is_terminal(self, session_id: str) -> bool:
        return self.terminal is not None and session_id == self.terminal.agent.session.id

    def bridge(self) -> WebSession | None:
        """The terminal's own conversation, shared live: the browser sees and drives the same agent."""
        app = self.terminal
        if app is None:
            return None
        sid = app.agent.session.id
        for key, other in list(self.sessions.items()):
            if other.external is not None and key != sid:
                self.sessions.pop(key, None)
        ws = self.sessions.get(sid)
        if ws is None or ws.external is None:
            ws = WebSession(sid, app.agent, external=app, titled=True)
            self.sessions[sid] = ws
        ws.agent = app.agent
        return ws

    def new(self, workspace: str | None = None) -> WebSession:
        root = Path(workspace).expanduser() if workspace else self.workspace
        session = Session.create(root.resolve())
        ws = self._make(session)
        self.sessions[ws.id] = ws
        self._evict()
        return ws

    def get(self, session_id: str) -> WebSession | None:
        """The session's agent, resuming it from disk if needed; None when it belongs to the terminal."""
        if self.is_terminal(session_id):
            return self.bridge()
        ws = self.sessions.get(session_id)
        if ws is not None and ws.external is not None:
            self.sessions.pop(session_id, None)   # the terminal moved on to another conversation
            ws = None
        if ws is not None:
            ws.touched = time.monotonic()
            return ws
        if self.is_reserved(session_id):
            return None
        session = Session.resume(session_id)
        ws = self._make(session)
        self.sessions[ws.id] = ws
        self._evict()
        return ws

    def listing(self, scope: str = "folder", query: str = "") -> list[dict]:
        wanted = None if scope == "all" else self.workspace
        rows = (search_sessions(query, sandbox=wanted, limit=200) if query.strip()
                else list_sessions(limit=300, sandbox=wanted))
        out = []
        for info in rows:
            if info.get("parent_id"):
                continue  # a subagent's own session
            ws = self.sessions.get(info["id"])
            out.append({"id": info["id"], "name": info.get("name") or "untitled",
                        "mtime": info.get("mtime", 0), "turns": info.get("turns", 0),
                        "workspace": info.get("sandbox", ""),
                        "running": bool(ws and ws.running), "waiting": bool(ws and ws.pending),
                        "terminal": self.is_reserved(info["id"]) or self.is_terminal(info["id"]),
                        
                        "snippets": info.get("snippets", [])})
        return out

    def rename(self, session_id: str, name: str) -> str:
        name = clean_title(name) or name.strip()[:80]
        if not name:
            raise EireneError("a name is needed")
        ws = self.get(session_id)
        if ws is None:
            raise ReadOnly("this session is open in the terminal; rename it there")
        if not ws.agent.session.saved:
            ws.agent.session.name = name
        else:
            ws.agent.session.rename(name)
        ws.titled = True
        return name

    def delete(self, session_id: str) -> None:
        if self.is_reserved(session_id) or self.is_terminal(session_id):
            raise ReadOnly("this session is open in the terminal")
        ws = self.sessions.get(session_id)
        if ws is not None and ws.running:
            raise Busy("stop the running turn first")
        if ws is not None:
            self.sessions.pop(session_id, None)
            self._later(self._close(ws))
        path = paths.sessions_dir() / f"{Path(session_id).name}.jsonl"
        try:
            path.unlink()
        except FileNotFoundError:
            pass
        except OSError as exc:
            raise EireneError(f"cannot delete the session: {exc.strerror}") from exc

    # reading a conversation

    def snapshot(self, session_id: str) -> dict[str, Any]:
        path = paths.sessions_dir() / f"{Path(session_id).name}.jsonl"
        ws = self.get(session_id) if self.is_terminal(session_id) else (
            self.sessions.get(session_id) or (None if self.is_reserved(session_id) else self.get(session_id)))
        records = list(read_records(path)) if path.exists() else []
        messages = replay(records, apply_compaction=False)
        name = ""
        workspace = str(self.workspace)
        for record in records:
            if record.get("t") == "meta":
                name = str(record.get("name") or name)
                workspace = str(record.get("sandbox") or workspace)
            elif record.get("t") == "rename" and record.get("name"):
                name = str(record["name"])
        if ws is not None:
            name = name or ws.agent.session.name
            workspace = str(ws.agent.session.sandbox)
        if not name:
            first = next((m for m in messages if m.get("role") == "user"), None)
            name = " ".join(str(first.get("content", "")).split())[:60] if first else ""
        live: list[dict] = []
        cursor = 0
        if ws is not None:
            cursor = ws.log.next
            if ws.running:
                messages = messages[:ws.turn_base]
                live = [event for _, event in ws.log.since(ws.turn_start)]
        agent = ws.agent if ws is not None else None
        return {
            "id": session_id, "name": name or "New session", "workspace": workspace,
            "items": render.items_from_messages(messages),
            "running": bool(ws and ws.running), "readonly": ws is None,
            "mode": agent.mode.value if agent else self.config.mode,
            "provider": agent.provider_key if agent else self.config.provider or "",
            "model": agent.model if agent else self.config.model or "",
            "ready": bool(agent and agent.ready),
            "live": live, "cursor": cursor,
            "pending": [event for event in live if event.get("t") in ("approval", "choice")
                        and event.get("id") in (ws.pending if ws else {})],
        }

    async def events(self, ws: WebSession, after: int):
        """Server-sent frames from a point in the log, waiting for more."""
        from .http import HEARTBEAT_SECONDS, sse
        index = after
        while True:
            for number, event in ws.log.since(index):
                yield sse(event, event_id=number)
                index = number + 1
            await ws.log.wait(index, HEARTBEAT_SECONDS)
            if ws.log.next <= index:
                yield b": keep-alive\n\n"

    # working

    def _emit(self, ws: WebSession, event: dict) -> None:
        ws.log.append(event)

    emit = _emit

    def spawn(self, coroutine, name: str = "") -> asyncio.Task:
        task = asyncio.ensure_future(coroutine)
        self._background.add(task)
        task.add_done_callback(self._background.discard)
        return task

    def status_soon(self, ws: WebSession) -> None:
        async def tell() -> None:
            self._emit(ws, {"t": "status", **await self.status(ws)})
        self._later(tell())

    def save_config(self) -> None:
        try:
            self.config.save()
        except Exception:  # noqa: BLE001 - the change still applies to this run
            from ..core.logging import ignored
            ignored("web interface: saving the config")

    def attach(self, ws: WebSession, name: str, data: bytes) -> dict:
        """Keep a file the page uploaded, to go with the next message."""
        if len(ws.uploads) >= MAX_DROPPED_FILES:
            raise EireneError(f"attach up to {MAX_DROPPED_FILES} files per message")
        if not data:
            raise EireneError("that file is empty")
        name = "".join(ch for ch in os.path.basename(name.replace("\\", "/")) if ch.isprintable()).strip()[:120]
        item = store_attachment_bytes(name or "file", data, int(self.config.get("max_attachment_bytes", 20_000_000)))
        ws.uploads[item["id"]] = item
        return {key: item[key] for key in ("id", "name", "size", "mime_type")}

    def detach(self, ws: WebSession, attachment_id: str) -> bool:
        return ws.uploads.pop(attachment_id, None) is not None

    async def send(self, ws: WebSession, text: str, mode: str = "", files: list[str] | None = None) -> None:
        text = text.strip()
        items = [ws.uploads[key] for key in dict.fromkeys(files or []) if key in ws.uploads]
        if not text and items:
            text = "Please look at the attached " + ("file." if len(items) == 1 else "files.")
        if not text:
            raise EireneError("write something first")
        if items and text.startswith(("/", "!")):
            raise EireneError("files can only go with a message, not a command")
        if ws.external is not None:
            # The terminal's own conversation: type it there, exactly as if it were typed at the keyboard.
            if not text.startswith(("/", "!")) and not ws.agent.ready:
                raise NotReady("no provider is connected; run /connect in the terminal first")
            if text.startswith("/"):
                from .commands import TERMINAL_ONLY
                word = text[1:].split(None, 1)[0].lower() if text[1:].strip() else ""
                if word in TERMINAL_ONLY:
                    raise EireneError(f"/{word}: {TERMINAL_ONLY[word]}")
            for item in items:
                ws.uploads.pop(item["id"], None)
            ws.external.web_submit(text, items)
            return
        if text.startswith("/"):
            # As in the terminal, a command can run while a turn is working.
            if ws.command is not None and not ws.command.done():
                raise Busy("a command is still running; answer it, or stop it")
            self._command(ws, text)
            return
        if ws.running:
            raise Busy("this session is still working; stop it or wait")
        if text.startswith("!") and user_shell.is_shell(text):
            await self._shell(ws, user_shell.command_of(text))
            return
        if not ws.agent.ready:
            raise NotReady("no provider is connected; run /connect in the terminal first")
        if mode:
            ws.agent.mode = Mode(mode) if mode in Mode._value2member_map_ else ws.agent.mode
        path = ws.agent.session.path
        ws.turn_base = len(replay(list(read_records(path)), apply_compaction=False)) if path.exists() else 0
        ws.turn_start = ws.log.next
        ws.diffs.clear()
        for item in items:
            ws.uploads.pop(item["id"], None)
        ws.task = asyncio.ensure_future(self.drive(ws, text, files=items))

    def _command(self, ws: WebSession, text: str) -> None:
        """A slash command, run by the terminal's own handler against this conversation."""
        from . import commands as web_commands
        app = web_commands.WebApp(self, ws)

        async def run() -> None:
            try:
                await web_commands.run(app, text)
            except asyncio.CancelledError:
                self._emit(ws, {"t": "notice", "text": "stopped", "transient": False, "kind": "warn"})
            except EireneError as exc:
                self._emit(ws, {"t": "notice", "text": exc.user_message(), "transient": False, "kind": "warn"})
            finally:
                for future in list(ws.pending.values()):
                    if not future.done():
                        future.cancel()
                ws.pending.clear()
                self._emit(ws, {"t": "idle"})
                self._emit(ws, {"t": "status", **await self.status(ws)})

        ws.command = asyncio.ensure_future(run())

    async def drive(self, ws: WebSession, text: str, record_text: str | None = None,
                    files: list[dict] | None = None) -> None:
        self._emit(ws, {"t": "user", "text": record_text or text, "files": [item["name"] for item in files or []]})
        self._emit(ws, {"t": "phase", "name": "thinking"})
        encoder = Encoder(ws)
        try:
            options = {"record_text": record_text} if record_text else {}
            if files:
                text = attachment_manifest(text, files)
                options["files"] = files
            async for event in ws.agent.run(text, **options):
                for data in encoder.feed(event):
                    self._emit(ws, data)
        except asyncio.CancelledError:
            ws.agent.session.repair_pending("stopped by the user")
            self._emit(ws, {"t": "notice", "text": "stopped", "transient": False})
            self._emit(ws, {"t": "turn_done", "status": "cancelled", "seconds": 0, "input": 0, "output": 0})
        except Exception as exc:  # noqa: BLE001 - show it in the page, not in a log nobody reads
            text_ = exc.user_message() if isinstance(exc, EireneError) else f"{type(exc).__name__}: {exc}"
            self._emit(ws, {"t": "failed", "text": text_, "kind": ""})
            self._emit(ws, {"t": "turn_done", "status": "failed", "seconds": 0, "input": 0, "output": 0})
        finally:
            for future in list(ws.pending.values()):
                if not future.done():
                    future.cancel()
            ws.pending.clear()
            self._emit(ws, {"t": "idle"})
            self._emit(ws, {"t": "status", **await self.status(ws)})
            self._name_it(ws, record_text or text, encoder.reply)

    def _name_it(self, ws: WebSession, request: str, reply: str) -> None:
        """Let the model title a fresh session, as the terminal does."""
        if ws.titled or not ws.agent.session.saved or not ws.agent.ready:
            return
        ws.titled = True

        async def title() -> None:
            try:
                raw = await asyncio.wait_for(ws.agent.title(request, reply), 60)
            except Exception:  # noqa: BLE001 - a missing title is cosmetic
                return
            clean = clean_title(raw)
            if clean and ws.agent.session.saved:
                ws.agent.session.rename(clean)
                self._emit(ws, {"t": "renamed", "name": clean})

        self._later(title())

    async def stop(self, ws: WebSession) -> bool:
        if not ws.running:
            return False
        if ws.external is not None:
            return ws.external.web_stop()
        jobs = [t for t in (ws.task, ws.command) if t is not None and not t.done()]
        for job in jobs:
            job.cancel()
        await asyncio.gather(*jobs, return_exceptions=True)
        return True

    async def _shell(self, ws: WebSession, command: str) -> None:
        """A command the user typed with "!": run it as they would in a terminal and show the model."""
        ws.turn_base = (len(replay(list(read_records(ws.agent.session.path)), apply_compaction=False))
                        if ws.agent.session.path.exists() else 0)
        ws.turn_start = ws.log.next

        async def run() -> None:
            self._emit(ws, {"t": "shell_start", "command": command})
            code, output, seconds, artifact = await user_shell.execute(
                command, ws.agent.sandbox.root, owner=ws.id,
                on_output=lambda chunk: self._emit(ws, {"t": "shell_output", "chunk": chunk[-2000:]}))
            if not ws.agent.session.name:
                from ..core.session import name_from
                ws.agent.session.name = name_from(command)
            ws.agent.session.add_user(user_shell.format_record(command, code, output, seconds, artifact))
            self._emit(ws, {"t": "shell_end", "command": command,
                            "exit": "killed" if code is None else code,
                            "output": output[:render.OUTPUT_LIMIT], "seconds": round(seconds, 2)})
            self._emit(ws, {"t": "idle"})

        async def guarded() -> None:
            try:
                await run()
            except asyncio.CancelledError:
                self._emit(ws, {"t": "shell_end", "command": command, "exit": "killed", "output": "",
                                "seconds": 0})
                self._emit(ws, {"t": "idle"})

        ws.task = asyncio.ensure_future(guarded())

    # the terminal's turns, shown live in the page

    def theme_changed(self, key: str) -> None:
        """Every open page, whichever conversation it follows, takes the new theme."""
        for ws in list(self.sessions.values()):
            self._emit(ws, {"t": "theme", "key": key})

    def mirror(self, event: dict) -> None:
        ws = self.bridge()
        if ws is not None:
            self._emit(ws, event)

    def mirror_begin(self, shown: str, files: list[str] | None = None) -> None:
        ws = self.bridge()
        if ws is None:
            return
        path = ws.agent.session.path
        ws.turn_base = len(replay(list(read_records(path)), apply_compaction=False)) if path.exists() else 0
        ws.turn_start = ws.log.next
        ws.diffs.clear()
        ws.encoder = Encoder(ws)
        self._emit(ws, {"t": "user", "text": shown, "files": files or []})
        self._emit(ws, {"t": "phase", "name": "thinking"})

    def mirror_event(self, event) -> None:
        ws = self.bridge()
        if ws is None:
            return
        if ws.encoder is None:
            ws.encoder = Encoder(ws)
        for data in ws.encoder.feed(event):
            self._emit(ws, data)

    def mirror_end(self, *, cancelled: bool = False) -> None:
        ws = self.bridge()
        if ws is None:
            return
        if cancelled:
            self._emit(ws, {"t": "notice", "text": "stopped", "transient": False})
            self._emit(ws, {"t": "turn_done", "status": "cancelled", "seconds": 0, "input": 0, "output": 0})
        for future in list(ws.pending.values()):
            if not future.done():
                future.cancel()
        ws.pending.clear()
        ws.encoder = None
        self._emit(ws, {"t": "idle"})
        self.status_soon(ws)

    def approval_event(self, name: str, label: str, preview: str, reason: str) -> dict:
        return {"t": "approval", "name": name, "verb": render.verb(name), "label": label, "preview": preview,
                "reason": reason, "edit": name in agent_mod.CHANGE_TOOLS, "shell": name in render.SHELL_TOOLS}

    async def ask_both(self, event: dict, here) -> Any:
        """Ask in the terminal and in the page at once; the first answer wins and closes the other."""
        ws = self.bridge()
        local = asyncio.ensure_future(here)
        remote = asyncio.ensure_future(self._ask(ws, event))
        try:
            await asyncio.wait({local, remote}, return_when=asyncio.FIRST_COMPLETED)
        except asyncio.CancelledError:
            local.cancel()
            remote.cancel()
            await asyncio.gather(local, remote, return_exceptions=True)
            raise
        winner = local if local.done() else remote
        loser = remote if winner is local else local
        loser.cancel()
        await asyncio.gather(loser, return_exceptions=True)
        return winner.result()

    # decisions the agent waits for

    async def _approve(self, ws: WebSession, name: str, label: str, preview: str, reason: str) -> str:
        return await self._ask(ws, {"t": "approval", "name": name, "verb": render.verb(name),
                                    "label": label, "preview": preview, "reason": reason,
                                    "edit": name in agent_mod.CHANGE_TOOLS, "shell": name in render.SHELL_TOOLS})

    async def _choose(self, ws: WebSession, question: str, options: list) -> str | None:
        answer = await self._ask(ws, {"t": "choice", "question": question,
                                      "options": [str(option) for option in options]})
        return answer or None

    async def _ask(self, ws: WebSession, event: dict) -> str:
        return (await self.ask(ws, event))[1]

    async def ask(self, ws: WebSession, event: dict) -> tuple[int, str]:
        """Show the page a question and wait for its answer: (tab, value)."""
        key = uuid.uuid4().hex[:12]
        future = asyncio.get_running_loop().create_future()
        ws.pending[key] = future
        self._emit(ws, {**event, "id": key})
        try:
            return await future
        finally:
            ws.pending.pop(key, None)
            self._emit(ws, {"t": "decided", "id": key})

    def answer(self, session_id: str, key: str, value: str, tab: int = 0) -> bool:
        ws = self.sessions.get(session_id)
        future = ws.pending.get(key) if ws else None
        if future is None or future.done():
            return False
        future.set_result((tab, value))
        return True

    def clear(self, ws: WebSession) -> None:
        """/clear: forget this conversation, as the terminal does."""
        from ..core import plans as plan_mod
        from ..core.usage import Usage
        agent = ws.agent
        agent.session.clear()
        agent.always.clear()
        agent.usage = Usage()
        plan_mod.clear(agent.sandbox.root, agent.session.id)
        ws.titled = False
        ws.log.append({"t": "cleared"})
        self.status_soon(ws)

    def aside(self, ws: WebSession, question: str) -> None:
        """/btw: a side answer that is not saved to the conversation."""
        async def run() -> None:
            self._emit(ws, {"t": "aside_start", "question": question})
            try:
                async for chunk in ws.agent.aside(question):
                    self._emit(ws, {"t": "aside", "text": chunk})
                self._emit(ws, {"t": "aside_end"})
            except asyncio.CancelledError:
                self._emit(ws, {"t": "aside_end", "error": "stopped"})
                raise
            except Exception as exc:  # noqa: BLE001
                message = exc.user_message() if isinstance(exc, EireneError) else f"{type(exc).__name__}: {exc}"
                self._emit(ws, {"t": "aside_end", "error": message})

        self.spawn(run(), "btw")

    # facts for the footer and pickers

    async def status(self, ws: WebSession) -> dict[str, Any]:
        agent = ws.agent
        try:
            used, limit = agent.context_usage()
        except Exception:  # noqa: BLE001
            used, limit = 0, 0
        cost = agent.usage.estimated_cost(self.config.get("model_costs", {}))
        git = await self.git(agent.sandbox.root)
        return {"mode": agent.mode.value, "mode_label": MODE_NAMES.get(agent.mode.value, agent.mode.value),
                "provider": agent.provider_key, "model": agent.model, "ready": agent.ready,
                "ctx": round(100 * used / limit) if limit else None, "ctx_used": used, "ctx_limit": limit,
                "cost": None if cost is None else round(cost, 4),
                "tokens": agent.usage.input_tokens + agent.usage.output_tokens,
                "branch": git.get("branch", ""), "changed": git.get("changed", 0)}

    async def git(self, root: Path) -> dict[str, Any]:
        key = str(root)
        cached = self._git.get(key)
        if cached and time.monotonic() - cached[0] < 2.0:
            return cached[1]
        info: dict[str, Any] = {}

        async def run(*args: str) -> str:
            process = await asyncio.create_subprocess_exec(
                "git", "-C", key, *args, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
                stdin=asyncio.subprocess.DEVNULL)
            try:
                out, _ = await asyncio.wait_for(process.communicate(), GIT_TIMEOUT)
            except asyncio.TimeoutError:
                process.kill()
                return ""
            return out.decode("utf-8", "replace") if process.returncode == 0 else ""

        try:
            top = (await run("rev-parse", "--show-toplevel")).strip()
            # Only a project's own repository counts: not "no repository", and not a repository
            # that happens to enclose it, such as dotfiles kept in the home folder.
            ours = bool(top) and _is_project_repo(Path(top), root)
            # symbolic-ref also answers in a repository that has no commit yet.
            branch = (await run("symbolic-ref", "--short", "-q", "HEAD")).strip() if ours else ""
            if ours and not branch:
                branch = "(detached)"
            if branch:
                info["branch"] = branch
                changed = [line for line in (await run("status", "--porcelain")).splitlines() if line.strip()]
                info["changed"] = len(changed)
        except (OSError, FileNotFoundError):
            pass
        self._git[key] = (time.monotonic(), info)
        return info

    async def models(self, provider_key: str) -> list[str]:
        cached = self._models.get(provider_key)
        if cached and time.monotonic() - cached[0] < 60:
            return cached[1]
        from ..providers import registry
        provider = registry.build(provider_key, self.config)
        try:
            names = await asyncio.wait_for(provider.models(), 12)
        finally:
            await provider.close()
        self._models[provider_key] = (time.monotonic(), names)
        return names

    def providers(self) -> list[dict]:
        from ..providers import registry
        rows = []
        saved = self.config.data.get("providers") or {}
        # A connection counts once something is saved for it; an empty entry is only a placeholder.
        configured = {key for key, entry in saved.items() if entry} | ({self.config.provider} if self.config.provider else set())
        for key in registry.ORDER:
            spec = registry.SPECS[key]
            if key in configured and registry.available(key):
                rows.append({"key": key, "label": spec.label, "model": self.config.provider_config(key).get("model", "")})
        return rows

    def set_model(self, ws: WebSession, provider_key: str, model: str) -> None:
        if ws.running:
            raise Busy("wait for the current turn to finish")
        from ..providers import registry
        provider_key = registry.resolve_alias(provider_key)
        if provider_key != ws.agent.provider_key:
            ws.agent.use(registry.build(provider_key, ws.agent.config), provider_key, model)
        else:
            ws.agent.use(ws.agent.provider, provider_key, model)
        if ws.external is not None:
            ws.external.refresh_mode_line()

    def set_mode(self, ws: WebSession, mode: str) -> None:
        if mode not in Mode._value2member_map_:
            raise EireneError(f"unknown mode '{mode}'")
        ws.agent.mode = Mode(mode)
        if ws.external is not None:
            ws.external.refresh_mode_line()

    async def compact(self, ws: WebSession) -> dict[str, int]:
        from ..core.compact import compact
        if ws.running:
            raise Busy("wait for the current turn to finish")
        if not ws.agent.ready:
            raise NotReady("no provider is connected")
        hard, budget = await ws.agent.compaction_budget()
        if budget <= 0:
            raise ProviderError("instructions and tools leave no room in this model's context")
        before, after, _ = await compact(ws.agent.session, ws.agent.provider, ws.agent.model,
                                         target_tokens=ws.agent.compaction_target(budget),
                                         context_tokens=hard or None)
        self._emit(ws, {"t": "notice", "text": f"context compacted: ~{before:,} → ~{after:,} tokens",
                        "transient": False})
        return {"before": before, "after": after}

    def settings(self) -> dict[str, Any]:
        from ..core import paths as data_paths
        from . import settings as web_settings
        return {"settings": web_settings.describe(self.config),
                "about": {"config_file": str(self.config.path), "data_directory": str(data_paths.home()),
                          "workspace": str(self.workspace)}}

    def change_setting(self, key: str, value: Any) -> Any:
        """Change one setting in Eirene's own config, for this run and for the file."""
        from ..ui.theme import THEMES
        from . import settings as web_settings
        try:
            stored = web_settings.clean(key, value, set(THEMES))
        except web_settings.BadSetting as exc:
            raise EireneError(str(exc)) from exc
        self.config.set(key, stored)
        self.save_config()
        if key == "theme":
            if self.terminal is not None:
                self.terminal.theme = THEMES[stored].name   # the terminal restyles at once
                self.terminal.refresh(layout=True)
            self.theme_changed(stored)
        # Conversations already open keep working with what they were given, except for the
        # settings that are meant to apply as they go.
        for ws in self.sessions.values():
            if key in ("fast_mode", "auto_compact", "context_warning", "max_iterations", "max_tokens",
                       "shell_timeout", "request_timeout", "retry_attempts", "local_tier"):
                ws.agent.config.set(key, stored)
                if key == "fast_mode":
                    ws.agent.set_fast(bool(stored))
        return stored

    async def files(self, root: Path, query: str) -> list[str]:
        key = str(root)
        cached = self._files.get(key)
        if not cached or time.monotonic() - cached[0] > 15:
            names = await asyncio.to_thread(_list_files, root)
            self._files[key] = (time.monotonic(), names)
        else:
            names = cached[1]
        needle = query.lower().strip()
        if not needle:
            return names[:30]
        starts = [n for n in names if n.lower().startswith(needle) or Path(n).name.lower().startswith(needle)]
        inside = [n for n in names if needle in n.lower() and n not in starts]
        return (starts + inside)[:30]

    # shutdown

    async def close(self) -> None:
        jobs = [t for ws in self.sessions.values() for t in (ws.task, ws.command) if t is not None]
        for job in jobs:
            if not job.done():
                job.cancel()
        await asyncio.gather(*jobs, return_exceptions=True)
        for ws in list(self.sessions.values()):
            await self._close(ws)
        self.sessions.clear()
        for task in list(self._background):
            task.cancel()


def _is_project_repo(top: Path, root: Path) -> bool:
    """Whether the repository at `top` is this folder's own, not one far above it."""
    try:
        top, root = top.resolve(), root.resolve()
        home = Path.home().resolve()
    except OSError:
        return False
    if top == root:
        return True
    # A repository that merely contains the folder counts only if it is a project. The home
    # folder (where people keep dotfiles) and anything above it are not.
    return not (top == home or home.is_relative_to(top))


def _list_files(root: Path, limit: int = 20000) -> list[str]:
    """Workspace files for "@" completion: what git tracks, or a walk that skips build folders."""
    import subprocess
    try:
        result = subprocess.run(["git", "-C", str(root), "ls-files", "--cached", "--others", "--exclude-standard"],
                                capture_output=True, text=True, timeout=GIT_TIMEOUT, check=False)
        if result.returncode == 0 and result.stdout.strip():
            return [line for line in result.stdout.splitlines() if line][:limit]
    except (OSError, subprocess.TimeoutExpired):
        pass
    found: list[str] = []
    for folder, dirs, names in os.walk(root):
        dirs[:] = [d for d in dirs if d not in SKIP_DIRS and not d.startswith(".")]
        for name in names:
            found.append(os.path.relpath(os.path.join(folder, name), root).replace(os.sep, "/"))
            if len(found) >= limit:
                return sorted(found)
    return sorted(found)
