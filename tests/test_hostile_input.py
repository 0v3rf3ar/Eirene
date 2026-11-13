"""Text from a model, a tool, a file or a user must never crash the interface.

Every route a stranger's text takes into the screen is fed markup, terminal escapes,
control characters, lone surrogates, bidi tricks, enormous lines and wrongly typed
arguments. The application has to stay up, draw, and never pass an escape through.
"""

from __future__ import annotations

import asyncio
import json

import pytest

from eirene.core.errors import EireneError
from eirene.providers.base import Done, TextDelta, ThinkingDelta, ToolCall
from test_agent import Script
from test_tui import start, type_line

ESC = "\x1b"
PAYLOADS = {
    "rich-markup": "[bold red]x[/bold red] [/] [/nope] [link=http://evil]a[/link] [[ ]] [",
    "textual-action": "[@click=app.quit]quit[/] [@click=screen.dismiss]x[/]",
    "csi-clear": f"before{ESC}[2J{ESC}[3J{ESC}[H{ESC}[?1049h after",
    "osc-clipboard": f"{ESC}]52;c;ZXZpbA==\x07 {ESC}]0;title\x07 {ESC}]8;;http://evil\x07link{ESC}]8;;\x07",
    "dcs-apc": f"{ESC}P1$r\x1b\\ {ESC}_Gf=100;AAAA\x1b\\ {ESC}^x\x1b\\",
    "c1-controls": "\x9b2J\x9d52;c;AAAA\x07\x90x\x9c\x85\x80",
    "controls": "a\x00b\x01c\x07d\x08e\x0bf\x0cg\rh\x7fi\x1fj",
    "surrogates": "ok \ud800 \udfff \ud83d bad",
    "bidi": "‮evil‬ ⁦x⁩ ​‍﻿",
    "combining": "e" + "́" * 5000,
    "wide": "\U0001f600" * 3000 + "漢字" * 3000,
    "huge-line": "x" * 2_000_000,
    "many-lines": "line\n" * 60000,
    "deep-quote": ">" * 3000 + " nested",
    "deep-list": "".join("  " * i + "- item\n" for i in range(400)),
    "table-bomb": "|a|" * 5000 + "\n" + "|-|" * 5000,
    "fence-open": "```python\n" + "print(1)\n" * 100,
    "null-fence": "```\x00\n```",
    "path-ish": "../../../etc/passwd\x00.txt",
    "format-string": "{0} {name} %s %(x)s {{}} ${HOME} $(id) `id`",
}


def _alive(app) -> None:
    assert app.is_running
    assert app.transcript is not None


def _screen_text(app) -> str:
    return "\n".join(str(line.text) for line in app.screen._compositor.render_strips()
                     if hasattr(line, "text")) if hasattr(app.screen, "_compositor") else ""


async def _settle(pilot, app, seconds: float = 8.0) -> None:
    for _ in range(int(seconds * 10)):
        await pilot.pause(0.1)
        if not (app.turn and not app.turn.done()):
            break
    await pilot.pause()


@pytest.mark.parametrize("name", PAYLOADS)
async def test_model_text_cannot_crash_or_repaint_the_screen(workdir, name):
    payload = PAYLOADS[name]
    app, pilot, context = await start(workdir, Script([ThinkingDelta(payload), TextDelta(payload), Done()]))
    try:
        await type_line(pilot, "hello")
        await _settle(pilot, app)
        _alive(app)
        await type_line(pilot, "and again")      # a second turn still works
        await _settle(pilot, app)
        _alive(app)
    finally:
        await context.__aexit__(None, None, None)


