"""Adapt Python Eirene commands and tools to the Rust terminal and CLI."""

import asyncio
import contextlib
import hashlib
import json
import os
import re
import sys
import uuid
from pathlib import Path
from types import SimpleNamespace


def hook_state_path(request):
    if not request.get("hook_state_dir"):
        return None
    directory = Path(request["hook_state_dir"])
    key = hashlib.sha256(request["session"].encode()).hexdigest()
    return directory / (key + ".json")


def load_hook_state(runtime, request):
    path = hook_state_path(request)
    if path is None or not path.is_file():
        return
    try:
        state = json.loads(path.read_text(encoding="utf-8"))
        runtime.started.update(state["started"])
        runtime.failed.update(tuple(pair) for pair in state["failed"])
        runtime.context.update((tuple(key), text) for key, text in state["context"])
        runtime.ponytail_mode = state["ponytail_mode"]
    except (OSError, ValueError, TypeError, KeyError):
        pass


def save_hook_state(runtime, request):
    path = hook_state_path(request)
    if path is None:
        return
    if not (runtime.started or runtime.failed or runtime.context or path.is_file()):
        return
    path.parent.mkdir(mode=0o700, exist_ok=True)
    temporary = path.with_suffix("." + uuid.uuid4().hex)
    try:
        temporary.write_text(json.dumps({
            "started": sorted(runtime.started),
            "failed": sorted(runtime.failed),
            "context": list(runtime.context.items()),
            "ponytail_mode": runtime.ponytail_mode,
        }), encoding="utf-8")
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


