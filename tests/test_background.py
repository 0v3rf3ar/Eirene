"""/bg, eirene ls and eirene --resume: a session that keeps running without its terminal."""

from __future__ import annotations

import io
import json
import os
import socket
import sys
import threading
import time

import pytest

from eirene import background_cli, detach
from eirene.core import background, paths
from eirene.core.background import Entry
from eirene.core.errors import CommandError
from eirene.core.session import Session
from eirene.providers.base import Done, TextDelta
from test_agent import Script
from test_tui import start

SID = "0123abcd-0000-4000-8000-000000000001"
SID2 = "0123abef-0000-4000-8000-000000000002"


def entry(session_id=SID, **fields) -> Entry:
    base = dict(id=session_id, name="Fix tests", cwd="/work", pid=os.getpid(), state=background.WORKING,
                detail="run_command pytest", task="fix the failing tests", detached_at=time.time() - 120)
    base.update(fields)
    return Entry(**base)


# -- the registry -----------------------------------------------------------------------------------

def test_a_record_survives_a_round_trip_and_bad_values_are_ignored():
    background.write(entry(attached=True))
    got = background.read(SID)
    assert got is not None and got.name == "Fix tests" and got.attached is True
    background.record_path(SID).write_text(json.dumps({"id": SID, "pid": "x", "state": 5, "updated": "now",
                                                       "unknown": 1, "name": ["a"], "attached": "yes"}))
    damaged = background.read(SID)
    assert damaged is not None and damaged.pid == 0 and damaged.state == background.IDLE and not damaged.attached
    background.record_path(SID).write_text("[" * 50000)
    assert background.read(SID) is None
    assert background.read("../../etc/passwd") is None            # an id is never a path


@pytest.mark.parametrize("bad", ["", "..", "a/b", "x" * 80, "zz", "0123 abcd", "0123\x00"])
def test_only_session_ids_name_files(bad):
    with pytest.raises(background.BackgroundError):
        background.record_path(bad)


def test_the_socket_path_stays_short_enough_for_any_unix(tmp_path, monkeypatch):
    assert len(background.socket_path(123)) <= background.SOCKET_LIMIT
    long = tmp_path / ("deep" * 30)
    monkeypatch.setattr(paths, "background_dir", lambda: long)
    path = background.socket_path(123)
    assert len(path) <= background.SOCKET_LIMIT and path.endswith("-123.sock")


def test_a_program_is_live_only_while_its_process_runs_and_reports():
    assert entry().live and entry().status == "working" and entry().where == "background"
    assert entry(attached=True).where == "terminal" and entry(attached=True).status == "working"
    assert not entry(pid=0).live
    assert not entry(updated=time.time() - background.STALE - 5).live      # silent for too long
    gone = entry(pid=2 ** 22 + 12345)                                      # no such process
    assert not gone.live and gone.status == "lost"


def test_listing_orders_by_activity_and_drops_records_of_programs_long_gone():
    background.write(entry(SID, updated=time.time() - 5))
    background.write(entry(SID2, updated=time.time() - 1, attached=True))
    dead = "0123abee-0000-4000-8000-000000000003"
    background.write(entry(dead, pid=2 ** 22 + 7, updated=time.time() - 7200))
    assert [item.id for item in background.entries()] == [SID2, SID]
    assert not background.record_path(dead).exists()                       # a crashed program's leftovers
    assert [item.id for item in background.entries(include_attached=False)] == [SID]
    assert background.running_ids() == {SID, SID2} and background.is_running(SID)


def test_ids_resolve_by_full_value_or_a_unique_prefix():
    background.write(entry(SID))
    background.write(entry(SID2))
    assert background.resolve(SID)[0].id == SID
    assert background.resolve("0123abcd")[0].id == SID
    assert background.resolve("0123ab")[0] is None and len(background.resolve("0123ab")[1]) == 2
    assert background.resolve("012") == (None, [])                         # too short to guess
    assert background.resolve("ffff") == (None, [])