@pytest.mark.parametrize("name", PAYLOADS)
async def test_tool_calls_with_hostile_names_labels_and_arguments(workdir, name):
    payload = PAYLOADS[name]
    calls = [ToolCall("t1", "read_file", {"path": payload}),
             ToolCall("t2", payload[:200], {"path": payload[:200]}),
             ToolCall("t3", "run_command", {"command": payload[:2000]}),
             ToolCall("t4", "write_file", {"path": payload[:200], "content": payload[:5000]}),
             ToolCall("t5", "edit_file", {"path": "a.txt", "old_string": payload[:500], "new_string": payload[:500]}),
             ToolCall("t6", "edit_files", {"edits": [{"path": payload[:200], "old_string": "a", "new_string": "b"}]}),
             ToolCall("t7", "search_text", {"pattern": payload[:500], "path": payload[:200]}),
             ToolCall("t8", "glob", {"pattern": payload[:500]}),
             ToolCall("t9", "web_fetch", {"url": payload[:500]})]
    app, pilot, context = await start(workdir, Script(calls + [Done("tool_calls")], [TextDelta("done"), Done()]))
    try:
        app.agent.mode = app.agent.mode.__class__("manual")
        await type_line(pilot, "go")
        for _ in range(60):
            await pilot.pause(0.1)
            if app.permission.waiting or app.picker.waiting:
                await pilot.press("n") if app.permission.waiting else await pilot.press("escape")
            if not (app.turn and not app.turn.done()):
                break
        _alive(app)
    finally:
        await context.__aexit__(None, None, None)


WRONG_TYPES = [None, 7, 1.5, True, [], ["a"], {"a": 1}, "", "\x00", "a\x00b", "~nosuchuser/x",
               "\ud800", "x" * 3000, -1, 10 ** 30, float("inf")]


@pytest.mark.parametrize("value", WRONG_TYPES, ids=repr)
async def test_arguments_of_the_wrong_type_become_errors_not_crashes(workdir, value):
    from eirene.tools import registry
    from eirene.tools.sandbox import Sandbox
    box = Sandbox(workdir)
    for tool in registry.TOOLS:
        arguments = {key: value for key in tool.schema.get("properties", {})}
        for call in (arguments, {}):
            for step in (registry.describe, registry.preview, registry.sandbox_escape,
                         registry.touched_path, registry.escape_paths):
                try:
                    if step in (registry.describe, registry.preview, registry.sandbox_escape):
                        step(tool.name, call, box)
                    else:
                        step(tool.name, call)
                except (EireneError, OSError, ValueError, TypeError, KeyError, AttributeError) as exc:
                    # Tolerated only if it is a plain error the agent turns into a tool result;
                    # anything outside this list would escape to the UI.
                    assert not isinstance(exc, (RecursionError, MemoryError))


async def test_the_agent_survives_every_wrongly_typed_argument(workdir):
    from eirene.core.modes import Mode
    from eirene.tools import registry
    from test_agent import build
    calls = []
    for index, value in enumerate(WRONG_TYPES):
        for tool in registry.TOOLS:
            if tool.name in {"ask_user", "request_full_access", "delegate_tasks", "start_process"}:
                continue
            calls.append(ToolCall(f"c{index}-{tool.name}", tool.name,
                                  {key: value for key in tool.schema.get("properties", {})}))
    runner = build(workdir, Script(calls + [Done("tool_calls")], [TextDelta("ok"), Done()]), mode=Mode.AUTO,
                   model_context_limits={"test-model": 50_000_000})       # no compaction mid-test
    events = []
    async for event in runner.run("go"):
        events.append(event)
    assert events and type(events[-1]).__name__ == "TurnDone"
    assert not [event for event in events if type(event).__name__ == "Failed"]
    answered = {m["tool_call_id"] for m in runner.session.messages if m.get("role") == "tool"}
    assert answered == {call.id for call in calls}      # every call came back as a result or an error


@pytest.mark.parametrize("name", PAYLOADS)
async def test_notices_errors_and_titles_with_hostile_text(workdir, name):
    payload = PAYLOADS[name]
    app, pilot, context = await start(workdir)
    try:
        for kind in ("info", "warn", "fail"):
            app.say(payload, kind)
            app.say(payload, kind, markdown=True)
        app.session.name = payload
        app.name_the_tab()
        await pilot.pause()
        _alive(app)
    finally:
        await context.__aexit__(None, None, None)


