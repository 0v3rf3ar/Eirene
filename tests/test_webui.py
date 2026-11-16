"""The browser interface: the server, its locks, the API, and a turn run through it."""

from __future__ import annotations

import asyncio
import json
from types import SimpleNamespace

import httpx
import pytest

from eirene.core import paths, user_shell
from eirene.core.config import Config
from eirene.core.session import Session
from eirene.providers.base import Done, TextDelta, ThinkingDelta, ToolCall
from eirene.webui import render
from eirene.webui.http import Response, Server, json_response, sse
from eirene.webui.hub import EventLog
from eirene.webui.service import WebUI, themes
from test_agent import Script

pytestmark = pytest.mark.asyncio


@pytest.fixture
async def ui(workdir):
    config = Config.load()
    web = WebUI(config, workdir, reserved=lambda: set())
    await web.start(0 or None)
    yield web
    await web.stop()


@pytest.fixture
async def client(ui):
    async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{ui.port}/{ui.prefix}", timeout=10,
                                 headers={"X-Eirene-Token": ui.token}) as http:
        yield http


def connect(web, workdir, script, mode="auto"):
    """A session whose agent talks to a script instead of a model."""
    ws = web.hub.new(str(workdir))
    ws.agent.use(script, "test", "test-model")
    ws.agent.mode = ws.agent.mode.__class__(mode)
    return ws


async def run_until_idle(http, session, *, timeout=15, into=None):
    """Follow a session's events until the turn is over; `into` fills as they arrive."""
    events = [] if into is None else into
    async with http.stream("GET", f"/api/sessions/{session}/events?after=0", timeout=timeout) as res:
        async for line in res.aiter_lines():
            if line.startswith("data:"):
                event = json.loads(line[5:])
                events.append(event)
                if event["t"] == "status":
                    break
    return events


# ---- the server and its locks ------------------------------------------------------------------

async def test_the_page_and_its_files_are_served_with_a_strict_policy(client):
    page = await client.get("/")
    assert page.status_code == 200 and "text/html" in page.headers["content-type"]
    assert "script-src 'self'" in page.headers["content-security-policy"]
    assert "default-src 'none'" in page.headers["content-security-policy"]
    assert page.headers["x-content-type-options"] == "nosniff" and page.headers["referrer-policy"] == "no-referrer"
    for path, kind in (("/app.js", "javascript"), ("/app.css", "css"), ("/favicon.svg", "svg")):
        got = await client.get(path)
        assert got.status_code == 200 and kind in got.headers["content-type"]
    assert "<script" in page.text and "http://" not in page.text and "https://" not in page.text


async def test_the_page_loads_nothing_from_anywhere_else(client):
    for path in ("/", "/app.js", "/app.css"):
        body = (await client.get(path)).text
        for needle in ("cdn.", "googleapis", "unpkg", "jsdelivr", "cloudflare", "@import"):
            assert needle not in body, f"{path} reaches for {needle}"


async def test_nothing_in_the_api_answers_without_the_key(ui):
    async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{ui.port}/{ui.prefix}") as bare:
        assert (await bare.get("/api/state")).status_code == 401
        assert (await bare.get("/api/sessions")).status_code == 401
        assert (await bare.post("/api/sessions", json={})).status_code == 401
        assert (await bare.get("/api/state", headers={"X-Eirene-Token": "wrong"})).status_code == 401
        assert (await bare.get("/api/state", headers={"X-Eirene-Token": ui.token[:-1]})).status_code == 401


async def test_a_request_for_another_host_name_is_refused(ui):
    """DNS rebinding: a web page on another site resolving to this machine arrives with its own Host."""
    async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{ui.port}/{ui.prefix}", headers={"X-Eirene-Token": ui.token}) as http:
        for host in ("evil.example", f"evil.example:{ui.port}", "localhost", f"localhost:{ui.port + 1}"):
            assert (await http.get("/api/state", headers={"Host": host})).status_code == 403, host
        assert (await http.get("/api/state", headers={"Host": f"localhost:{ui.port}"})).status_code == 200


async def test_a_cross_site_origin_is_refused(client, ui):
    assert (await client.post("/api/sessions", json={}, headers={"Origin": "http://evil.example"})).status_code == 403
    assert (await client.get("/api/state", headers={"Origin": f"http://localhost:{ui.port}"})).status_code == 200


async def test_it_listens_on_this_machine_only(ui):
    sock = ui._server._server.sockets[0].getsockname()
    assert sock[0] == "127.0.0.1"
    assert 1 <= ui.port <= 65535 and ui.url.startswith(f"http://localhost:{ui.port}/{ui.prefix}/#t=")


async def test_files_outside_the_page_cannot_be_read(client):
    for path in ("/../pyproject.toml", "/%2e%2e/%2e%2e/etc/passwd", "/static/app.js", "/index.html", "/app.js/../../x", "/eirene/webui/hub.py"):
        assert (await client.get(path)).status_code == 404, path


async def test_bad_requests_get_clear_answers(client):
    assert (await client.post("/api/sessions", content=b"{not json", headers={"Content-Type": "application/json"})).status_code == 400
    assert (await client.post("/api/sessions", content=b"[1,2]")).status_code == 400
    assert (await client.get("/api/sessions/not%20an%20id")).status_code == 400
    assert (await client.get("/api/nothing")).status_code == 404
    assert (await client.delete("/api/state")).status_code == 404
    # A body that announces itself as huge is refused before any of it is read.
    reader, writer = await asyncio.open_connection("127.0.0.1", client.base_url.port)
    writer.write(f"POST /api/sessions HTTP/1.1\r\nHost: 127.0.0.1:{client.base_url.port}\r\n"
                 "Content-Length: 99999999\r\n\r\n".encode())
    await writer.drain()
    assert b"413" in (await reader.read(200))
    writer.close()


async def test_the_port_is_chosen_for_you_or_taken_as_given(workdir):
    first = WebUI(Config.load(), workdir)
    second = WebUI(Config.load(), workdir)
    try:
        a = await first.start()
        b = await second.start()
        assert a != b and 8470 <= a < 8500 or a > 1024
        third = WebUI(Config.load(), workdir)
        from eirene.core.errors import EireneError
        with pytest.raises(EireneError, match="cannot listen"):
            await third.start(a)
    finally:
        await first.stop(); await second.stop()


async def test_event_streams_end_when_the_browser_goes_away(workdir):
    ended = asyncio.Event()

    async def forever():
        try:
            while True:
                yield sse({"t": "tick"})
                await asyncio.sleep(0.05)
        finally:
            ended.set()

    async def handler(request):
        return Response(200, content_type="text/event-stream", stream=forever())

    server = Server(handler)
    port = await server.start()
    try:
        async with httpx.AsyncClient() as http:
            async with http.stream("GET", f"http://127.0.0.1:{port}/") as res:
                async for _ in res.aiter_lines():
                    break
        await asyncio.wait_for(ended.wait(), 3)
    finally:
        await server.stop()


# ---- themes, state, lists ---------------------------------------------------------------------

async def test_every_eirene_theme_is_offered_with_what_the_page_needs():
    rows = themes()
    keys = {r["key"] for r in rows}
    assert len(rows) >= 19 and {"default", "tokyo-night", "dracula"} <= keys
    default = next(r for r in rows if r["key"] == "default")
    assert (default["bg"], default["accent"]) == ("#000000", "#ffffff"), "the default theme is black and white"
    for row in rows:
        for field in ("bg", "fg", "accent", "ok", "err", "warn", "panel", "shell"):
            assert row[field].startswith("#") and len(row[field]) in (4, 7), (row["key"], field)