def test_the_table_is_short_and_never_carries_terminal_commands():
    nasty = "\x1b[2J\x1b]52;c;ZXZpbA==\x07 Fix\x00 the‮ bug\nsecond line"
    text = background.table([entry(name=nasty, detail=nasty), entry(SID2, state=background.WAITING,
                                                                    detail="needs your answer", name="")], home="/work")
    assert SID[:8] in text and SID2[:8] in text and "working" in text and "waiting" in text and "Fix the" in text
    assert all(ch not in text for ch in "\x1b\x07\x00‮") and all(len(line) < 160 for line in text.splitlines())
    assert background.age(5) == "5s" and background.age(125) == "2m" and background.age(7300) == "2h"


# -- eirene ls -------------------------------------------------------------------------------------

def run_cli(*argv):
    from eirene.__main__ import main
    out, err = io.StringIO(), io.StringIO()
    real = sys.stdout, sys.stderr
    sys.stdout, sys.stderr = out, err
    try:
        code = main(list(argv))
    finally:
        sys.stdout, sys.stderr = real
    return code, out.getvalue(), err.getvalue()


def test_ls_says_so_when_nothing_is_running():
    code, out, _ = run_cli("ls")
    assert code == 0 and "no sessions are running" in out and "/bg" in out
    assert "in the background" in run_cli("ls", "--background")[1]


def test_ls_lists_every_running_session_where_it_is_and_what_it_is_doing():
    background.write(entry(SID, detail="writing a reply"))                    # in the background, mid-answer
    background.write(entry(SID2, attached=True, state=background.IDLE, detail=""))   # open in a terminal
    code, out, _ = run_cli("ls")
    assert code == 0 and SID[:8] in out and SID2[:8] in out and "working" in out and "idle" in out
    assert "SESSION" in out and "● " + SID[:8] in out and "○ " + SID2[:8] in out and "eirene --resume SESSION" in out
    only = run_cli("ls", "--background")[1]
    assert SID[:8] in only and SID2[:8] not in only
    rows = json.loads(run_cli("ls", "--json")[1])
    assert {row["id"]: (row["status"], row["where"]) for row in rows} == {
        SID: ("working", "background"), SID2: ("idle", "terminal")}


def test_resume_accepts_a_unique_prefix_and_explains_an_ambiguous_one():
    background.write(entry(SID))
    background.write(entry(SID2, name="x\x1b[2Jy"))
    assert background_cli.resolve_id("0123abcd") == SID
    err = io.StringIO()
    assert background_cli.resolve_id("0123ab", err) is None and SID in err.getvalue() and SID2 in err.getvalue()
    assert "\x1b" not in err.getvalue()
    assert background_cli.resolve_id("not-a-background-id") == "not-a-background-id"


# -- eirene --resume: attach, or open the saved session -------------------------------------------------

def test_a_session_nobody_holds_is_opened_the_ordinary_way():
    assert background_cli.attach_if_running(SID, out=io.StringIO()) is None


def test_a_record_whose_program_is_gone_is_cleared_and_the_saved_session_is_opened():
    background.write(entry(pid=2 ** 22 + 99))
    out = io.StringIO()
    assert background_cli.attach_if_running(SID, out=out) is None
    assert "is gone" in out.getvalue() and background.read(SID) is None


def test_a_session_open_in_another_terminal_is_not_taken_by_surprise():
    background.write(entry(attached=True))
    err = io.StringIO()
    assert background_cli.attach_if_running(SID, err=err) == 1 and "another terminal" in err.getvalue()


def test_a_running_program_is_attached_to(monkeypatch):
    background.write(entry(socket="/tmp/x.sock"))
    seen = []
    monkeypatch.setattr(detach, "attach", lambda found, **kw: seen.append(found.id) or 7)
    assert background_cli.attach_if_running(SID) == 7 and seen == [SID]


def test_resume_opens_a_session_in_its_own_folder(workdir, monkeypatch):
    session = Session.create(workdir)
    session.add_user("hi")
    session.close()
    assert background_cli.session_workspace(session.id) == workdir.resolve()
    opened = {}
    monkeypatch.setattr("eirene.__main__.open_session", lambda sandbox, resume: opened.update(s=sandbox, r=resume) or 0)
    monkeypatch.setattr(sys.stdout, "isatty", lambda: True, raising=False)
    elsewhere = workdir.parent
    monkeypatch.chdir(elsewhere)
    from eirene.__main__ import main
    assert main(["--resume", session.id]) == 0
    assert opened == {"s": workdir.resolve(), "r": session.id}
    opened.clear()
    assert main(["--resume", session.id, "-C", str(elsewhere)]) == 0         # an explicit -C wins
    assert opened["s"] == elsewhere.resolve()