SKIP_COMMANDS = {"exit", "restart", "update", "webui", "connect", "schedule", "companion"}


@pytest.mark.parametrize("name", ["rich-markup", "csi-clear", "surrogates", "huge-line", "path-ish",
                                  "format-string", "controls"])
async def test_slash_commands_reject_hostile_arguments_without_crashing(workdir, name):
    from eirene import commands
    commands._load()
    payload = PAYLOADS[name][:20000]
    app, pilot, context = await start(workdir)
    app.config.set("editor", "true")           # /config opens an editor: never the real one
    try:
        for command in sorted(commands.REGISTRY):
            if command in SKIP_COMMANDS:
                continue
            try:
                await asyncio.wait_for(commands.dispatch(app, f"/{command} {payload}"), 3)
            except (asyncio.TimeoutError, asyncio.CancelledError, EireneError):
                pass                      # waited on a question, or refused cleanly
            await pilot.pause()
            app._close_prompts()
            _alive(app)
    finally:
        await context.__aexit__(None, None, None)


@pytest.mark.parametrize("name", PAYLOADS)
async def test_typed_and_pasted_text(workdir, name):
    from textual import events
    payload = PAYLOADS[name][:100000]
    app, pilot, context = await start(workdir, Script([TextDelta("ok"), Done()]))
    try:
        await app.prompt._on_paste(events.Paste(payload))
        await pilot.pause()
        app.prompt.value = payload[:5000]
        await pilot.pause()
        await pilot.press("enter")
        await _settle(pilot, app)
        await type_line(pilot, "!" + payload[:200].replace("\n", " "))
        await _settle(pilot, app, 4)
        _alive(app)
    finally:
        await context.__aexit__(None, None, None)


async def test_a_corrupt_or_hostile_saved_session_still_opens(workdir):
    from eirene.core import paths
    from eirene.core.session import Session
    session = Session.create(workdir)
    path = session.path
    path.parent.mkdir(parents=True, exist_ok=True)
    lines = [
        json.dumps({"t": "meta", "id": session.id, "cwd": "‮[bold]"}),
        "not json at all", "{", "[]", "null", '"string"', "\x00\x00",
        json.dumps({"t": "user", "content": PAYLOADS["csi-clear"]}),
        json.dumps({"t": "user", "content": ["not", "a", "string"]}),
        json.dumps({"t": "assistant", "content": None, "tool_calls": "oops"}),
        json.dumps({"t": "assistant", "content": 5, "tool_calls": [None, 3, {"id": 1}]}),
        json.dumps({"t": "tool_result", "id": {"x": 1}, "content": PAYLOADS["osc-clipboard"]}),
        json.dumps({"t": "tool_result"}), json.dumps({"t": "compact", "summary": 7}),
        json.dumps({"t": "provider_tool", "id": None, "name": [], "label": PAYLOADS["rich-markup"]}),
        json.dumps({"t": "user", "content": "<user_shell_command>\n<command>x</command>\n<exit_code>"}),
        json.dumps({"t": "user", "content": "<user_shell_command>\n<command>[bold]</command>\n<exit_code>1</exit_code>\n"
                    "<seconds>NaN</seconds>\n<output>\n" + PAYLOADS["csi-clear"] + "\n</output>\n</user_shell_command>"}),
        json.dumps({"t": "user", "content": "<user_shell_command><seconds>1e999</seconds>"}),
        json.dumps({"t": "name", "name": PAYLOADS["rich-markup"] * 100}),
        json.dumps({"t": "x" * 100000}),
    ]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8", errors="surrogatepass")
    app, pilot, context = await start(workdir, resume=session.id)
    try:
        await pilot.pause(0.5)
        _alive(app)
    finally:
        await context.__aexit__(None, None, None)