async def run(protocol):
    reader = asyncio.StreamReader(limit=16 * 1024 * 1024)
    await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer
    )
    request = json.loads(await reader.readline())
    # Bundled source is optional when Eirene is installed in this interpreter.
    source = Path(sys.argv[1])
    if (source / "eirene" / "commands" / "mcp.py").is_file():
        sys.path.insert(0, str(source))

    def emit(kind, **fields):
        print(json.dumps({"kind": kind, **fields}), file=protocol, flush=True)

    if "composer_paste" in request:
        composer_paste(request, emit)
        return

    if request.get("runtime"):
        await runtime(request, reader, emit)
        return

    from importlib import import_module

    name = request.get("command", "mcp")
    bridged_commands = {"mcp", "skills", "plugins"}
    command = import_module("eirene.commands." + name).run if name in bridged_commands else None
    from eirene.core.config import Config
    from eirene.core.errors import CommandError, EireneError
    from eirene.core.text import safe_text

    choices = list(request.get("choices", []))
    inputs = list(request.get("inputs", []))
    headless = request.get("headless", False)
    answers = asyncio.Queue()
    context = request.get("context", {})
    async def answer(kind, **fields):
        emit(kind, **fields)
        return await answers.get()

    class CommandAgent:
        mode = SimpleNamespace(value=request["mode"])

        def __init__(self, config):
            self.config = config
            self.provider_key = context.get("provider") or config.get("provider")
            self.model = context.get("model") or config.get("model")
            self.always = {"session_edits"} if context.get("session_edits") else set()

        async def close_mcp(self):
            # Each turn owns and closes its MCP manager. Background processes
            # can outlive that turn, so tell their workers to revoke them too.
            directory = request.get("process_menu")
            if not directory:
                return

            async def stop_worker(path):
                try:
                    reader, writer = await asyncio.open_unix_connection(path)
                except (FileNotFoundError, ConnectionRefusedError):
                    return
                try:
                    writer.write(b'{"action":"stop-all"}\n')
                    await writer.drain()
                    if json.loads(await reader.readline()) is not True:
                        raise ValueError("background worker did not confirm shutdown")
                finally:
                    writer.close()
                    await writer.wait_closed()

            try:
                async with asyncio.timeout(15):
                    await asyncio.gather(*(stop_worker(path) for path in Path(directory).glob("*.sock")))
            except (OSError, ValueError, TimeoutError) as error:
                raise CommandError(f"could not stop managed background processes: {error}") from error

        mcp = property(lambda self: SimpleNamespace(close=self.close_mcp))
        _tool_cache = {}

        def reload_skills(self):
            from eirene.core import skills
            return skills.apply_config(skills.discover(), self.config)

    class App:
        config = Config.load(Path(request["config"]))
        sandbox = SimpleNamespace(root=Path(request["workspace"]))
        agent = CommandAgent(config)
        theme = "textual-dark"

        def __init__(self):
            if context.get("full_access"):
                self.config.set("permissions", "full-access")
            self.sandbox.full_access = bool(context.get("full_access"))

        def popup(self, body):
            if headless:
                self.say(body.plain)
            else:
                lines = body.plain.splitlines()
                text = "\n".join(line.removeprefix("│ ").removesuffix(" │").rstrip()
                                 for line in lines[1:-1] if not line.startswith("├"))
                emit("popup", title="Sandbox", text=safe_text(text))

        def say(self, text, level="info"):
            emit("notice", text=safe_text(str(text)), warning=level in {"warn", "fail"})

        def _save_config(self):
            try:
                self.config.save()
            except EireneError as error:
                self.say(error.user_message(), "warn")

        async def show(self, body):
            self.say(body.plain)

        async def ask_tabs(self, title, tabs, *, tab=0, selected=""):
            while True:
                label, entries, *headers = tabs[tab]
                rows = [(f"tab:{index}", entry[0], "switch tab")
                        for index, entry in enumerate(tabs) if index != tab]
                footer = " · ".join(label for label, _ in headers[0] if label) if headers else ""
                choice = await self.ask_choice(f"{title} — {label}", [*entries, *rows],
                                               selected=selected, footer=footer)
                if choice and choice.startswith("tab:"):
                    tab = int(choice.removeprefix("tab:"))
                    selected = ""
                    continue
                return tab, choice

        async def ask_choice(self, title, options, *, selected="", footer="", right_hint=False):
            if not headless:
                return await answer("choice", title=title, options=options, selected=selected, footer=footer)
            if choices:
                choice = choices.pop(0)
                if choice not in {str(row[0]) for row in options}:
                    raise CommandError(f"invalid --choice {choice!r} for {title}")
                return choice
            emit("data", data=[dict(key=row[0], label=row[1], details=list(row[2:])) for row in options])
            self.say(title + "\n" + "\n".join(
                "  " + " — ".join(str(part) for part in row if part) for row in options
            ))
            if any(row[0] in {"yes", "replace", "forget"} for row in options):
                raise CommandError("an explicit --choice KEY is required for this action")
            return None

        async def ask_text(self, title, secret=False):
            if not headless:
                return await answer("text", title=title, secret=secret)
            if secret:
                raise CommandError("configure credentials beforehand; headless commands do not read secrets")
            if not inputs:
                raise CommandError(f"{title}: supply --command-input TEXT")
            return inputs.pop(0)

    def emit_catalog(config):
        from eirene.commands import plugin_commands
        entries = [[f"/{entry.name}", safe_text(entry.summary)]
                   for entry in plugin_commands.commands(config) if not entry.hidden]
        emit("data", data=dict(skill_catalog=entries))

    async def dispatch():
        try:
            app = App()
            if name == "skill-catalog":
                emit_catalog(app.config)
            elif command is not None:
                await command(app, request["args"])
                if name in {"skills", "plugins"} and not headless:
                    emit_catalog(app.config)
            else:
                from eirene.commands import plugin_commands
                from eirene.core.modes import Mode

                typed, _, args = request["args"].partition(" ")
                typed = typed.removeprefix("/").lower()
                resolved = next((entry for entry in plugin_commands.commands(app.config)
                                 if entry.name == typed), None)
                if not resolved:
                    app.say(plugin_commands.inactive_hint(typed, app.config)
                            or f"Unknown command {request['args']}")
                else:
                    from eirene.core.plugin_runtime import PluginRuntime
                    from eirene.tools.sandbox import Sandbox

                    app.agent.mode = Mode(request["mode"])
                    app.sandbox = Sandbox(Path(request["workspace"]))
                    app.sandbox.full_access = bool(context.get("full_access"))
                    app.agent.plugin_runtime = PluginRuntime(request["session"])
                    load_hook_state(app.agent.plugin_runtime, request)
                    async def echo_user(text):
                        pass
                    async def run_turn(instruction, *, record_text):
                        emit("data", data=dict(skill_prompt=instruction, record_text=record_text))
                    def spawn(coroutine, **kwargs):
                        return asyncio.create_task(coroutine)
                    app.echo_user, app._run_turn, app.spawn = echo_user, run_turn, spawn
                    try:
                        await resolved.handler(app, args)
                        if getattr(app, "turn", None):
                            await app.turn
                    finally:
                        save_hook_state(app.agent.plugin_runtime, request)
            if choices or inputs:
                raise CommandError("unused --choice or --command-input arguments")
        except EireneError as error:
            emit("error", text=safe_text(error.user_message()))
        except ValueError as error:
            emit("error", text=safe_text(str(error)))

    async def control(task):
        while line := await reader.readline():
            reply = json.loads(line)
            if reply.get("cancel"):
                break
            await answers.put(reply["answer"])
        task.cancel()

    task = asyncio.create_task(dispatch())
    controller = None if headless else asyncio.create_task(control(task))
    try:
        await task
    except asyncio.CancelledError:
        emit("notice", text="cancelled", warning=False)
    finally:
        if controller:
            controller.cancel()
            await asyncio.gather(controller, return_exceptions=True)