async def test_state_names_the_providers_you_have(client, ui):
    ui.config.set_provider("deepseek", api_key="sk-x", model="deepseek-v4-pro")
    ui.config.provider = "deepseek"
    state = (await client.get("/api/state")).json()
    assert state["theme"] == "default" and state["workspace"] == str(ui.workspace)
    ui.config.set("theme", "gruvbox")
    assert (await client.get("/api/state")).json()["theme"] == "gruvbox", "the page follows the config file"
    assert [p["key"] for p in state["providers"]] == ["deepseek"]
    assert [m["value"] for m in state["modes"]] == ["manual", "accept", "auto", "plan"]
    assert "sk-x" not in json.dumps(state), "keys never go to the page"


def saved_session(workdir, title, turns):
    session = Session.create(workdir)
    for kind, *rest in turns:
        if kind == "u":
            session.add_user(rest[0])
        elif kind == "a":
            session.add_assistant(rest[0], rest[1] if len(rest) > 1 else None)
        elif kind == "t":
            session.add_tool_result(*rest)
    session.rename(title)
    session.close()
    return session


async def test_sessions_are_listed_newest_first_and_filtered_by_folder(client, workdir, tmp_path):
    elsewhere = tmp_path / "other"
    elsewhere.mkdir()
    a = saved_session(workdir, "First", [("u", "alpha question"), ("a", "alpha answer")])
    b = saved_session(workdir, "Second", [("u", "beta question"), ("a", "beta answer")])
    c = saved_session(elsewhere, "Elsewhere", [("u", "gamma"), ("a", "done")])
    here = (await client.get("/api/sessions?scope=folder")).json()["sessions"]
    assert {s["id"] for s in here} == {a.id, b.id}
    everywhere = (await client.get("/api/sessions?scope=all")).json()["sessions"]
    assert {a.id, b.id, c.id} <= {s["id"] for s in everywhere}
    found = (await client.get("/api/sessions?scope=all&q=gamma")).json()["sessions"]
    assert [s["id"] for s in found] == [c.id] and found[0]["snippets"]
    row = next(s for s in here if s["id"] == a.id)
    assert row["name"] == "First" and row["turns"] == 1 and row["running"] is False and row["terminal"] is False


async def test_a_saved_conversation_comes_back_as_what_the_page_shows(client, workdir):
    diff = "--- a.py\n+++ a.py\n@@ -1,2 +1,5 @@\n-old\n+one\n+two\n+three\n+four"
    session = saved_session(workdir, "Fix it", [
        ("u", "the test is failing, can you fix it?"),
        ("a", "", [{"id": "c1", "name": "read_file", "arguments": {}, "label": "eirene/tools/shell.py"}]),
        ("t", "c1", "read_file", "File: eirene/tools/shell.py (6120 bytes, 214 lines)\n1\tx", False, 0.1),
        ("a", "", [{"id": "c2", "name": "run_command", "arguments": {}, "label": "pytest tests/test_shell.py -q"}]),
        ("t", "c2", "run_command", "exit 1\n....F\n===== 1 failed, 41 passed in 0.52s =====", True, 0.5),
        ("a", "", [{"id": "c3", "name": "edit_file", "arguments": {}, "label": "a.py", "preview": diff}]),
        ("t", "c3", "edit_file", "edited a.py (1 replacement)", False, 0.0),
        ("a", "Fixed. All 42 pass."),
        ("u", user_shell.format_record("ls", 0, "a.py\n", 0.1)),
    ])
    body = (await client.get(f"/api/sessions/{session.id}")).json()
    items = body["items"]
    kinds = [i["k"] for i in items]
    assert kinds == ["user", "tool", "tool", "tool", "assistant", "shell"]
    read, run, edit = items[1], items[2], items[3]
    assert (read["verb"], read["label"], read["detail"], read["error"]) == ("Read", "eirene/tools/shell.py", "214 lines", False)
    assert (run["verb"], run["detail"], run["error"]) == ("Run", "1 failed, 41 passed", True)
    assert (edit["verb"], edit["detail"], edit["edit"]) == ("Edit", "+4 −1", True) and edit["diff"] == diff
    assert items[5]["command"] == "ls" and items[5]["output"].strip() == "a.py"
    assert body["name"] == "Fix it" and body["workspace"] == str(workdir) and body["running"] is False
    assert not body["readonly"] and body["live"] == []


async def test_a_call_that_never_returned_is_shown_as_such(workdir):
    session = saved_session(workdir, "Cut off", [("u", "go"), ("a", "", [{"id": "x", "name": "run_command", "arguments": {}, "label": "sleep 99"}])])
    items = render.items_from_messages([dict(m) for m in Session.resume(session.id).messages])
    assert items[-1]["error"] and items[-1]["detail"] == "no result" and items[-1]["done"]


async def test_sessions_can_be_renamed_and_deleted(client, ui, workdir):
    session = saved_session(workdir, "Old name", [("u", "hello"), ("a", "hi")])
    renamed = await client.post(f"/api/sessions/{session.id}/rename", json={"name": "A better name"})
    assert renamed.json()["name"] == "A better name"
    assert (await client.post(f"/api/sessions/{session.id}/rename", json={"name": "  "})).status_code == 400
    listed = (await client.get("/api/sessions")).json()["sessions"]
    assert next(s for s in listed if s["id"] == session.id)["name"] == "A better name"
    path = paths.sessions_dir() / f"{session.id}.jsonl"
    assert path.exists()
    assert (await client.delete(f"/api/sessions/{session.id}")).json() == {"ok": True}
    assert not path.exists()
    assert session.id not in {s["id"] for s in (await client.get("/api/sessions")).json()["sessions"]}


async def test_a_session_open_in_the_terminal_is_read_only_here(workdir):
    session = saved_session(workdir, "Terminal", [("u", "hello"), ("a", "hi")])
    web = WebUI(Config.load(), workdir, reserved=lambda: {session.id})
    await web.start()
    try:
        async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{web.port}/{web.prefix}", headers={"X-Eirene-Token": web.token}) as http:
            snap = (await http.get(f"/api/sessions/{session.id}")).json()
            assert snap["readonly"] is True and [i["k"] for i in snap["items"]] == ["user", "assistant"]
            assert (await http.post(f"/api/sessions/{session.id}/send", json={"text": "hi"})).status_code == 409
            assert (await http.get(f"/api/sessions/{session.id}/events")).status_code == 409
            assert (await http.delete(f"/api/sessions/{session.id}")).status_code == 409
            listed = (await http.get("/api/sessions")).json()["sessions"]
            assert next(s for s in listed if s["id"] == session.id)["terminal"] is True
    finally:
        await web.stop()


async def test_a_new_session_is_not_saved_until_it_is_used(client, workdir):
    made = (await client.post("/api/sessions", json={})).json()
    assert made["items"] == [] and made["workspace"] == str(workdir)
    assert not (paths.sessions_dir() / f"{made['id']}.jsonl").exists()
    assert made["id"] not in {s["id"] for s in (await client.get("/api/sessions")).json()["sessions"]}


# ---- running a turn ---------------------------------------------------------------------------