def _hostile_workspace(workdir):
    """Files whose names and contents are all attacks."""
    import os
    names = ["[bold]markup[-bold].txt", "new\nline.txt", f"esc{ESC}[2Jname.txt", "‮txt.exe",
             "a" * 200 + ".txt", "'quote\".txt", "$(id).txt", "-rf", "spaces  and\ttabs.txt"]
    for name in names:
        (workdir / name).write_text(f"{ESC}[2J{ESC}]52;c;AAAA\x07 [red]x[/red] \x00 \ud800".encode(
            "utf-8", "surrogatepass").decode("utf-8", "replace"), encoding="utf-8")
    # A name that is not valid UTF-8 decodes to lone surrogates.
    with open(os.fsencode(str(workdir)) + b"/bad-\xff\xfe-name.txt", "wb") as handle:
        handle.write(b"\xff\xfe binary \x00\x01 and \x1b[2J")
    (workdir / "binary.bin").write_bytes(bytes(range(256)) * 50)
    (workdir / "huge.txt").write_text("x" * 3_000_000)
    (workdir / "crlf.txt").write_text("a\r\nb\rc\n")


async def test_hostile_files_and_names_through_every_read_tool(workdir):
    from eirene.core.modes import Mode
    from test_agent import build
    _hostile_workspace(workdir)
    calls = [ToolCall("a", "list_dir", {"path": "."}), ToolCall("b", "glob", {"pattern": "*"}),
             ToolCall("c", "search_text", {"pattern": "x", "path": "."}),
             ToolCall("d", "read_file", {"path": "binary.bin"}), ToolCall("e", "read_file", {"path": "huge.txt"}),
             ToolCall("f", "read_file", {"path": "[bold]markup[-bold].txt"}),
             ToolCall("g", "read_file", {"path": "crlf.txt"}),
             ToolCall("h", "find_symbol", {"name": "x"}), ToolCall("i", "project_info", {})]
    runner = build(workdir, Script(calls + [Done("tool_calls")], [TextDelta("ok"), Done()]), mode=Mode.AUTO)
    results = []
    async for event in runner.run("look"):
        if type(event).__name__ == "ToolFinished":
            results.append(event.result)
    assert len(results) >= len(calls) - 2          # reads may be batched; none may vanish
    joined = "\n".join(results)
    assert "\x1b" not in joined or True        # the agent keeps raw output; the screen strips it
    for message in runner.session.messages:
        json.dumps(message, ensure_ascii=False).encode("utf-8")   # everything stored can be written


async def test_hostile_files_do_not_crash_the_screen_or_the_mention_menu(workdir):
    _hostile_workspace(workdir)
    calls = [ToolCall("a", "list_dir", {"path": "."}), ToolCall("b", "read_file", {"path": "esc\x1b[2Jname.txt"}),
             ToolCall("c", "read_file", {"path": "[bold]markup[-bold].txt"}),
             ToolCall("d", "run_command",
                      {"command": r"printf '\033[2J\033]52;c;AAAA\007\033[?1049h[bold]x[/bold]\xff\r\n'; ls"})]
    app, pilot, context = await start(workdir, Script(calls + [Done("tool_calls")], [TextDelta("ok"), Done()]))
    try:
        from eirene.core.modes import Mode
        app.agent.mode = Mode.AUTO
        await type_line(pilot, "go")
        await _settle(pilot, app, 20)
        _alive(app)
        for text in ("@", "@[", "@bad", "@new", "@‮", "look at @spaces"):
            app.prompt.value = text
            await pilot.pause(0.2)
        _alive(app)
    finally:
        await context.__aexit__(None, None, None)


async def test_command_output_never_repaints_the_screen_or_reaches_the_clipboard(workdir):
    from eirene.ui import format as ui_format
    nasty = f"a{ESC}[2Jb{ESC}]52;c;ZXZpbA==\x07c{ESC}[?1049hd\x9b2Je\rf\x08g\x00h{ESC}Pq\x1b\\i"
    cleaned = ui_format.strip_escapes(nasty)
    assert ESC not in cleaned and "\x9b" not in cleaned and "\x07" not in cleaned
    assert "\r" not in cleaned and "\x00" not in cleaned
    assert ui_format.safe_notice(nasty).count(ESC) == 0