# -- the client talking to a program --------------------------------------------------------------------------

class FakeProgram:
    """The program's end of the socket: reads the terminal handed over, then says what it is told to."""

    def __init__(self, path, events, *, stay: float = 0.0):
        self.path, self.events, self.stay = path, events, stay
        self.hello, self.received_fds, self.heard = {}, [], b""
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server.bind(path)
        self.server.listen(1)
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def _serve(self):
        conn, _ = self.server.accept()
        data, fds, _, _ = socket.recv_fds(conn, 4096, 4)
        self.hello, self.received_fds = json.loads(data), fds
        for event in self.events:
            conn.sendall((json.dumps(event) + "\n").encode())
        conn.settimeout(self.stay or 0.2)
        try:
            self.heard = conn.recv(64)
        except OSError:
            pass
        conn.close()


@pytest.fixture
def terminal(monkeypatch):
    monkeypatch.setattr(detach, "_on_terminal", lambda: True)


@pytest.mark.parametrize("events,code,words", [
    ([{"event": "attached"}, {"event": "exit", "code": 3}], 3, ""),
    ([{"event": "attached"}, {"event": "detached"}], 0, ""),
    ([{"event": "attached"}, {"event": "taken"}], 0, "another terminal"),
    ([{"event": "error", "message": "no luck"}], 1, "no luck"),
])
def test_the_client_follows_what_the_program_says(tmp_path, terminal, events, code, words):
    path = str(tmp_path / "p.sock")
    fake = FakeProgram(path, events)
    out, err = io.StringIO(), io.StringIO()
    got = detach.attach(entry(socket=path), out=out, err=err)
    assert got == code and words in out.getvalue() + err.getvalue()
    assert fake.hello["cmd"] == "attach" and len(fake.received_fds) == 1       # the terminal itself was handed over
    os.close(fake.received_fds[0])


def test_the_client_reports_a_program_that_vanished_without_a_word(tmp_path, terminal):
    path = str(tmp_path / "p.sock")
    FakeProgram(path, [{"event": "attached"}])
    err = io.StringIO()
    assert detach.attach(entry(socket=path), out=io.StringIO(), err=err) == 1
    assert "ended" in err.getvalue()


def test_the_client_says_when_the_program_cannot_be_reached(tmp_path, terminal):
    err = io.StringIO()
    assert detach.attach(entry(socket=str(tmp_path / "nothing.sock")), err=err) == 1
    assert "cannot reach" in err.getvalue()


def test_the_client_needs_a_terminal(tmp_path):
    err = io.StringIO()
    assert detach.attach(entry(socket="/tmp/x"), err=err) == 2 and "terminal" in err.getvalue()


def test_a_resize_is_passed_on_to_the_program(tmp_path, terminal):
    import signal as _signal
    path = str(tmp_path / "p.sock")
    fake = FakeProgram(path, [{"event": "attached"}], stay=5)
    threading.Timer(0.4, lambda: os.kill(os.getpid(), _signal.SIGWINCH)).start()
    previous = _signal.getsignal(_signal.SIGWINCH)
    try:
        detach.attach(entry(socket=path), out=io.StringIO(), err=io.StringIO())   # the program hangs up once it has heard
    finally:
        _signal.signal(_signal.SIGWINCH, previous)
        _signal.signal(_signal.SIGINT, _signal.default_int_handler)
    assert fake.heard == b"W"


# -- the program's side ---------------------------------------------------------------------------------------