async def test_a_turn_streams_to_the_page_and_is_saved(client, ui, workdir):
    script = Script([ThinkingDelta("the answer is simple"), TextDelta("Hello "), TextDelta("there."), Done("stop")])
    ws = connect(ui, workdir, script)
    events = []
    task = asyncio.create_task(run_until_idle(client, ws.id, into=events))
    await asyncio.sleep(0.1)
    sent = await client.post(f"/api/sessions/{ws.id}/send", json={"text": "say hello"})
    assert sent.status_code == 202
    await asyncio.wait_for(task, 15)
    kinds = [e["t"] for e in events]
    assert kinds[0] == "user" and events[0]["text"] == "say hello"
    assert "".join(e["text"] for e in events if e["t"] == "answer") == "Hello there."
    assert "".join(e["text"] for e in events if e["t"] == "thought") == "the answer is simple"
    assert kinds.index("turn_done") < kinds.index("idle") < kinds.index("status")
    status = events[-1]
    assert status["mode"] == "auto" and status["model"] == "test-model" and status["ready"] is True
    snap = (await client.get(f"/api/sessions/{ws.id}")).json()
    assert [(i["k"], i.get("text")) for i in snap["items"]] == [("user", "say hello"), ("assistant", "Hello there.")]
    assert snap["running"] is False and snap["cursor"] == ws.log.next


async def test_tools_run_and_show_what_they_did(client, ui, workdir):
    (workdir / "notes.txt").write_text("one\ntwo\nthree\n")
    script = Script(
        [ToolCall("t1", "read_file", {"path": "notes.txt"}), Done("tool_calls")],
        [ToolCall("t2", "edit_file", {"path": "notes.txt", "old_string": "two", "new_string": "2"}), Done("tool_calls")],
        [ToolCall("t3", "run_command", {"command": "echo '1 failed, 41 passed'; exit 1"}), Done("tool_calls")],
        [TextDelta("done"), Done("stop")])
    ws = connect(ui, workdir, script)
    task = asyncio.create_task(run_until_idle(client, ws.id))
    await asyncio.sleep(0.1)
    await client.post(f"/api/sessions/{ws.id}/send", json={"text": "do it"})
    events = await asyncio.wait_for(task, 20)
    ends = {e["id"]: e for e in events if e["t"] == "tool_end"}
    assert ends["t1"]["verb"] == "Read" and ends["t1"]["detail"] == "3 lines" and not ends["t1"]["error"]
    assert ends["t2"]["verb"] == "Edit" and ends["t2"]["detail"] == "+1 −1" and "-two" in ends["t2"]["diff"]
    assert ends["t3"]["verb"] == "Run" and ends["t3"]["error"] and ends["t3"]["detail"] == "1 failed, 41 passed"
    assert [e["t"] for e in events if e["t"] in ("tool_preview", "tool_start", "tool_end") and e.get("id") == "t2"] == [
        "tool_preview", "tool_start", "tool_end"]
    assert (workdir / "notes.txt").read_text() == "one\n2\nthree\n"
    assert all("_result" not in e for e in events)
    reloaded = (await client.get(f"/api/sessions/{ws.id}")).json()["items"]
    tools = [i for i in reloaded if i["k"] == "tool"]
    assert [(t["verb"], t["detail"]) for t in tools] == [("Read", "3 lines"), ("Edit", "+1 −1"), ("Run", "1 failed, 41 passed")]


async def test_a_change_waits_for_your_answer_and_a_no_changes_nothing(client, ui, workdir):
    script = Script([ToolCall("w1", "write_file", {"path": "made.txt", "content": "hello"}), Done("tool_calls")],
                    [TextDelta("understood"), Done("stop")])
    ws = connect(ui, workdir, script, mode="manual")
    events = []
    task = asyncio.create_task(run_until_idle(client, ws.id, into=events))
    await asyncio.sleep(0.1)
    await client.post(f"/api/sessions/{ws.id}/send", json={"text": "make a file"})
    for _ in range(100):
        ask = next((e for e in events if e["t"] == "approval"), None)
        if ask:
            break
        await asyncio.sleep(0.05)
    assert ask["verb"] == "Write" and ask["edit"] is True and "+hello" in ask["preview"]
    assert not (workdir / "made.txt").exists(), "nothing is written before you say so"
    # While it waits, the session list says so, so another tab can tell where the question is.
    await client.post(f"/api/sessions/{ws.id}/rename", json={"name": "Waiting"})
    waiting = next(r for r in (await client.get("/api/sessions")).json()["sessions"] if r["id"] == ws.id)
    assert waiting["waiting"] is True and waiting["running"] is True
    answered = await client.post(f"/api/decisions/{ws.id}/{ask['id']}", json={"value": "no"})
    assert answered.json() == {"ok": True}
    await asyncio.wait_for(task, 15)
    assert not (workdir / "made.txt").exists()
    assert any(e["t"] == "decided" and e["id"] == ask["id"] for e in events)
    assert next(e for e in events if e["t"] == "tool_end")["error"] is True


async def test_yes_lets_the_change_through_and_always_stops_the_questions(client, ui, workdir):
    script = Script(
        [ToolCall("w1", "write_file", {"path": "one.txt", "content": "1"}), Done("tool_calls")],
        [ToolCall("w2", "write_file", {"path": "two.txt", "content": "2"}), Done("tool_calls")],
        [TextDelta("ok"), Done("stop")])
    ws = connect(ui, workdir, script, mode="manual")
    events = []
    task = asyncio.create_task(_collect(client, ws.id, events))
    await asyncio.sleep(0.1)
    await client.post(f"/api/sessions/{ws.id}/send", json={"text": "write two files"})
    first = await _wait_for(events, "approval")
    await client.post(f"/api/decisions/{ws.id}/{first['id']}", json={"value": "always"})
    await asyncio.wait_for(task, 20)
    assert (workdir / "one.txt").read_text() == "1" and (workdir / "two.txt").read_text() == "2"
    assert sum(1 for e in events if e["t"] == "approval") == 1, "always means it asked only once"


async def _collect(client, session, events):
    await run_until_idle(client, session, into=events)


async def _wait_for(events, kind, timeout=10):
    for _ in range(int(timeout / 0.05)):
        found = next((e for e in events if e["t"] == kind), None)
        if found:
            return found
        await asyncio.sleep(0.05)
    raise AssertionError(f"no {kind} event arrived")


async def test_stop_ends_a_turn_that_is_waiting_on_you(client, ui, workdir):
    script = Script([ToolCall("w1", "write_file", {"path": "never.txt", "content": "x"}), Done("tool_calls")])
    ws = connect(ui, workdir, script, mode="manual")
    events = []
    task = asyncio.create_task(_collect(client, ws.id, events))
    await asyncio.sleep(0.1)
    await client.post(f"/api/sessions/{ws.id}/send", json={"text": "write"})
    await _wait_for(events, "approval")
    assert (await client.post(f"/api/sessions/{ws.id}/stop", json={})).json() == {"stopped": True}
    await asyncio.wait_for(task, 10)
    assert any(e["t"] == "turn_done" and e["status"] == "cancelled" for e in events)
    assert not (workdir / "never.txt").exists() and not ws.pending and not ws.running
    assert (await client.post(f"/api/sessions/{ws.id}/stop", json={})).json() == {"stopped": False}