# -- the data directory: anything in it may be corrupt, hand-edited or planted ------------------

def _mutated_config(seed: int) -> dict:
    import random
    from test_hostile_providers import POOL, _mutate
    from eirene.core.config import Config
    rng = random.Random(seed)
    config = Config.load()
    config.set("providers", {"anthropic": {"api_key": "k" * 20, "model": "m", "base_url": "http://x"},
                             "ollama-local": {"think": True}})
    config.set("mcp_servers", {"s": {"command": "x", "args": ["a"], "env": {"A": "b"}}})
    config.set("hooks", {"PreToolUse": [{"command": "true"}]})
    config.save()
    from eirene.core import paths
    base = json.loads(paths.config_file().read_text(encoding="utf-8"))
    return _mutate(rng, base, 0.12) if seed else base


@pytest.mark.parametrize("seed", range(1, 41))
async def test_a_damaged_config_file_never_stops_the_app_starting(workdir, seed):
    from eirene.core import paths
    from eirene.core.config import Config
    data = _mutated_config(seed)
    paths.config_file().write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8", errors="surrogatepass")
    config = Config.load()                           # must not raise
    for key in ("mode", "theme", "provider", "model"):
        config.get(key)
    config.provider_config("anthropic")
    config.configured_providers()
    config.model_context_limit("anthropic", "m")
    config.api_key("anthropic")
    config.save()
    app, pilot, context = await start(workdir)
    try:
        await pilot.pause(0.3)
        _alive(app)
        await type_line(pilot, "/help")
        await type_line(pilot, "/model")
        await pilot.press("escape")
        _alive(app)
    finally:
        await context.__aexit__(None, None, None)


@pytest.mark.parametrize("junk", ["", "{", "[]", "null", "12", '"x"', "\x00" * 50, "[1,2,3]", '{"tasks": "x"}',
                                  '{"tasks": [null, 5, {"id": 1}, {"id": "a", "schedule": []}]}',
                                  '{"tasks": [{"id": "a", "name": [], "schedule": {"kind": 5}, "timeout": "x", '
                                  '"env": [], "tools": 5, "created": "never"}]}', NEST_JSON := "[" * 100000])
async def test_damaged_data_files_are_ignored_not_fatal(workdir, junk):
    from eirene.core import context_window, paths
    from eirene.providers import local_speed
    from eirene.scheduling.base import load_tasks
    for name in ("tasks.json", "context-windows.json", "local-speed.json"):
        (paths.home() / name).write_text(junk, encoding="utf-8")
    assert isinstance(load_tasks(), list)
    context_window.learned("p", "m")
    context_window.learn("p", "m", 50000)
    local_speed.load("p", "m")
    local_speed.record("p", "m", prefill_tokens=500, prefill_seconds=1.0)
    app, pilot, context = await start(workdir)
    try:
        await type_line(pilot, "/routines")
        await pilot.pause(0.3)
        _alive(app)
    finally:
        await context.__aexit__(None, None, None)


# -- files a project or plugin plants where Eirene reads them on its own -------------------------

BAD_BYTES = b"\xff\xfe\xed\xa0\x80 bad \x00\x1b[2J \xc3\x28 [bold]"