def test_the_launcher_folder_is_put_back_once_the_launcher_has_gone(tmp_path, monkeypatch):
    monkeypatch.setattr(detach, "BUNDLE_WAIT", 0.6)
    source, keep = tmp_path / "_MEI123", tmp_path / "_MEI123.keep"
    keep.mkdir()
    (keep / "lib.so").write_text("x")
    detach.Host._restore_bundle(source, keep, 2 ** 22 + 5)               # the launcher is gone, and so is its folder
    assert (source / "lib.so").read_text() == "x" and not keep.exists()
    keep.mkdir()
    detach.Host._restore_bundle(source, keep, 2 ** 22 + 5)               # the folder was not removed after all
    assert not keep.exists() and source.exists()


def test_a_frozen_build_hard_links_its_files_aside_before_the_launcher_goes(tmp_path, monkeypatch):
    root = tmp_path / "_MEI9"
    (root / "sub").mkdir(parents=True)
    (root / "sub" / "data.bin").write_text("payload")
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "_MEIPASS", str(root), raising=False)
    monkeypatch.setattr(detach, "_bootloader", os.getpid())             # "alive", so the restore thread just waits
    monkeypatch.setattr(detach.Host, "_restore_bundle", staticmethod(lambda *a: None))
    program = detach.Host(object())
    program._keep_bundle()
    keep = root.with_name(root.name + ".keep")
    assert (keep / "sub" / "data.bin").read_text() == "payload"
    assert os.stat(keep / "sub" / "data.bin").st_ino == os.stat(root / "sub" / "data.bin").st_ino   # links, not copies
    program._bundle = None


class FakeDriver:
    can_suspend = True

    def __init__(self):
        self.calls = []

    def suspend_application_mode(self):
        self.calls.append("suspend")

    def resume_application_mode(self):
        self.calls.append("resume")


class FakeApp:
    def __init__(self, workdir, driver=None):
        self.session = Session.create(workdir)
        self.session.name = "A job"
        self.session.start()                                    # saved, so it is worth listing
        self.turn = None
        self.permission = self.picker = type("W", (), {"waiting": False})()
        self.agent = type("A", (), {"provider_key": "p", "model": "m", "ready": True})()
        self._driver = driver
        self.exited = False
        self.refreshed = 0
        self._activity = ""

    def refresh(self, **kw):
        self.refreshed += 1

    def exit(self, *a):
        self.exited = True

    def set_interval(self, seconds, callback):
        return ("timer", seconds)


def test_the_program_reports_what_it_is_doing(workdir):
    import asyncio
    app = FakeApp(workdir)
    program = detach.Host(app)
    assert program._state() == (background.IDLE, "")
    app._activity = "run_command pytest"
    app.turn = asyncio.Future if False else type("T", (), {"done": lambda self: False})()
    assert program._state() == (background.WORKING, "run_command pytest")
    app.permission.waiting = True
    assert program._state() == (background.WAITING, "needs your answer")
    program._publish(attached=False, fresh=True)
    record = background.read(app.session.id)
    assert record.pid == os.getpid() and record.state == background.WAITING and record.name == "A job"
    program.close()
    assert background.read(app.session.id) is None                       # it cleans up after itself


def test_a_program_nobody_comes_back_to_ends_itself_but_not_while_someone_is_there(workdir, monkeypatch):
    app = FakeApp(workdir)
    program = detach.Host(app)
    program.detached = True
    program._idle_since = time.time() - detach.IDLE_LIMIT - 5
    program._beat()
    assert app.exited
    app.exited = False
    program.detached = False                    # someone has a terminal: never ended for being idle
    program._idle_since = time.time() - detach.IDLE_LIMIT - 5
    program._beat()
    assert not app.exited
    program.close()


def test_the_program_tells_an_attached_terminal_how_it_ended(workdir):
    app = FakeApp(workdir)
    program = detach.Host(app)
    left, right = socket.socketpair()
    program.client = left
    program.finish(5)
    assert json.loads(right.recv(200)) == {"event": "exit", "code": 5} and program.client is None
    right.close()
    program.close()


def test_a_window_that_cannot_be_released_is_refused_not_broken(workdir):
    program = detach.Host(FakeApp(workdir, driver=None))
    import asyncio

    async def attempt():
        with pytest.raises(detach.DetachError, match="cannot be released"):
            program.detach()

    asyncio.run(attempt())


# -- /bg ------------------------------------------------------------------------------------------------------