async def test_a_second_message_while_working_is_refused_not_lost(client, ui, workdir):
    gate = asyncio.Event()

    class Slow(Script):
        async def stream(self, *args, **kwargs):
            await gate.wait()
            yield TextDelta("late")
            yield Done("stop")

    ws = connect(ui, workdir, Slow([]))
    assert (await client.post(f"/api/sessions/{ws.id}/send", json={"text": "first"})).status_code == 202
    busy = await client.post(f"/api/sessions/{ws.id}/send", json={"text": "second"})
    assert busy.status_code == 409 and "still working" in busy.json()["error"]
    gate.set()
    await asyncio.wait_for(ws.task, 10)
    assert (await client.post(f"/api/sessions/{ws.id}/send", json={"text": "third"})).status_code == 202
    await asyncio.wait_for(ws.task, 10)


async def test_without_a_provider_it_says_so_instead_of_failing(client, ui, workdir):
    made = (await client.post("/api/sessions", json={})).json()
    sent = await client.post(f"/api/sessions/{made['id']}/send", json={"text": "hello"})
    assert sent.status_code == 409 and "/connect" in sent.json()["error"]
    assert (await client.post(f"/api/sessions/{made['id']}/send", json={"text": "  "})).status_code == 400


async def test_a_command_with_bang_runs_as_you_and_the_model_sees_it(client, ui, workdir):
    (workdir / "marker.txt").write_text("hello")
    ws = connect(ui, workdir, Script([TextDelta("ok"), Done("stop")]))
    events = []
    task = asyncio.create_task(_collect_until(client, ws.id, events, "idle"))
    await asyncio.sleep(0.1)
    assert (await client.post(f"/api/sessions/{ws.id}/send", json={"text": "!ls && echo done"})).status_code == 202
    await asyncio.wait_for(task, 15)
    end = next(e for e in events if e["t"] == "shell_end")
    assert end["exit"] == 0 and "marker.txt" in end["output"] and "done" in end["output"]
    record = user_shell.parse_record(ws.agent.session.messages[-1]["content"])
    assert record.command == "ls && echo done" and "marker.txt" in record.output
    items = (await client.get(f"/api/sessions/{ws.id}")).json()["items"]
    assert items[-1]["k"] == "shell" and items[-1]["command"] == "ls && echo done"


async def _collect_until(client, session, events, kind):
    async with client.stream("GET", f"/api/sessions/{session}/events?after=0", timeout=15) as res:
        async for line in res.aiter_lines():
            if line.startswith("data:"):
                event = json.loads(line[5:])
                events.append(event)
                if event["t"] == kind:
                    return


async def test_a_page_that_reloads_mid_turn_picks_the_turn_up_where_it_is(client, ui, workdir):
    gate = asyncio.Event()

    class Partial(Script):
        async def stream(self, *args, **kwargs):
            yield TextDelta("first half ")
            await gate.wait()
            yield TextDelta("second half")
            yield Done("stop")

    ws = connect(ui, workdir, Partial([]))
    await client.post(f"/api/sessions/{ws.id}/send", json={"text": "tell me"})
    for _ in range(100):
        if any(e["t"] == "answer" for e in ws.log.events):
            break
        await asyncio.sleep(0.05)
    snap = (await client.get(f"/api/sessions/{ws.id}")).json()
    assert snap["running"] is True and snap["items"] == [], "the turn in progress comes as events, not as history"
    assert [e["t"] for e in snap["live"]][:1] == ["user"] and "first half " in "".join(e.get("text", "") for e in snap["live"] if e["t"] == "answer")
    cursor = snap["cursor"]
    gate.set()
    await asyncio.wait_for(ws.task, 10)
    tail = []
    async with client.stream("GET", f"/api/sessions/{ws.id}/events?after={cursor}", timeout=10) as res:
        async for line in res.aiter_lines():
            if line.startswith("data:"):
                tail.append(json.loads(line[5:]))
                if tail[-1]["t"] == "status":
                    break
    assert "".join(e["text"] for e in tail if e["t"] == "answer") == "second half"
    assert "first half" not in json.dumps(tail), "nothing is sent twice"


async def test_mode_and_model_can_change_between_turns_but_not_during_one(client, ui, workdir):
    gate = asyncio.Event()

    class Slow(Script):
        async def stream(self, *args, **kwargs):
            await gate.wait()
            yield Done("stop")

    ws = connect(ui, workdir, Slow([]), mode="manual")
    changed = await client.post(f"/api/sessions/{ws.id}/mode", json={"mode": "plan"})
    assert changed.json()["status"]["mode"] == "plan" and changed.json()["status"]["mode_label"] == "plan"
    assert (await client.post(f"/api/sessions/{ws.id}/mode", json={"mode": "accept"})).json()["status"]["mode_label"] == "accept-edits"
    assert (await client.post(f"/api/sessions/{ws.id}/mode", json={"mode": "chaos"})).status_code == 400
    await client.post(f"/api/sessions/{ws.id}/send", json={"text": "go"})
    assert (await client.post(f"/api/sessions/{ws.id}/model", json={"provider": "test", "model": "m2"})).status_code == 409
    gate.set()
    await asyncio.wait_for(ws.task, 10)


async def test_the_footer_facts_come_from_the_workspace_and_the_session(client, ui, workdir):
    import subprocess
    subprocess.run(["git", "init", "-q", "-b", "trunk"], cwd=workdir, check=True)
    (workdir / "a.txt").write_text("1")
    (workdir / "b.txt").write_text("2")
    ws = connect(ui, workdir, Script([TextDelta("ok"), Done("stop")]))
    status = (await client.post(f"/api/sessions/{ws.id}/status", json={})).json()
    assert status["branch"] == "trunk" and status["changed"] == 2
    assert status["model"] == "test-model" and status["mode"] == "auto" and status["ready"] is True
    assert isinstance(status["ctx"], int) and 0 <= status["ctx"] <= 100


async def test_at_completion_finds_files_in_the_folder(client, workdir):
    (workdir / "src").mkdir()
    (workdir / "src/shell.py").write_text("x")
    (workdir / "src/other.py").write_text("x")
    (workdir / "README.md").write_text("x")
    found = (await client.get(f"/api/files?q=shell&root={workdir}")).json()["files"]
    assert found == ["src/shell.py"]
    assert set((await client.get(f"/api/files?q=&root={workdir}")).json()["files"]) == {"src/shell.py", "src/other.py", "README.md"}


# ---- units ------------------------------------------------------------------------------------

async def test_event_logs_resume_from_any_point_and_forget_the_oldest():
    log = EventLog()
    for n in range(5):
        log.append({"n": n})
    assert [i for i, _ in log.since(3)] == [3, 4] and log.next == 5
    waited = asyncio.create_task(log.wait(5, 5))
    await asyncio.sleep(0.05)
    assert not waited.done()
    log.append({"n": 5})
    await asyncio.wait_for(waited, 1)
    from eirene.webui import hub
    old = hub.LOG_LIMIT
    hub.LOG_LIMIT = 10
    try:
        small = EventLog()
        for n in range(25):
            small.append({"n": n})
        assert small.base == 15 and small.next == 25 and [i for i, _ in small.since(0)][0] == 15
    finally:
        hub.LOG_LIMIT = old