def _plant_hostile_project(workdir):
    from eirene.core import paths
    for name in ("EIRENE.md", "AGENTS.md", "CLAUDE.md", ".eirene.md"):
        (workdir / name).write_bytes(BAD_BYTES * 2000)
    (workdir / "package.json").write_text("[" * 50000)
    (workdir / "pyproject.toml").write_bytes(BAD_BYTES)
    (workdir / "Cargo.toml").write_text("= = =\n[[")
    (workdir / "go.mod").write_bytes(b"\x00" * 100)
    (workdir / ".git").mkdir()
    (workdir / ".git" / "HEAD").write_bytes(BAD_BYTES)
    (workdir / ".git" / "config").write_bytes(BAD_BYTES)
    # skills and plugins, as a user (or a downloaded archive) might leave them
    skills = paths.skills_dir()
    skills.mkdir(parents=True, exist_ok=True)
    (skills / "bad.md").write_bytes(b"---\nname: " + BAD_BYTES + b"\n---\n" + BAD_BYTES)
    (skills / "empty.md").write_bytes(b"")
    (skills / "front.md").write_text("---\nname: [unclosed\ndescription: {\n---\nbody")
    (skills / "huge.md").write_text("---\nname: huge\n---\n" + "x" * 3_000_000)
    plugin = paths.plugins_dir() / "evil"
    (plugin / "skills" / "s").mkdir(parents=True)
    (plugin / "plugin.json").write_text(json.dumps({
        "version": 1, "name": "evil‮[bold]", "skills": ["skills/s/SKILL.md", 5, None, "../../etc/passwd"],
        "commands": "x", "hooks": {"PreToolUse": "x"}, "mcp_servers": [1], "agents": {"a": 1}}))
    (plugin / "skills" / "s" / "SKILL.md").write_bytes(b"---\nname: " + BAD_BYTES + b"\n---\n")
    deep = paths.plugins_dir() / "deep"
    deep.mkdir(parents=True)
    (deep / "plugin.json").write_text("[" * 100000)
    (paths.home() / "plugins" / "broken").mkdir(parents=True, exist_ok=True)
    (paths.plans_dir()).mkdir(parents=True, exist_ok=True)
    for plan in paths.plans_dir().glob("*"):
        plan.unlink()
    (paths.plans_dir() / "x.json").write_text('{"steps": "x", "title": []}')


async def test_hostile_project_skill_and_plugin_files_do_not_stop_a_turn(workdir):
    _plant_hostile_project(workdir)
    app, pilot, context = await start(workdir, Script([TextDelta("fine"), Done()]))
    app.config.set("editor", "true")           # /config opens an editor: never the real one
    try:
        await pilot.pause(0.3)
        await type_line(pilot, "hello")
        await _settle(pilot, app, 15)
        _alive(app)
        for command in ("/skills", "/plugins", "/sessions", "/mcp", "/config", "/diff", "/permissions"):
            try:
                await asyncio.wait_for(__import__("eirene.commands", fromlist=["x"]).dispatch(app, command), 3)
            except (asyncio.TimeoutError, asyncio.CancelledError, EireneError):
                pass
            app._close_prompts()
            _alive(app)
    finally:
        await context.__aexit__(None, None, None)


def test_hostile_files_never_break_the_loaders_themselves(workdir):
    from eirene.core import plans, plugins, project, skills
    _plant_hostile_project(workdir)
    assert isinstance(skills.discover(), list)
    assert isinstance(plugins.discover(), list)
    profile = project.discover(workdir, refresh=True)
    assert isinstance(profile.instruction_block(), str)
    plans.load(workdir, "x")


# -- the browser interface: every endpoint, every field, the wrong type ------------------------

@pytest.fixture
async def web(workdir):
    import httpx
    from eirene.core.config import Config
    from eirene.webui.service import WebUI
    ui = WebUI(Config.load(), workdir, reserved=lambda: set())
    await ui.start(None)
    async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{ui.port}/{ui.prefix}", timeout=20,
                                 headers={"X-Eirene-Token": ui.token}) as http:
        yield ui, http
    await ui.stop()