async def test_bg_refuses_text_a_missing_provider_and_an_unsupported_window(workdir, monkeypatch):
    from eirene.commands import REGISTRY, _load
    _load()
    app, pilot, context = await start(workdir, Script([TextDelta("hi"), Done()]))
    try:
        with pytest.raises(CommandError, match="no text"):
            await REGISTRY["bg"].handler(app, "do something else")
        with pytest.raises(CommandError, match="cannot be released|not available"):   # the test driver has no terminal
            await REGISTRY["bg"].handler(app, "")
        monkeypatch.setattr(type(app.agent), "ready", property(lambda self: False))
        with pytest.raises(CommandError, match="no provider"):
            await REGISTRY["bg"].handler(app, "")
    finally:
        await context.__aexit__(None, None, None)


async def test_bg_hands_the_window_to_the_detach_machinery(workdir, monkeypatch):
    from eirene.commands import REGISTRY, _load
    _load()
    app, pilot, context = await start(workdir, Script([TextDelta("hi"), Done()]))
    called = []
    monkeypatch.setattr(detach.Host, "detach", lambda self: called.append(self.app.session.id) or "id")
    try:
        await REGISTRY["bg"].handler(app, "")
        assert called == [app.session.id] and app.session.saved           # saved, so it can be found again
    finally:
        await context.__aexit__(None, None, None)


async def test_the_activity_shown_by_ls_follows_the_agent(workdir):
    from eirene.app import Eirene
    from eirene.core import agent as agent_mod
    describe = Eirene._describe_activity
    assert describe(agent_mod.ToolStarted("1", "run_command", "pytest -x", "exec"), "") == "run_command pytest -x"
    assert describe(agent_mod.Answer("hi"), "") == "writing a reply"
    assert describe(agent_mod.Thought("hm"), "") == "thinking"
    assert describe(agent_mod.TurnDone(1.0, 0.0), "run_command x") == ""
    assert describe(agent_mod.Notice("n"), "keep") == "keep"


# -- keeping two writers out of one session -----------------------------------------------------------------

async def test_a_session_held_by_a_background_program_cannot_be_opened_elsewhere(workdir, monkeypatch):
    other = Session.create(workdir)
    other.add_user("another conversation")
    other.close()
    app, pilot, context = await start(workdir, Script([TextDelta("hi"), Done()]))
    try:
        monkeypatch.setattr(background, "active", lambda session_id: entry(session_id, pid=os.getpid() + 1)
                            if session_id == other.id else None)
        before = app.session.id
        await app.switch_session(other.id)
        assert app.session.id == before                                  # refused, and said why
    finally:
        await context.__aexit__(None, None, None)


async def test_the_web_interface_treats_a_background_session_as_not_its_own(workdir):
    from eirene.core.config import Config
    from eirene.webui.service import WebUI
    session = Session.create(workdir)
    session.add_user("x")
    session.close()
    background.write(entry(session.id))
    web = WebUI(Config.load(), workdir, reserved=lambda: set())
    try:
        assert web.hub.is_reserved(session.id) and web.hub.get(session.id) is None
        assert not web.hub.is_reserved(SID2)
    finally:
        await web.stop()


# -- /restart and /update with a supervisor or an attached terminal ------------------------------------------

def test_a_restart_is_left_to_whoever_holds_the_terminal(workdir, monkeypatch):
    argv = ["/usr/bin/eirene", "-C", "/work", "--resume", SID]
    monkeypatch.setattr(detach, "_host", None)
    monkeypatch.setattr(detach, "_release_fd", None)
    assert detach.request_restart(argv) is False                          # nobody else: the caller execs in place
    read_end, write_end = os.pipe()
    monkeypatch.setattr(detach, "_release_fd", write_end)
    assert detach.request_restart(argv) is True                           # the supervisor will do it
    assert os.read(read_end, 4096) == b"R" + json.dumps(argv).encode() + b"\n"
    monkeypatch.setattr(detach, "_release_fd", None)
    program = detach.Host(FakeApp(workdir))
    left, right = socket.socketpair()
    program.client = left
    monkeypatch.setattr(detach, "_host", program)
    assert detach.request_restart(argv) is True                           # an attached terminal will do it
    assert json.loads(right.recv(2000)) == {"event": "restart", "argv": argv} and program.client is None
    right.close()
    program.close()