@pytest.mark.parametrize("name,result,error,diff,expected", [
    ("read_file", "File: a.py (1816 bytes, 214 lines)\n1\tx", False, "", "214 lines"),
    ("read_file", "File: a.py (1 line)", False, "", "1 line"),
    ("run_command", "42 passed in 0.5s", False, "", "42 passed"),
    ("run_command", "=== 1 failed, 41 passed in 0.31s ===", False, "", "1 failed, 41 passed"),
    ("run_command", "exit 2\nsome output\nnpm ERR! code E404", True, "", "npm ERR! code E404"),
    ("run_command", "exit 127", True, "", "exit 127"),
    ("run_command", "Still running as managed process abc. It has not finished.", False, "", "running in the background"),
    ("run_command", "", False, "", "no output"),
    ("run_command", "timed out after 30s and was killed\npartial", True, "", "timed out after 30s and was killed"),
    ("edit_file", "edited a.py", False, "-a\n+b\n+c", "+2 −1"),
    ("write_file", "created a.py", False, "+a\n+b\n+c", "+3 −0"),
    ("glob", "a.py\nb.py\nc.py", False, "", "3 files"),
    ("list_dir", "a\nb", False, "", "2 entries"),
    ("search_text", "a.py:1:x\nb.py:2:y", False, "", "2 matches"),
    ("search_text", "", False, "", "no matches"),
    ("web_fetch", "", False, "", ""),
    ("read_file", "blocked: plan mode makes no changes", True, "", "blocked · plan mode makes no changes"),
])
async def test_the_short_detail_after_a_tool_line(name, result, error, diff, expected):
    assert render.summary(name, result, error, diff) == expected


async def test_hidden_and_plan_tools_never_reach_the_page():
    from eirene.core import agent as agent_mod
    assert render.encode(agent_mod.ToolStarted("1", "poll_process", "x", "exec")) is None
    assert render.encode(agent_mod.ToolFinished("1", "read_output", "x", "r", False, 0.0)) is None
    assert render.encode(agent_mod.ToolStarted("1", "plan_update", "", "read")) is None
    assert render.encode(agent_mod.Answer("")) is None
    assert render.encode(agent_mod.Answer("hi")) == {"t": "answer", "text": "hi"}
    assert render.verb("mcp__docs__search") == "docs · search" and render.verb("mystery") == "mystery"


async def test_the_server_wrapper_refuses_nonsense_without_dying():
    async def handler(request):
        if request.path == "/boom":
            raise RuntimeError("secret internal detail")
        return json_response({"ok": True})

    server = Server(handler)
    port = await server.start()
    try:
        async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{port}") as http:
            boom = await http.get("/boom")
            assert boom.status_code == 500 and "secret" not in boom.text
            assert (await http.get("/fine")).json() == {"ok": True}
        reader, writer = await asyncio.open_connection("127.0.0.1", port)
        writer.write(b"GARBAGE\r\n\r\n")
        await writer.drain()
        assert b"400" in (await reader.read(200))
        writer.close()
        async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{port}") as http:
            assert (await http.get("/fine")).status_code == 200, "still serving"
    finally:
        await server.stop()


# ---- the command ------------------------------------------------------------------------------

async def test_the_webui_command_starts_shows_and_stops_the_interface(workdir):
    from eirene.commands import webui as command
    said = []
    app = SimpleNamespace(config=Config.load(), sandbox=SimpleNamespace(root=workdir), session=SimpleNamespace(id="term-1"),
                          agent=SimpleNamespace(session=SimpleNamespace(id="term-1")),
                          say=lambda text, *args: said.append(text))
    await command.run(app, "")
    ui = app._webui
    try:
        assert ui.running and any(f"localhost:{ui.port}" in line for line in said)
        assert any("#t=" in line for line in said), "the private link is shown"
        before = ui.port
        await command.run(app, "")
        assert app._webui is ui and ui.port == before, "running it again shows it again"
        await command.run(app, "status")
        assert "working" in said[-1]
        assert ui.hub.is_terminal("term-1") and not ui.hub.is_terminal("other")
        await command.run(app, "stop")
        assert not ui.running and app._webui is None
    finally:
        await ui.stop()
    from eirene.core.errors import CommandError
    with pytest.raises(CommandError):
        await command.run(app, "stop")
    with pytest.raises(CommandError):
        await command.run(app, "banana")
    with pytest.raises(CommandError):
        await command.run(app, "99999")


async def test_each_conversation_has_its_own_settings_and_starts_sandboxed(workdir):
    live = Config.load()
    live.set("permissions", "full-access")
    web = WebUI(live, workdir, reserved=lambda: set())
    one = web.hub.new(str(workdir))
    two = web.hub.new(str(workdir))
    assert one.agent.config is not live and one.agent.config is not two.agent.config
    assert one.agent.config.get("permissions") == "sandboxed", "full access is not inherited"
    assert live.get("permissions") == "full-access"
    # A grant for one response, made while a web agent works, never touches the terminal's settings.
    one.agent._grant_turn_access()
    assert one.agent.config.get("permissions") == "full-access"
    assert live.get("permissions") == "full-access" and two.agent.config.get("permissions") == "sandboxed"
    live.set("permissions", "sandboxed")
    one.agent.config.set("theme", "nord")
    assert live.get("theme") != "nord"
    await web.hub.close()


async def test_only_connections_with_something_saved_are_offered(workdir):
    config = Config.load()
    config.provider_config("kimi")           # an empty placeholder
    config.set_provider("groq", api_key="gsk-x", model="openai/gpt-oss-120b")
    web = WebUI(config, workdir)
    assert [p["key"] for p in web.hub.providers()] == ["groq"]


# ---- the terminal's commands, run from the page -------------------------------------------------

async def _command(client, ws, text, *, answers=(), until="idle"):
    """Send a slash command and follow it, answering any question it asks."""
    events = []
    answers = list(answers)

    async def follow():
        async with client.stream("GET", f"/api/sessions/{ws.id}/events?after={ws.log.next}", timeout=20) as res:
            async for line in res.aiter_lines():
                if not line.startswith("data:"):
                    continue
                event = json.loads(line[5:])
                events.append(event)
                if event["t"] in ("choice", "text") and answers:
                    value = answers.pop(0)
                    body = value if isinstance(value, dict) else {"value": value}
                    await client.post(f"/api/decisions/{ws.id}/{event['id']}", json=body)
                if event["t"] == until:
                    return
    task = asyncio.create_task(follow())
    await asyncio.sleep(0.1)
    sent = await client.post(f"/api/sessions/{ws.id}/send", json={"text": text})
    assert sent.status_code == 202, sent.text
    await asyncio.wait_for(task, 20)
    return events


async def test_the_command_list_is_the_terminals_list(client, ui, workdir):
    from eirene.commands import commands as terminal_commands
    ws = connect(ui, workdir, Script([Done("stop")]))
    web = (await client.get(f"/api/commands?session={ws.id}")).json()["commands"]
    from eirene.webui.commands import WebApp
    terminal = [c.name for c in terminal_commands(WebApp(ui.hub, ws))]
    assert [c["name"] for c in web] == terminal, "the same commands, in the same order"
    assert {"connect", "model", "compact", "usage", "plan", "sessions", "agents", "btw", "clear", "review"} <= {c["name"] for c in web}
    by = {c["name"]: c for c in web}
    assert by["exit"]["terminal"] and "terminal" in by["exit"]["reason"]
    assert by["permissions"]["terminal"] and "never from a browser" in by["permissions"]["reason"]
    assert not by["usage"]["terminal"] and by["btw"]["args"] is True and by["pwd"]["args"] is False
    assert all(c["summary"] and c["usage"].startswith("/") for c in web)