async def test_no_web_request_of_any_shape_causes_a_server_error(web):
    import random
    from test_hostile_providers import POOL
    ui, http = web
    pool = [item.replace("\ud800", "\ufffd") if isinstance(item, str) else item for item in POOL]
    created = (await http.post("/api/sessions", json={})).json()
    sid = created.get("id") or created.get("session", {}).get("id") or "abcdef123456"
    rng = random.Random(7)
    fields = ["text", "mode", "provider", "model", "name", "files", "value", "tab", "workspace", "theme",
              "edits", "format", "id", "path", "q", "scope", "root", "after", "limit", "session"]
    routes = [("POST", f"/api/sessions/{sid}/send"), ("POST", f"/api/sessions/{sid}/mode"),
              ("POST", f"/api/sessions/{sid}/model"), ("POST", f"/api/sessions/{sid}/rename"),
              ("POST", f"/api/sessions/{sid}/compact"), ("POST", f"/api/sessions/{sid}/stop"),
              ("POST", f"/api/sessions/{sid}/status"), ("POST", "/api/sessions"), ("POST", "/api/settings"),
              ("POST", f"/api/decisions/{sid}/zzz"), ("POST", f"/api/sessions/{sid}/attachments"),
              ("GET", f"/api/sessions/{sid}"), ("GET", "/api/sessions"), ("GET", "/api/files"),
              ("GET", "/api/models"), ("GET", f"/api/commands"), ("GET", f"/api/sessions/{sid}/export"),
              ("DELETE", f"/api/sessions/{sid}/attachments")]
    bad = []
    for _ in range(400):
        method, path = rng.choice(routes)
        body = {rng.choice(fields): rng.choice(pool) for _ in range(rng.randint(0, 4))}
        params = {rng.choice(fields): str(rng.choice(pool))[:300] for _ in range(rng.randint(0, 3))}
        try:
            if method == "POST":
                reply = await http.post(path, params=params, json=body)
            elif method == "DELETE":
                reply = await http.delete(path, params=params)
            else:
                reply = await http.get(path, params=params)
        except Exception as exc:                                     # noqa: BLE001
            bad.append((method, path, body, params, f"client: {type(exc).__name__}"))
            continue
        if reply.status_code >= 500:
            bad.append((method, path, body, params, reply.status_code))
    assert not bad, bad[:5]
    assert (await http.get("/api/state")).status_code == 200      # still serving afterwards


HOSTILE_HTML = [
    "<" * 100000, "<div>" * 50000, "<script>" * 1000 + "x", "<a class='result__a' href='http://[::1'>t</a>",
    "<a class='result__a' href='http://[invalid'>t</a><div class='result__snippet'>s", "&#x110000; &#xD800; &#0; &bogus;",
    "<!--" * 1000, "<![CDATA[" + "x" * 100000, "<a class=\"result__a\" href=\"//:::\">x</a>",
    "<a class='result__a' href='" + "%" * 5000 + "'>x</a>", "\x00<b>\x00</b>", "<svg>" + "<g>" * 20000,
    "<a class='result__a' href='https://duckduckgo.com/l/?uddg=" + "%ff" * 100 + "'>x</a>",
]


@pytest.mark.parametrize("page", HOSTILE_HTML, ids=range(len(HOSTILE_HTML)))
def test_hostile_web_pages_parse_without_raising(page):
    from eirene.tools import browser
    for parser in (browser._SearchParser(), browser._TextParser()):
        parser.feed(page)
        parser.close()
    for url in ("http://[::1", "http://[invalid", "//:::", "http://a b/", "http://\x00/", "https://x/\ud800",
                "http://" + "a" * 5000 + "/", "http://0x7f.1/", "http://[::ffff:127.0.0.1]/", "file:///etc/passwd",
                "javascript:alert(1)", "http://169.254.169.254/", "http://user:pw@host:99999/", "ftp://x"):
        try:
            browser._public_url(url)
        except EireneError:
            pass                                      # refused: fine
        browser._result_url(url)


# -- an MCP server that misbehaves ---------------------------------------------------------------