def test_an_attached_terminal_starts_the_fresh_copy_itself(tmp_path, terminal, monkeypatch):
    import signal as _signal
    path = str(tmp_path / "p.sock")
    argv = ["/usr/bin/eirene", "-C", "/work"]
    FakeProgram(path, [{"event": "attached"}, {"event": "restart", "argv": argv}])
    started = []
    monkeypatch.setattr(os, "execv", lambda program, args: started.append((program, args)))
    previous = {number: _signal.getsignal(number) for number in (_signal.SIGWINCH, _signal.SIGINT)}
    try:
        assert detach.attach(entry(socket=path), out=io.StringIO(), err=io.StringIO()) == 0
    finally:
        for number, handler in previous.items():
            _signal.signal(number, handler)
    assert started == [(argv[0], argv)] and os.environ.get("PYINSTALLER_RESET_ENVIRONMENT") == "1"
    monkeypatch.delenv("PYINSTALLER_RESET_ENVIRONMENT", raising=False)


def test_the_program_only_accepts_a_real_terminal(workdir, tmp_path):
    import asyncio
    program = detach.Host(FakeApp(workdir))
    path = str(tmp_path / "t.sock")
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(path)
    listener.listen(1)
    listener.setblocking(False)
    program.listener = listener

    async def attempt():
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        client.connect(path)
        with open(os.devnull) as not_a_terminal:
            socket.send_fds(client, [b'{"cmd": "attach"}\n'], [not_a_terminal.fileno()])
        await asyncio.sleep(0.05)
        program._accept()
        client.settimeout(2)
        return json.loads(client.recv(500))

    reply = asyncio.run(attempt())
    assert reply == {"event": "error", "message": "that is not a terminal"}
    listener.close()
    program.listener = None
    program.close()


def test_the_module_loads_where_there_is_no_terminal_machinery(monkeypatch):
    """Windows has no fcntl, termios or pty; importing the /bg code there must not fail."""
    import importlib
    for name in ("fcntl", "termios", "pty"):
        monkeypatch.setitem(sys.modules, name, None)
    reloaded = importlib.reload(detach)
    try:
        assert reloaded.supported() in (True, False)
        monkeypatch.setattr(os, "name", "nt")
        assert reloaded.supported() is False
        assert reloaded.supervise() is None                       # a no-op, not a crash
    finally:
        monkeypatch.undo()
        importlib.reload(detach)


def test_every_open_window_is_listed_while_it_is_open_and_only_once_it_has_a_session(workdir):
    app = FakeApp(workdir)
    app.session = Session.create(workdir)                                  # nothing said yet: not a session worth listing
    detach.register(app)
    assert background.entries() == []
    app.session.add_user("fix the checkout tests")                          # now it is one
    detach.host(app)._publish(attached=True)
    (row,) = background.entries()
    assert row.id == app.session.id and row.where == "terminal" and row.pid == os.getpid()
    assert row.name == "Fix the checkout tests"
    detach.unregister(app)
    assert background.entries() == []                                       # gone from the list when the window closes


def test_a_session_in_the_middle_of_an_answer_says_what_it_is_doing(workdir):
    app = FakeApp(workdir)
    app.turn = type("T", (), {"done": lambda self: False})()
    app._activity = "edit_file src/cart.py"
    detach.register(app)
    (row,) = background.entries()
    assert row.state == background.WORKING and row.detail == "edit_file src/cart.py"
    code, out, _ = run_cli("ls")
    assert "working" in out and "edit_file src/cart.py" in out
    detach.unregister(app)


async def test_a_window_does_not_mistake_its_own_listing_for_another_terminals(workdir):
    other = Session.create(workdir)
    other.add_user("earlier work")
    other.close()
    app, pilot, context = await start(workdir, Script([TextDelta("hi"), Done()]))
    try:
        background.write(entry(other.id, pid=os.getpid(), attached=True))        # listed by this very process
        before = app.session.id
        await app.switch_session(other.id)
        assert app.session.id == other.id and before != other.id               # allowed: it is ours
    finally:
        await context.__aexit__(None, None, None)