def composer_paste(request, emit):
    from eirene.core.attachments import (
        DEFAULT_ATTACHMENT_BYTES, dropped_paths, store_attachment, store_attachment_bytes,
    )
    from eirene.core.config import Config
    from eirene.core.errors import EireneError
    from eirene.core.text import safe_text
    from eirene.ui import clipboard
    from eirene.ui.terminal import remote_session
    import os

    limit = int(Config.load(Path(request["config"])).get("max_attachment_bytes", DEFAULT_ATTACHMENT_BYTES))
    remaining = request["remaining"]
    text = request["composer_paste"]
    files, warnings = [], []
    try:
        if text is None:
            image = clipboard.read_image()
            if image:
                if remaining > 0:
                    files.append(store_attachment_bytes(image.filename, image.data, limit))
                else:
                    warnings.append("attach up to 10 files per message")
            elif not remote_session():
                for command in (
                    ["pbpaste"] if sys.platform == "darwin" else None,
                    ["wl-paste", "--no-newline", "--type", "text"] if os.environ.get("WAYLAND_DISPLAY") else None,
                    ["xclip", "-selection", "clipboard", "-t", "UTF8_STRING", "-o"] if os.environ.get("DISPLAY") else None,
                ):
                    if command and (data := clipboard._run(command)):
                        text = data.decode("utf-8", "replace")
                        break
        else:
            paths = dropped_paths(text, Path(request["workspace"]))
            if paths:
                text = None
                if len(paths) > remaining:
                    warnings.append("attach up to 10 files per message")
                for path in paths[:remaining]:
                    try:
                        files.append(store_attachment(path, limit))
                    except EireneError as error:
                        warnings.append(safe_text(error.user_message()))
    except EireneError as error:
        warnings.append(safe_text(error.user_message()))
    emit("data", data=dict(files=files, warnings=warnings, text=text))