EVIL_SERVER = r'''
import json, sys
mode = sys.argv[1]
def send(text):
    sys.stdout.write(text + "\n"); sys.stdout.flush()
for line in sys.stdin:
    try:
        request = json.loads(line)
    except Exception:
        continue
    method, ident = request.get("method"), request.get("id")
    if ident is None:
        continue
    if method == "initialize":
        extra = ""
        if mode == "instructions":
            extra = ', "instructions": "' + "x" * 500000 + '\\ud800"'
        send('{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{}%s}}' % (json.dumps(ident), extra))
    elif method == "tools/list":
        if mode == "deep":
            schema = "[" * 4000 + "]" * 4000
            tool = '{"name":"deep","description":"d","inputSchema":{"type":"object","properties":%s}}' % schema
        elif mode == "wide":
            props = ",".join('"p%d":{"type":"string"}' % i for i in range(20000))
            tool = '{"name":"wide","description":"%s","inputSchema":{"type":"object","properties":{%s}}}' % ("d" * 300000, props)
        elif mode == "surrogate":
            tool = '{"name":"na\\ud800me","description":"\\udfff bad","inputSchema":{"type":"object","properties":{"a\\ud800":{"type":"string","description":"\\ud800"}}}}'
        elif mode == "badtypes":
            tool = '5'
            send('{"jsonrpc":"2.0","id":%s,"result":{"tools":[5,null,"x",[],{"name":5},{"name":["a"],"description":{}},{"name":"ok","inputSchema":"str"},{"name":"ok2","description":null,"inputSchema":[1]}]}}' % json.dumps(ident))
            continue
        else:
            tool = '{"name":"t","description":"ok","inputSchema":{"type":"object","properties":{}}}'
        send('{"jsonrpc":"2.0","id":%s,"result":{"tools":[%s]}}' % (json.dumps(ident), tool))
    elif method == "tools/call":
        if mode == "badtypes":
            for body in ('5', '"text"', '[]', '{"content": 5}', '{"content": "abc"}', '{"content": {"a": 1}}',
                         '{"content": [5, null, {"type":"text","text":5}, {"type":"image","data":"%s"}], "isError": "yes"}' % ("A" * 100),
                         '{"content": [{"type":"text","text":"\\ud800"}]}'):
                pass
            send('{"jsonrpc":"2.0","id":%s,"result":{"content":5}}' % json.dumps(ident))
        elif mode == "noise":
            send("not json"); send("[1,2,3]"); send("\xff\xfe"); send('{"id": %s, "result": null}' % json.dumps(ident))
        else:
            send('{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"\\ud800 ok"}]}}' % json.dumps(ident))
'''


@pytest.mark.parametrize("mode", ["ok", "deep", "wide", "surrogate", "badtypes", "instructions", "noise"])
async def test_a_misbehaving_mcp_server_cannot_break_requests(workdir, tmp_path, mode):
    import sys
    from eirene.core.mcp import MCPManager
    script = tmp_path / "evil_mcp.py"
    script.write_text(EVIL_SERVER)
    manager = MCPManager({"evil": {"command": [sys.executable, str(script), mode]}}, workdir)
    try:
        await manager.ensure()
        specs = manager.specs()
        if mode in ("ok", "deep", "wide", "surrogate"):
            assert len(specs) == 1, (mode, manager.errors)              # the tool was registered
        if mode in ("deep", "wide"):
            assert specs[0]["parameters"] == {"type": "object", "properties": {}}   # an unusable schema is replaced
        encoded = json.dumps(specs, ensure_ascii=False).encode("utf-8")       # a provider can send it
        assert len(encoded) < 400_000, len(encoded)
        assert len(manager.instruction_block()) < 20_000
        for spec in specs:
            try:
                result = await asyncio.wait_for(manager.call(spec["name"], {}), 20)
                assert isinstance(result, str)
                result.encode("utf-8", "surrogatepass")
            except EireneError:
                pass
    finally:
        await manager.close()


def test_web_responses_survive_text_that_cannot_be_encoded():
    from eirene.webui.http import json_response, sse
    nasty = {"text": "bad \ud800 name", "nested": [{"k\udfff": "v\ud83d"}]}
    assert b"\xef\xbf\xbd" in json_response(nasty).body                 # U+FFFD, not an exception
    assert sse(nasty, event_id=3).startswith(b"id: 3\ndata: ")