async def test_a_command_that_only_says_something_says_it_here(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    events = await _command(client, ws, "/pwd", until="status")
    assert any(e["t"] == "notice" and e["text"] == str(workdir) for e in events)


async def test_a_command_that_asks_you_to_pick_waits_for_the_pick(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]), mode="manual")
    events = await _command(client, ws, "/agents", answers=["plan"], until="status")
    ask = next(e for e in events if e["t"] == "choice")
    assert {i["value"] for i in ask["items"]} >= {"auto", "manual", "accept", "plan"}
    assert all({"value", "label", "hint"} <= set(i) for i in ask["items"])
    assert ws.agent.mode.value == "plan", "the terminal's own handler changed the mode"
    assert any(e["t"] == "status" and e["mode"] == "plan" for e in events)


async def test_cancelling_a_question_ends_the_command_quietly(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]), mode="manual")
    events = await _command(client, ws, "/agents", answers=[""], until="status")
    assert ws.agent.mode.value == "manual" and events[-1]["t"] == "status"
    assert not ws.pending


async def test_usage_arrives_as_numbers_for_a_floating_window(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    events = await _command(client, ws, "/usage", until="status")
    usage = next(e for e in events if e["t"] == "usage")
    assert usage["session"] == str(ws.agent.session.id) and usage["turns"] == 0 and usage["sent"] is False
    assert {"input", "output", "total", "context", "open_for", "models", "cost", "share"} <= set(usage)


async def test_other_terminal_popups_become_floating_windows(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    events = await _command(client, ws, "/sandbox", until="status")
    popup = next(e for e in events if e["t"] == "popup")
    assert popup["title"] == "sandbox" and popup["text"].strip()


async def test_clear_forgets_the_conversation_as_in_the_terminal(client, ui, workdir):
    ws = connect(ui, workdir, Script([TextDelta("hello"), Done("stop")]))
    await _command(client, ws, "say hi", until="status")
    assert ws.agent.session.path.exists()
    events = await _command(client, ws, "/clear", until="status")
    assert any(e["t"] == "cleared" for e in events)
    assert ws.agent.session.messages == [] and not ws.agent.session.path.exists()


async def test_a_side_question_streams_and_is_not_saved(client, ui, workdir):
    ws = connect(ui, workdir, Script([TextDelta("a short "), TextDelta("answer"), Done("stop")]))
    events = await _command(client, ws, "/btw what is chmod 755", until="aside_end")
    assert next(e for e in events if e["t"] == "aside_start")["question"] == "what is chmod 755"
    assert "".join(e["text"] for e in events if e["t"] == "aside") == "a short answer"
    assert ws.agent.session.messages == []


async def test_commands_that_need_the_terminal_say_so_and_change_nothing(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    ui.config.set("permissions", "sandboxed")
    for name, words in (("/permissions full-access", "never from a browser"), ("/exit", "terminal"), ("/restart", "terminal"),
                        ("/update", "terminal"), ("/config", "Settings")):
        events = await _command(client, ws, name, until="status")
        note = next(e for e in events if e["t"] == "notice")
        assert words in note["text"] and note["kind"] == "warn", name
    assert ui.config.get("permissions") == "sandboxed" and ws.agent.config.get("permissions") == "sandboxed"


async def test_an_unknown_command_gets_the_terminals_hint(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    events = await _command(client, ws, "/compcat", until="status")
    assert any(e["t"] == "notice" and "did you mean /compact" in e["text"] for e in events)


async def test_a_command_can_run_while_a_turn_is_working_but_not_two_commands(client, ui, workdir):
    gate = asyncio.Event()

    class Slow(Script):
        async def stream(self, *args, **kwargs):
            await gate.wait()
            yield Done("stop")

    ws = connect(ui, workdir, Slow([]), mode="manual")
    await client.post(f"/api/sessions/{ws.id}/send", json={"text": "work"})
    first = await client.post(f"/api/sessions/{ws.id}/send", json={"text": "/agents"})
    assert first.status_code == 202, "as in the terminal, a command can run during a turn"
    for _ in range(100):
        if ws.pending:
            break
        await asyncio.sleep(0.05)
    second = await client.post(f"/api/sessions/{ws.id}/send", json={"text": "/pwd"})
    assert second.status_code == 409 and "command is still running" in second.json()["error"]
    gate.set()
    await client.post(f"/api/sessions/{ws.id}/stop", json={})


async def test_a_secret_typed_into_the_page_never_reaches_the_log(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    events = []

    async def follow():
        async with client.stream("GET", f"/api/sessions/{ws.id}/events?after=0", timeout=15) as res:
            async for line in res.aiter_lines():
                if line.startswith("data:"):
                    events.append(json.loads(line[5:]))
                    if events[-1]["t"] == "text":
                        await client.post(f"/api/decisions/{ws.id}/{events[-1]['id']}", json={"value": "sk-very-secret-key"})
                    if events[-1]["t"] == "idle":
                        return
    task = asyncio.create_task(follow())
    await asyncio.sleep(0.1)

    async def command_that_asks():
        app = __import__("eirene.webui.commands", fromlist=["WebApp"]).WebApp(ui.hub, ws)
        return await app.ask_text("API key", secret=True)
    ws.command = asyncio.ensure_future(command_that_asks())
    assert await asyncio.wait_for(ws.command, 10) == "sk-very-secret-key"
    ui.hub._emit(ws, {"t": "idle"})
    await asyncio.wait_for(task, 10)
    ask = next(e for e in events if e["t"] == "text")
    assert ask["secret"] is True and "sk-very-secret-key" not in json.dumps(events)


async def test_the_page_follows_the_config_for_its_settings(client, ui):
    listing = (await client.get("/api/settings")).json()
    keys = [row["key"] for row in listing["settings"]]
    assert {"theme", "mode", "max_iterations", "max_tokens", "shell_timeout", "fast_mode", "auto_compact",
            "context_warning", "local_tier", "request_timeout", "retry_attempts"} <= set(keys)
    assert listing["about"]["config_file"].endswith("config.json")
    changed = await client.post("/api/settings", json={"max_iterations": 25, "auto_compact": False, "theme": "nord", "mode": "accept"})
    assert changed.json()["changed"] == {"max_iterations": 25, "auto_compact": False, "theme": "nord", "mode": "accept"}
    saved = Config.load()
    assert (saved.get("max_iterations"), saved.get("auto_compact"), saved.get("theme"), saved.get("mode")) == (25, False, "nord", "accept")
    assert (await client.get("/api/state")).json()["theme"] == "nord"
    stored = json.loads(paths.config_file().read_text())
    assert stored["interface"]["theme"] == "nord" and stored["agent"]["max_steps"] == 25


@pytest.mark.parametrize("body", [{"nothing": 1}, {"max_iterations": -5}, {"max_iterations": "many"}, {"max_iterations": True},
                                  {"auto_compact": "yes"}, {"theme": "no-such-theme"}, {"mode": "chaos"}, {"local_tier": "huge"},
                                  {"max_tokens": 10}, {"permissions": "full-access"}, {"isolate_network": False}])
async def test_settings_that_make_no_sense_or_weaken_the_sandbox_are_refused(client, ui, body):
    before = json.dumps(ui.config.data, sort_keys=True, default=str)
    refused = await client.post("/api/settings", json=body)
    assert refused.status_code == 400 and refused.json()["error"]
    assert json.dumps(ui.config.data, sort_keys=True, default=str) == before


async def test_a_conversation_can_be_exported_for_download(client, workdir):
    session = saved_session(workdir, "Export me", [("u", "question one"), ("a", "answer one")])
    md = await client.get(f"/api/sessions/{session.id}/export?format=markdown")
    assert md.status_code == 200 and "text/markdown" in md.headers["content-type"]
    assert 'attachment; filename="' in md.headers["content-disposition"] and md.headers["content-disposition"].endswith('.md"')
    assert "# Export me" in md.text and "question one" in md.text and "answer one" in md.text
    js = await client.get(f"/api/sessions/{session.id}/export?format=json")
    assert js.headers["content-type"].startswith("application/json") and js.headers["content-disposition"].endswith('.json"')
    body = js.json()
    assert body["name"] == "Export me" and [m["role"] for m in body["messages"]] == ["user", "assistant"]
    assert (await client.get("/api/sessions/nosuchsession1/export")).status_code == 404


async def test_git_details_appear_only_for_a_projects_own_repository(client, ui, workdir, tmp_path, monkeypatch):
    import subprocess
    plain = tmp_path / "plain"
    plain.mkdir()
    ws = connect(ui, plain, Script([Done("stop")]))
    status = (await client.post(f"/api/sessions/{ws.id}/status", json={})).json()
    assert status["branch"] == "" and status["changed"] == 0, "a folder that is not a repository shows nothing"
    # A repository that merely encloses the folder, such as dotfiles in the home folder, does not count.
    home = tmp_path / "home"
    (home / "deep" / "project").mkdir(parents=True)
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=home, check=True)
    (home / "dotfile").write_text("x")
    monkeypatch.setattr("pathlib.Path.home", classmethod(lambda cls: home))
    ws2 = connect(ui, home / "deep" / "project", Script([Done("stop")]))
    assert (await client.post(f"/api/sessions/{ws2.id}/status", json={})).json()["branch"] == ""
    # The same repository is the folder's own when the folder is its root.
    ui.hub._git.clear()
    ws3 = connect(ui, home, Script([Done("stop")]))
    assert (await client.post(f"/api/sessions/{ws3.id}/status", json={})).json()["branch"] == "main"
    # And a project folder inside a repository that is not the home folder counts.
    repo = tmp_path / "repo"
    (repo / "pkg").mkdir(parents=True)
    subprocess.run(["git", "init", "-q", "-b", "trunk"], cwd=repo, check=True)
    ui.hub._git.clear()
    ws4 = connect(ui, repo / "pkg", Script([Done("stop")]))
    assert (await client.post(f"/api/sessions/{ws4.id}/status", json={})).json()["branch"] == "trunk"


# ---- attachments ---------------------------------------------------------------------------------
async def _upload(client, ws, name, data):
    return await client.post(f"/api/sessions/{ws.id}/attachments", params={"name": name},
                             content=data, headers={"Content-Type": "application/octet-stream"})


async def test_an_uploaded_file_goes_to_the_model_with_the_next_message(client, ui, workdir):
    script = Script([TextDelta("Read it."), Done("stop")])
    ws = connect(ui, workdir, script)
    up = await _upload(client, ws, "../notes.txt", b"remember the milk")
    assert up.status_code == 201
    item = up.json()
    assert item["name"] == "notes.txt" and item["size"] == 17 and item["mime_type"] == "text/plain"
    events = []
    task = asyncio.create_task(run_until_idle(client, ws.id, into=events))
    await asyncio.sleep(0.1)
    sent = await client.post(f"/api/sessions/{ws.id}/send", json={"text": "what is in it?", "files": [item["id"]]})
    assert sent.status_code == 202
    await asyncio.wait_for(task, 15)
    assert events[0]["t"] == "user" and events[0]["text"] == "what is in it?" and events[0]["files"] == ["notes.txt"]
    told = script.histories[0][-1]["content"]
    assert "attachment_id=" + item["id"] in told and "notes.txt" in told
    assert paths.home().joinpath("attachments", f"{item['id']}.bin").read_bytes() == b"remember the milk"
    # What comes back on reload is the message as written, with the file beside it.
    snap = (await client.get(f"/api/sessions/{ws.id}")).json()
    assert snap["items"][0] == {"k": "user", "text": "what is in it?", "files": ["notes.txt"]}
    # A file goes with one message only.
    assert ws.uploads == {}


async def test_a_file_alone_is_a_message_and_a_removed_file_is_not_sent(client, ui, workdir):
    script = Script([TextDelta("ok"), Done("stop")])
    ws = connect(ui, workdir, script)
    keep = (await _upload(client, ws, "a.png", b"\x89PNG....")).json()
    gone = (await _upload(client, ws, "b.txt", b"secret")).json()
    assert (await client.delete(f"/api/sessions/{ws.id}/attachments", params={"id": gone["id"]})).json() == {"ok": True}
    events = []
    task = asyncio.create_task(run_until_idle(client, ws.id, into=events))
    await asyncio.sleep(0.1)
    sent = await client.post(f"/api/sessions/{ws.id}/send", json={"text": "", "files": [keep["id"], gone["id"], "f" * 32]})
    assert sent.status_code == 202
    await asyncio.wait_for(task, 15)
    assert events[0]["files"] == ["a.png"] and "attached file" in events[0]["text"]
    told = script.histories[0][-1]["content"]
    assert keep["id"] in told and gone["id"] not in told


async def test_uploads_are_checked_before_they_are_kept(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    assert (await _upload(client, ws, "e.txt", b"")).status_code == 400
    ui.config.set("max_attachment_bytes", 10)
    big = await _upload(client, ws, "big.bin", b"x" * 11)
    assert big.status_code == 400 and "limit" in big.json()["error"]
    ui.config.set("max_attachment_bytes", 20_000_000)
    for n in range(10):
        assert (await _upload(client, ws, f"f{n}.txt", b"x")).status_code == 201
    over = await _upload(client, ws, "one-more.txt", b"x")
    assert over.status_code == 400 and "10 files" in over.json()["error"]
    assert (await client.get("/api/state")).json()["attachLimit"] == 20_000_000


async def test_files_do_not_go_with_a_command_and_need_the_key_and_a_live_session(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    item = (await _upload(client, ws, "a.txt", b"x")).json()
    refused = await client.post(f"/api/sessions/{ws.id}/send", json={"text": "/pwd", "files": [item["id"]]})
    assert refused.status_code == 400 and ws.uploads
    async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{ui.port}/{ui.prefix}", timeout=10) as bare:
        assert (await _upload(bare, ws, "a.txt", b"x")).status_code == 401
    assert (await client.post("/api/sessions/nothere1/attachments", params={"name": "a"}, content=b"x")).status_code in {404, 409}


async def test_the_bundled_font_is_served_to_the_page(client):
    css = (await client.get("/app.css")).text
    for name in ("Geist.ttf", "GeistMono.ttf", "JetBrainsMono.ttf"):
        res = await client.get("/" + name)
        assert res.status_code == 200 and res.content[:4] in {b"\x00\x01\x00\x00", b"true", b"OTTO"}
        assert name in css


# ---- the secret path prefix ----------------------------------------------------------------------

async def test_every_path_starts_with_five_random_hex_digits(ui):
    import re
    assert re.fullmatch(r"[0-9a-f]{5}", ui.prefix)
    assert f"/{ui.prefix}/#t=" in ui.url
    async with httpx.AsyncClient(base_url=f"http://127.0.0.1:{ui.port}", headers={"X-Eirene-Token": ui.token}) as bare:
        for path in ("/", "/app.js", "/api/state", "/00000/", f"/{ui.prefix[:-1]}/", f"/{ui.prefix}x/"):
            assert (await bare.get(path)).status_code == 404, path
        assert (await bare.get(f"/{ui.prefix}/")).status_code == 200
        assert (await bare.get(f"/{ui.prefix}/api/state")).status_code == 200
        assert (await bare.get(f"/{ui.prefix}", follow_redirects=False)).status_code == 308


async def test_each_run_picks_its_own_prefix(workdir):
    prefixes = {WebUI(Config.load(), workdir).prefix for _ in range(20)}
    assert len(prefixes) > 1


# ---- the terminal and the browser share one conversation ---------------------------------------------

def fake_terminal(workdir):
    session = Session.create(workdir)
    sent, stopped = [], []
    app = SimpleNamespace(
        agent=SimpleNamespace(session=session, ready=True, mode=SimpleNamespace(value="manual"), provider_key="test", model="m"),
        busy_for_web=lambda: False, web_submit=lambda text, items: sent.append(text),
        web_stop=lambda: stopped.append(1) or True, refresh_mode_line=lambda: None)
    return app, sent, stopped


async def test_the_terminals_conversation_is_the_same_object_in_the_browser(workdir):
    app, sent, _ = fake_terminal(workdir)
    web = WebUI(Config.load(), workdir, terminal=app)
    try:
        ws = web.hub.get(app.agent.session.id)
        assert ws is not None and ws.agent is app.agent and ws.external is app
        assert web.hub.snapshot(ws.id)["readonly"] is False
        await web.hub.send(ws, "hello from the browser")
        assert sent == ["hello from the browser"], "it goes in through the terminal's own input"
        from eirene.core.errors import EireneError
        with pytest.raises(EireneError):
            await web.hub.send(ws, "/permissions")
        assert app.agent.session.id in web._state()["terminal"]
    finally:
        await web.stop()


async def test_what_the_terminal_does_is_streamed_to_the_page(workdir):
    from eirene.core import agent as agent_mod
    app, _, _ = fake_terminal(workdir)
    web = WebUI(Config.load(), workdir, terminal=app)
    try:
        hub = web.hub
        hub.mirror_begin("fix it")
        hub.mirror_event(agent_mod.Answer("done"))
        hub.mirror_end()
        kinds = [event["t"] for _, event in hub.bridge().log.since(0)]
        assert kinds[:2] == ["user", "phase"] and "answer" in kinds and kinds[-1] == "idle"
        first = hub.bridge().log.since(0)[0][1]
        assert first["text"] == "fix it"
    finally:
        await web.stop()


async def test_a_question_is_asked_in_both_places_and_the_first_answer_wins(workdir):
    app, _, _ = fake_terminal(workdir)
    web = WebUI(Config.load(), workdir, terminal=app)
    try:
        hub = web.hub
        ws = hub.bridge()
        never = asyncio.Event()

        async def terminal_side():
            await never.wait()
            return "terminal"

        event = hub.approval_event("run_command", "ls", "", "")
        task = asyncio.ensure_future(hub.ask_both(event, terminal_side()))
        await asyncio.sleep(0.05)
        key = next(iter(ws.pending))
        assert hub.answer(ws.id, key, "yes")
        assert await task == "yes"
        assert not ws.pending

        async def quick():
            return "no"

        assert await hub.ask_both(event, quick()) == "no"
        assert not ws.pending, "the page's copy of the question was closed"
    finally:
        await web.stop()


async def test_a_theme_chosen_in_the_page_restyles_the_terminal_and_every_page(workdir):
    app, _, _ = fake_terminal(workdir)
    seen = []
    app.refresh = lambda **kw: seen.append(kw)
    web = WebUI(Config.load(), workdir, terminal=app)
    try:
        ws = web.hub.bridge()
        other = web.hub.new(str(workdir))
        web.hub.change_setting("theme", "nord")
        from eirene.ui.theme import THEMES
        assert app.theme == THEMES["nord"].name and seen
        for session in (ws, other):
            assert {"t": "theme", "key": "nord"} in [event for _, event in session.log.since(0)]
        web.hub.theme_changed("dracula")
        assert {"t": "theme", "key": "dracula"} in [event for _, event in ws.log.since(0)]
    finally:
        await web.stop()


async def test_file_suggestions_come_only_from_folders_the_interface_has_open(client, workdir, tmp_path):
    (workdir / "mine.txt").write_text("x")
    other = tmp_path / "elsewhere"
    other.mkdir()
    (other / "secret.txt").write_text("x")
    ok = await client.get("/api/files", params={"root": str(workdir), "q": "mine"})
    assert ok.status_code == 200 and "mine.txt" in ok.json()["files"]
    assert (await client.get("/api/files", params={"q": "mine"})).status_code == 200
    for outside in (str(other), "/etc", "/"):
        refused = await client.get("/api/files", params={"root": outside, "q": "s"})
        assert refused.status_code == 400


async def test_subagents_and_bg_answer_in_the_browser(client, ui, workdir):
    ws = connect(ui, workdir, Script([Done("stop")]))
    events = await _command(client, ws, "/subagents", until="status")
    assert any(e["t"] == "notice" and "hierarchy" in e["text"].lower() for e in events)
    events = await _command(client, ws, "/bg", until="status")
    note = next(e for e in events if e["t"] == "notice")
    assert note["kind"] == "warn" and "terminal" in note["text"]


def test_terminal_boxes_become_plain_lines():
    from eirene.webui.commands import unframe
    box = "╭─ sandbox ──────╮\n│ Status   Ready │\n├────────────────┤\n│ Mode     auto  │\n╰────────────────╯"
    assert unframe(box) == "Status   Ready\n\nMode     auto"


async def test_the_terminals_accessibility_settings_reach_the_page(ui, client):
    assert (await client.get("/api/state")).json()["calm"] is False
    ui.config.set("reduce_motion", True)
    assert (await client.get("/api/state")).json()["calm"] is True
    ui.config.set("reduce_motion", False)
    ui.config.set("accessible_icons", True)
    assert (await client.get("/api/state")).json()["calm"] is True
    css = (await client.get("/app.css")).text
    assert ":root[data-calm]" in css and "prefers-reduced-motion" in css


async def test_the_page_can_speak_to_a_screen_reader_and_blur_behind_a_side_question(client):
    page = (await client.get("/")).text
    assert 'id="announce"' in page and 'aria-live="polite"' in page
    assert 'id="announceNow"' in page and 'aria-live="assertive"' in page
    script = (await client.get("/app.js")).text
    assert "Approval needed" in script and "function announce(" in script
    assert "!c.terminal && c.name.startsWith(typed)" in script, "the menu offers only what runs in the browser"
    css = (await client.get("/app.css")).text
    assert ".float-veil" in css and "backdrop-filter: blur" in css and ".sr-only" in css