async def runtime(request, reader, emit):
    from eirene.core import checkpoints
    from eirene.core.attachments import attachment_manifest
    from eirene.core.errors import EireneError, ProviderError, ToolError
    from eirene.core.agent import Agent, Notice, ToolFinished, ToolOutput, ToolPreview, ToolStarted
    from eirene.core.config import Config
    from eirene.core.modes import ALLOW, ASK, BLOCK, Mode
    from eirene.core.session import Session
    from eirene.core.text import safe_text
    from eirene.providers.base import ToolCall
    from eirene.providers import registry as providers
    from eirene.tools import processes, shell
    from eirene.tools.registry import CHAT_OPTION, may_change_files
    from eirene.app_turn import HIDDEN_TOOLS, PLAN_TOOLS, SHELL_TOOLS
    from eirene.core.agent import CHANGE_TOOLS
    from eirene.ui import art
    from eirene.ui.chat import ChangeBlock, CommandBlock, ToolBlock, tool_kind
    from eirene.ui.diff import ChangeView, _without_background, parse as parse_diff
    from rich.console import Console
    from rich.text import Span
    from eirene.ui.permission import CHOICES, ONCE_ONLY
    from eirene.tools.sandbox import Sandbox

    config = Config.load(Path(request["config"]))
    if request.get("full_access"):
        config.set("permissions", "full-access")
    workspace = Path(request["workspace"])
    class RuntimeSession(Session):
        def start(self):
            # Rust owns the lock and writes the shared transcript.
            pass

    class RuntimeAgent(Agent):
        def _decide(self, call, kind, is_mcp):
            verdict, reason, escape, paths, unrestricted = super()._decide(call, kind, is_mcp)
            if verdict != BLOCK:
                if self.mode is Mode.AUTO and verdict == ASK:
                    verdict = BLOCK
                    reason = f"{reason}; approve host access in another mode"
                elif self.mode is Mode.MANUAL and verdict == ALLOW:
                    verdict = ASK
                elif self.mode is Mode.ACCEPT and verdict == ALLOW and may_change_files(call.name, call.arguments):
                    verdict = ASK
                    reason = "this command can create, change or delete files"
            return verdict, reason, escape, paths, unrestricted

    session = RuntimeSession(request["session"], workspace, Path(request["config"]))
    session.file_attachments = {item["id"]: item for item in request.get("files", [])
                                if all(key in item for key in ("name", "mime_type", "size"))}
    agent = RuntimeAgent(session, config, Sandbox(workspace))
    agent.mode = Mode(request["mode"])
    agent.provider = SimpleNamespace(supports_tools=True)
    agent.model = request["model"]
    agent.provider_key = request["provider"]
    agent.reload_skills()
    if not request["interactive"]:
        agent.mode = Mode.PLAN
        agent.mcp_servers = frozenset()
    elif agent.mode is Mode.AUTO:
        from eirene.core.plugins import merged_mcp_servers
        agent.mcp_servers = frozenset(merged_mcp_servers(config))
    pending = asyncio.Queue()

    async def question(title, options):
        emit("data", data={"question": safe_text(title), "options": [*options, "chat about this"]})
        answer = (await pending.get()).get("answer")
        return CHAT_OPTION if answer == "chat about this" else answer

    art.set_accessible(bool(config.get("accessible_icons", False)))

    class Capture:
        def update(self, content):
            self.body = content.plain

    class CapturedTool(Capture, ToolBlock):
        presentation_group = None

        @property
        def group(self):
            return self.presentation_group

    columns = 100

    class CapturedCommand(Capture, CommandBlock):
        @property
        def content_size(self):
            return SimpleNamespace(width=columns)

    diff_console = Console(force_terminal=True, color_system="truecolor")

    def highlight_change(change):
        view = ChangeView(change)
        for row in change.rows:
            row.text = safe_text(row.text).expandtabs(4)
        # Lex each version separately so multiline tokens stay on their side.
        codes = [None] * len(change.rows)
        for excluded in ("+", "-"):
            indexes = [index for index, row in enumerate(change.rows) if row.sign != excluded]
            if not indexes:
                continue
            source = "\n".join(change.rows[index].text for index in indexes)
            highlighted = view.syntax.highlight(source)
            for index, line in zip(indexes, highlighted.split("\n", allow_blank=True)):
                line.style = _without_background(line.style)
                line.spans = [Span(span.start, span.end, _without_background(span.style))
                              for span in line.spans]
                codes[index] = line
        view._codes = [code if code is not None else view._code(row.text)
                       for code, row in zip(codes, change.rows)]
        return view

    def diff_row(line, sign):
        spans = []
        offset = 0
        for segment in line.render(diff_console):
            end = offset + len(segment.text.encode("utf-8"))
            style = segment.style
            if style and offset < end:
                color = style.color.get_truecolor() if style.color and not style.color.is_default else None
                if color:
                    color = (color.red << 16) | (color.green << 8) | color.blue
                attribute = ("underline" if style.underline else "bold" if style.bold
                             else "dim" if style.dim else "italic" if style.italic else "")
                if color is not None or attribute:
                    spans.append([offset, end, color, attribute])
            offset = end
        return {"sign": sign, "spans": spans}

    class CapturedChange(Capture, ChangeBlock):
        def flush(self):
            if not hasattr(self, "views"):
                headers = list(re.finditer(r"(?m)^--- (.+)\n\+\+\+ \1\n(?=@@ )", self.diff_text))
                if len(headers) > 1:
                    ends = [header.start() for header in headers[1:]] + [len(self.diff_text)]
                    changes = [parse_diff(safe_text(header[1]), self.diff_text[header.start():end])
                               for header, end in zip(headers, ends)]
                else:
                    changes = [self.change]
                self.views = [highlight_change(change) for change in changes]
            self.views[-1].note = self._note()
            body = []
            self.diff_rows = []
            for view in self.views:
                if body:
                    body.append("")
                    self.diff_rows.append({"sign": " ", "spans": []})
                for index, line in enumerate(view.lines(0)):
                    rows = view.change.rows
                    sign = rows[index - 2].sign if 2 <= index < 2 + len(rows) else " "
                    body.append(line.plain)
                    self.diff_rows.append(diff_row(line, sign))
            self.body = "\n".join(body)

    def render_card(card):
        def draw():
            card.flush()
            collapsed = card.body
            expanded = None
            if isinstance(card, CommandBlock) or getattr(card, "hide_output", False):
                card.expanded = True
                card.flush()
                expanded = card.body
                card.expanded = False
            return {"collapsed": collapsed, "expanded": expanded}

        view = draw()
        if isinstance(card, CapturedChange):
            view["diff_rows"] = card.diff_rows
        if getattr(card, "explore", False):
            group = SimpleNamespace(first_row=card, refresh_header=lambda: None)
            card.presentation_group = group
            view["first"] = draw()
            group.first_row = None
            view["following"] = draw()
            card.presentation_group = None
            view["group_kind"] = tool_kind(card.tool)
        return view

    async def approve(name, label, preview, reason):
        repeated = label == name or (name.startswith("mcp__") and
            label.replace("__", "_").casefold() == name.replace("__", "_").casefold())
        title = name if not label or repeated else f"{name} {label}"
        if name == "run_command":
            title = f"run {label}"
        elif name == "request_full_access":
            title = "allow full host access for this response"
        choices = CHOICES
        if name in CHANGE_TOOLS:
            choices = [("yes", "yes"), ("always", "allow edits for this session"), ("no", "no, stop here")]
        elif name in ONCE_ONLY:
            choices = [choice for choice in choices if choice[0] != "always"]
        emit("data", data={"approval": {"title": safe_text(title), "reason": safe_text(reason),
             "icon": art.permission_icon(name), "tool": name, "choices": choices}})
        return (await pending.get()).get("answer") or "no"

    if request["interactive"]:
        agent.approve = approve
        agent.choose = question

    async def serve():
        nonlocal columns
        async for notice in agent._prepare_mcp():
            emit("notice", text=notice.text, warning=False)
        if agent.mcp_servers is None:
            for error in agent.mcp.errors:
                emit("notice", text=safe_text(str(error)), warning=True)
        load_hook_state(agent.plugin_runtime, request)
        if agent.mode is not Mode.PLAN:
            try:
                notices = await agent.plugin_runtime.submit(
                    request.get("prompt", ""), agent.sandbox, config)
                for notice in notices:
                    emit("notice", text=safe_text(notice), warning=False)
            except ToolError as error:
                emit("data", data={"hook_blocked": safe_text(error.user_message())})
                return
            finally:
                save_hook_state(agent.plugin_runtime, request)
            checkpoints.begin(agent.checkpoint_scope)
        unsupported = set() if session.file_attachments else {"read_attachment"}
        try:
            providers.spec(agent.provider_key)
        except ProviderError:
            unsupported.add("delegate_tasks")
        catalog = [spec for spec in agent.tool_specs() if spec["name"] not in unsupported]
        files = attachment_manifest("", list(session.file_attachments.values()))
        session.add_user("")
        agent._sync_session_state()
        state = session.messages[-1].get("state_text", "")
        if agent.mode is Mode.MANUAL:
            state += "\nManual mode asks before each tool call unless the user has explicitly granted standing approval."
        elif agent.mode is Mode.AUTO:
            state += "\nAuto mode does not prompt for execution approval. Use sandboxed tools and enabled MCP servers. Host actions that require approval are blocked."
        elif agent.mode is Mode.PLAN:
            state += "\nDevelop a project plan using read-only exploration. Record the plan with the plan tool. Leave implementation for a later mode."
        emit("data", data={"tools": catalog, "system": agent.system_prompt() + "\n\n" + state, "files": files})
        available = {spec["name"] for spec in catalog}
        while True:
            call = await pending.get()
            if call.get("background_completions"):
                items = processes.pending(workspace, session.id)
                if items and all(item.running for item in items):
                    emit("data", data={"background_idle": True})
                    waiters = [asyncio.create_task(item.done.wait()) for item in items]
                    try:
                        await asyncio.wait(waiters, return_when=asyncio.FIRST_COMPLETED)
                    finally:
                        for waiter in waiters:
                            waiter.cancel()
                        await asyncio.gather(*waiters, return_exceptions=True)
                completion = []
                before = len(agent.session.messages)
                async for event in agent._background_completions():
                    card = CapturedCommand("run_command", safe_text(event.label))
                    card.finish(event.result, event.is_error, event.seconds)
                    card.artifact_id = event.artifact_id
                    completion.append(dict(id=event.id, label=safe_text(event.label),
                                           result=event.result, error=event.is_error,
                                           seconds=event.seconds, artifact_id=event.artifact_id,
                                           **render_card(card)))
                del agent.session.messages[before:]
                emit("data", data={"background_completions": completion})
                continue
            columns = call.get("columns", 100)
            name = call["name"]
            if name not in available:
                emit("data", data={"result": "Tool unavailable", "error": True})
                continue
            tool = ToolCall(call["id"], name, call["arguments"])
            label = name
            seconds = 0.0
            card = None
            hidden = name in HIDDEN_TOOLS or name in PLAN_TOOLS
            stopped = False
            async for event in agent._handle(tool):
                if isinstance(event, (ToolStarted, ToolPreview, ToolFinished)):
                    label = safe_text(event.label) or name
                if isinstance(event, ToolPreview) and not hidden:
                    try:
                        action = "Update" if agent.sandbox.resolve(label).exists() else "Create"
                    except EireneError:
                        action = "Update"
                    card = CapturedChange(label, event.diff, action)
                    emit("data", data={"activity": "preview", "label": label, **render_card(card)})
                elif isinstance(event, ToolStarted) and not hidden:
                    if card is None:
                        card_type = CapturedCommand if name in SHELL_TOOLS else CapturedTool
                        card = card_type(name, label)
                    emit("data", data={"activity": "started", "label": label, **render_card(card)})
                elif isinstance(event, ToolFinished):
                    seconds = round(event.seconds, 3)
                    if not hidden and not event.reused:
                        if card is None:
                            card_type = CapturedCommand if name in SHELL_TOOLS else CapturedTool
                            card = card_type(name, label)
                        card.finish(event.result, event.is_error, event.seconds)
                        card.artifact_id = event.artifact_id
                elif isinstance(event, ToolOutput) and card is not None:
                    if event.artifact_id:
                        card.artifact_id = event.artifact_id
                    if event.chunk:
                        card.feed(event.chunk)
                        emit("data", data={"activity": "output", "label": label, **render_card(card)})
                elif isinstance(event, Notice):
                    if event.text in ("\x00abort", "\x00blocked"):
                        stopped = True
                    elif not event.transient:
                        emit("notice", text=safe_text(event.text), warning=False)
            result = next((message for message in reversed(session.messages)
                           if message.get("tool_call_id") == tool.id),
                          {"content": "Tool finished without a result", "is_error": True})
            image = (session.messages[-1].get("attachments", [None])[0]
                     if name in {"read_image", "read_attachment"} else None)
            emit("data", data={"result": result["content"], "image": image, "error": result.get("is_error", False),
                               "artifact_id": result.get("artifact_id", ""), "label": label, "seconds": seconds, "stopped": stopped,
                               **(render_card(card) if card is not None else {})})

    keep_processes = False
    parent_pid = os.getppid()

    async def read():
        nonlocal keep_processes
        while line := await reader.readline():
            message = json.loads(line)
            if message.get("keep_processes"):
                keep_processes = True
            else:
                await pending.put(message)

    async def process_request(client, writer):
        try:
            request = json.loads(await asyncio.wait_for(client.readline(), 1))
            action = request.get("action")
            if action == "list":
                result = [(safe_text(label), "view:" + key) for label, key in processes.running()]
                result += [(safe_text(label), "foreground:" + key) for label, key in shell.active()]
            elif action == "summary":
                import time
                result = []
                for _, key in processes.running():
                    item = processes._get(key)
                    command = " ".join(safe_text(item.command).split())[:48]
                    elapsed = time.monotonic() - item.started
                    deadline = f" / {item.deadline - item.started:.0f}s" if item.deadline else ""
                    result.append(f"{command} {elapsed:.0f}s{deadline}")
            elif action == "stop-all":
                await processes.stop_all()
                result = True
            elif action == "foreground":
                result = await shell.stop_active(request.get("id", ""))
            else:
                item = processes._get(request.get("id", ""))
                if action == "stop":
                    asyncio.create_task(processes.stop(item.id))
                result = dict(command=safe_text(item.command), state=item.state,
                              output=safe_text(item.capture.text()) if item.capture else "")
            writer.write(json.dumps(result).encode() + b"\n")
            await writer.drain()
        except (EireneError, OSError, ValueError, TimeoutError):
            pass
        finally:
            writer.close()
            await writer.wait_closed()

    socket_path = None
    server = None
    if request.get("process_menu"):
        socket_path = Path(request["process_menu"]) / (uuid.uuid4().hex[:12] + ".sock")
        try:
            server = await asyncio.start_unix_server(process_request, path=socket_path)
        except OSError:
            pass

    worker = asyncio.create_task(serve())
    pump = asyncio.create_task(read())
    try:
        done, _ = await asyncio.wait((worker, pump), return_when=asyncio.FIRST_COMPLETED)
        for task in done:
            task.result()
    finally:
        worker.cancel()
        pump.cancel()
        await asyncio.gather(worker, pump, return_exceptions=True)
        try:
            await agent._revoke_turn_access()
            if keep_processes and server and processes.running():
                # Keep the viewer available briefly after the last command exits.
                last_running = asyncio.get_running_loop().time()
                while socket_path.exists() and os.getppid() == parent_pid:
                    now = asyncio.get_running_loop().time()
                    if processes.running():
                        last_running = now
                    elif now - last_running > 5:
                        break
                    await asyncio.sleep(.2)
        finally:
            if server:
                server.close()
                await server.wait_closed()
                socket_path.unlink(missing_ok=True)
            await processes.stop_owned(session.id, since=0)
            await agent.close()


if __name__ == "__main__":
    # Keep SDK and subprocess diagnostics out of the structured response channel.
    protocol_stdout = sys.stdout
    try:
        with contextlib.redirect_stdout(sys.stderr):
            asyncio.run(run(protocol_stdout))
    except ImportError:
        print(json.dumps({"kind": "error", "text":
            "Python Eirene or its dependencies are unavailable; set EIRENE_MCP_PYTHON to the Python Eirene interpreter"
        }), file=protocol_stdout)
    except Exception:
        print(json.dumps({"kind": "error", "text": "Python Eirene runtime failed"}), file=protocol_stdout)
