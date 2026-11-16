"""Detach the running program from its terminal, and hand it a terminal again.

This is what `/bg` and `eirene --resume ID` do between them, in the way `screen` and `tmux`
do it: the program is never stopped or restarted. Its session, its running turn, the
commands it has started and the web interface all carry on; only the terminal goes away.

* Detaching moves the program's standard streams onto a private pseudo-terminal that nobody
  reads from. The interface keeps running against it, unseen, so every part of it that
  talks to the screen keeps working. The real terminal is put back as it was found.
* Attaching does the reverse. The new terminal's file descriptor is passed to the running
  program over a Unix socket (SCM_RIGHTS); the program switches to it and repaints.

A shell waits for the process it started, so something has to exit for the prompt to come
back. At start-up the program forks a tiny supervisor that holds the shell; the program
carries on in the child. Detaching tells the supervisor to leave, and the shell gets its
terminal back while the program lives on.

POSIX only. The interface is driven through Textual's own suspend and resume hooks, the
ones `App.suspend()` uses.
"""

from __future__ import annotations

import asyncio
import atexit
import json
import os
import select
import shutil
import signal
import socket
import sys
import threading
import time
from pathlib import Path
from typing import Any

from .core import background
from .core.background import Entry
from .core.errors import EireneError

ENV_SUPERVISOR = "EIRENE_SUPERVISOR"       # pid of the supervisor this program was started under
ENV_RELEASE = "EIRENE_RELEASE_FD"          # the pipe it tells the supervisor "I have detached" on
VOID_SIZE = (48, 160)                      # rows, columns of the pseudo-terminal nobody watches
IDLE_LIMIT = 24 * 3600                     # a detached program that is idle this long ends itself
BUNDLE_WAIT = 60.0

_release_fd: int | None = None
_bootloader = 0                            # the PyInstaller launcher above the supervisor, if any
_host: "Host | None" = None


class DetachError(EireneError):
    """The program cannot be detached or attached here."""


def supported() -> bool:
    return (os.name == "posix" and hasattr(os, "fork") and hasattr(os, "setsid")
            and hasattr(socket, "send_fds") and hasattr(socket, "AF_UNIX"))


def _on_terminal() -> bool:
    try:
        return os.isatty(0) and os.isatty(1)
    except OSError:
        return False


# -- the supervisor ----------------------------------------------------------------------------------

def supervise() -> None:
    """Fork the supervisor. Call once, before any thread exists, just before the interface starts.

    Returns in the program (the child). The parent never returns: it holds the shell, passes
    on termination signals, and exits when the program ends or when it says it has detached.
    """
    global _release_fd, _bootloader
    if not (supported() and _on_terminal()) or os.environ.get("EIRENE_NO_DETACH"):
        return
    parent = str(os.getppid())
    if threading.active_count() > 1:
        return                      # forking with other threads running is unsafe; /bg will say so
    if os.environ.get(ENV_SUPERVISOR) == parent:
        # Started again in place by a program that is already supervised (/restart).
        fd = os.environ.get(ENV_RELEASE, "")
        if fd.isdigit() and _valid_fd(int(fd)):
            _release_fd = int(fd)
        return
    read_end, write_end = os.pipe()
    launcher = os.getppid() if getattr(sys, "frozen", False) else 0
    child = os.fork()
    if child == 0:
        os.close(read_end)
        os.set_inheritable(write_end, True)
        os.environ[ENV_SUPERVISOR] = str(os.getppid())
        os.environ[ENV_RELEASE] = str(write_end)
        _release_fd, _bootloader = write_end, launcher
        return
    os.close(write_end)
    _supervise(child, read_end)


def _valid_fd(fd: int) -> bool:
    try:
        os.fstat(fd)
        return True
    except OSError:
        return False


def _supervise(child: int, read_end: int) -> None:
    # The terminal sends Ctrl+C and Ctrl+\ to the whole foreground group; the program deals with them.
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    signal.signal(signal.SIGQUIT, signal.SIG_IGN)

    def forward(number, frame):
        try:
            os.kill(child, number)
        except ProcessLookupError:
            pass

    signal.signal(signal.SIGTERM, forward)
    signal.signal(signal.SIGHUP, forward)
    while True:
        try:
            data = os.read(read_end, 1)
        except InterruptedError:
            continue
        except OSError:
            data = b""
        break
    if data == b"D":
        os._exit(0)                                  # detached: the shell gets its prompt back
    restart: list[str] = []
    if data == b"R":                                 # asked to start a fresh copy once the program has gone
        line = b""
        while not line.endswith(b"\n"):
            try:
                piece = os.read(read_end, 4096)
            except InterruptedError:
                continue
            except OSError:
                break
            if not piece:
                break
            line += piece
        try:
            value = json.loads(line.decode("utf-8", "replace"))
            restart = [str(item) for item in value] if isinstance(value, list) else []
        except ValueError:
            restart = []
    while True:                                      # the program ended: leave with its status
        try:
            _, status = os.waitpid(child, 0)
            break
        except InterruptedError:
            continue
        except ChildProcessError:
            os._exit(1)
    code = os.waitstatus_to_exitcode(status)
    if restart:
        # The fresh copy takes this process's place, so the shell keeps waiting for the same job.
        os.environ["PYINSTALLER_RESET_ENVIRONMENT"] = "1"
        try:
            os.execv(restart[0], restart)
        except OSError:
            pass
    os._exit(code if code >= 0 else 128 - code)


def request_restart(argv: list[str]) -> bool:
    """Ask whoever holds the terminal to start a fresh copy once this program has ended.

    True when the supervisor or an attached terminal will do it; False means the caller must
    replace this process itself.
    """
    if _host is not None and _host.client is not None:
        _host._tell(_host.client, {"event": "restart", "argv": list(argv)})
        try:
            _host.client.close()
        except OSError:
            pass
        _host.client = None
        return True
    global _release_fd
    if _release_fd is not None:
        try:
            os.write(_release_fd, b"R" + json.dumps(list(argv)).encode() + b"\n")
            return True
        except OSError:
            return False
    return False


# -- the program ---------------------------------------------------------------------------------------

def host(app) -> "Host":
    """The detach machinery and registry entry of this window (one per application)."""
    global _host
    if _host is None or _host.app is not app:
        if _host is not None:
            _host.close()
        _host = Host(app)
    return _host


def register(app) -> None:
    """List this window's session in `eirene ls` for as long as it is open."""
    program = host(app)
    program._start_beat()
    program._publish(attached=True)


def unregister(app) -> None:
    program = _host
    if program is not None and program.app is app:
        program.close()


def active_host() -> "Host | None":
    return _host


class Host:
    """Detaches the interface from its terminal and adopts another."""

    def __init__(self, app):
        self.app = app
        self.void_master = -1
        self.void_slave = -1
        self.listener: socket.socket | None = None
        self._loop: asyncio.AbstractEventLoop | None = None
        self._socket_path = ""
        self.client: socket.socket | None = None
        self.detached = False
        self.entry_id = ""
        self._timer = None
        self._bundle: tuple[Path, Path] | None = None
        self._since = time.time()
        self._started = time.time()
        self._idle_since = time.time()
        atexit.register(self.close)

    # -- /bg -----------------------------------------------------------------------------------------

    def detach(self) -> str:
        """Close this terminal's window and keep running. Returns the session id."""
        if not supported():
            raise DetachError("/bg is not available on this system")
        driver = self.app._driver
        if driver is None or not getattr(driver, "can_suspend", False) or not _on_terminal():
            raise DetachError("this terminal cannot be released; run eirene in a normal terminal to use /bg")
        self._loop = asyncio.get_running_loop()
        first_time = not self.detached and self.void_master < 0
        if first_time:
            self._open_void()
            self._listen()
        session_id = self.app.session.id
        self.entry_id = session_id
        client, self.client = self.client, None
        if client is not None:
            self._unwatch(client)
        driver.suspend_application_mode()                 # the terminal is as it was before eirene
        try:
            self._to_void()
            if client is not None:
                self._tell(client, {"event": "detached"})
                client.close()
            self._leave_shell()
        except Exception as exc:  # noqa: BLE001 - never leave the interface without a screen
            driver.resume_application_mode()
            self.app.refresh(layout=True)
            raise DetachError(f"could not detach: {exc}") from exc
        driver.resume_application_mode()                  # the interface carries on, unseen
        self.app.refresh(layout=True)
        self.detached = True
        self._since = self._idle_since = time.time()
        self._publish(attached=False, fresh=True)
        self._start_beat()
        return session_id

    # -- the pseudo-terminal nobody watches -------------------------------------------------------------

    def _open_void(self) -> None:
        import fcntl
        import pty
        import struct
        import termios
        master, slave = pty.openpty()
        rows, columns = VOID_SIZE
        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
        self.void_master, self.void_slave = master, slave
        threading.Thread(target=self._drain, args=(master,), name="eirene-void", daemon=True).start()

    @staticmethod
    def _drain(master: int) -> None:
        """Read and discard what the interface draws, so it never blocks on a full pty."""
        while True:
            try:
                if not os.read(master, 65536):
                    return
            except OSError:
                return

    def _to_void(self) -> None:
        for number in (0, 1, 2):
            os.dup2(self.void_slave, number)

    # -- leaving the shell -----------------------------------------------------------------------------------

    def _leave_shell(self) -> None:
        """Let the supervisor go, so the shell gets its prompt back; stand on our own."""
        global _release_fd
        try:
            os.setsid()                                  # no controlling terminal, no hang-up from one
        except OSError:
            pass
        signal.signal(signal.SIGHUP, signal.SIG_IGN)
        if _release_fd is None:
            return
        self._keep_bundle()
        try:
            os.write(_release_fd, b"D")
            os.close(_release_fd)
        except OSError:
            pass
        _release_fd = None
        os.environ.pop(ENV_RELEASE, None)
        os.environ.pop(ENV_SUPERVISOR, None)

    def _keep_bundle(self) -> None:
        """A single-file build unpacks itself and deletes that folder when its launcher exits.

        The launcher exits with the supervisor, so the folder is hard-linked aside first and put
        back once the launcher is gone: the program still needs its files later.
        """
        root = getattr(sys, "_MEIPASS", "")
        if not (getattr(sys, "frozen", False) and root and _bootloader and self._bundle is None):
            return
        source = Path(root)
        keep = source.with_name(source.name + ".keep")
        try:
            shutil.copytree(source, keep, symlinks=True, copy_function=os.link)
        except OSError:
            shutil.rmtree(keep, ignore_errors=True)
            return
        self._bundle = (source, keep)
        threading.Thread(target=self._restore_bundle, args=(source, keep, _bootloader),
                         name="eirene-bundle", daemon=True).start()

    @staticmethod
    def _restore_bundle(source: Path, keep: Path, launcher: int) -> None:
        deadline = time.monotonic() + BUNDLE_WAIT
        while background.pid_alive(launcher) and time.monotonic() < deadline:
            time.sleep(0.2)
        while source.exists() and time.monotonic() < deadline:
            time.sleep(0.2)                             # its cleanup is still removing it
        try:
            if source.exists():
                shutil.rmtree(keep, ignore_errors=True)  # it was not removed after all
            else:
                os.rename(keep, source)
        except OSError:
            pass

    # -- the socket other terminals connect to --------------------------------------------------------------

    def _listen(self) -> None:
        path = background.socket_path(os.getpid())
        Path(path).parent.mkdir(parents=True, exist_ok=True)
        try:
            os.unlink(path)
        except OSError:
            pass
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        old = os.umask(0o177)
        try:
            listener.bind(path)
        finally:
            os.umask(old)
        listener.listen(4)
        listener.setblocking(False)
        self.listener = listener
        self._socket_path = path
        self._loop.add_reader(listener.fileno(), self._accept)

    def _accept(self) -> None:
        if self.listener is None:
            return
        try:
            conn, _ = self.listener.accept()
        except OSError:
            return
        conn.settimeout(3)
        try:
            data, fds, _flags, _addr = socket.recv_fds(conn, 65536, 4)
            hello = json.loads(data.decode("utf-8", "replace").strip() or "{}")
        except (OSError, ValueError):
            conn.close()
            return
        try:
            if not isinstance(hello, dict) or hello.get("cmd") != "attach" or not fds:
                self._tell(conn, {"event": "error", "message": "nothing to attach"})
                conn.close()
                return
            if not os.isatty(fds[0]):
                self._tell(conn, {"event": "error", "message": "that is not a terminal"})
                conn.close()
                return
            self._adopt(conn, fds, hello)
        except Exception as exc:  # noqa: BLE001 - one bad client must not take the program down
            self._tell(conn, {"event": "error", "message": f"cannot attach: {type(exc).__name__}"})
            conn.close()
            self._recover()
        finally:
            for fd in fds:
                try:
                    os.close(fd)
                except OSError:
                    pass

    # -- adopting a terminal ------------------------------------------------------------------------------------

    def _adopt(self, conn: socket.socket, fds: list[int], hello: dict[str, Any]) -> None:
        driver = self.app._driver
        if driver is None:
            self._tell(conn, {"event": "error", "message": "the interface is not running"})
            conn.close()
            return
        for key, name in (("term", "TERM"), ("colorterm", "COLORTERM")):
            value = hello.get(key)
            if isinstance(value, str) and 0 < len(value) < 100 and "\0" not in value:
                os.environ[name] = value
        previous, self.client = self.client, None
        if previous is not None:
            self._unwatch(previous)
        driver.suspend_application_mode()                    # whichever terminal had it is put right
        tty = fds[0]
        for number in (0, 1, 2):
            os.dup2(tty, number)
        conn.setblocking(False)
        self.client = conn
        self._loop.add_reader(conn.fileno(), self._from_client, conn)
        driver.resume_application_mode()
        self.app.refresh(layout=True)
        self.detached = False
        self._tell(conn, {"event": "attached"})
        if previous is not None:
            self._tell(previous, {"event": "taken"})
            previous.close()
        self._publish(attached=True)

    def _from_client(self, conn: socket.socket) -> None:
        if conn is not self.client:
            return
        try:
            data = conn.recv(256)
        except (BlockingIOError, InterruptedError):
            return
        except OSError:
            data = b""
        if not data:
            self._client_gone()
            return
        if b"W" in data:                                     # the client's terminal was resized
            os.kill(os.getpid(), signal.SIGWINCH)

    def _client_gone(self) -> None:
        """The attached terminal closed or its client ended: carry on unseen."""
        conn, self.client = self.client, None
        if conn is not None:
            self._unwatch(conn)
            conn.close()
        self._recover()

    def _recover(self) -> None:
        """Put the interface back on the pseudo-terminal when no terminal is attached."""
        if self.client is not None or self.void_slave < 0:
            return
        driver = self.app._driver
        if driver is None:
            return
        try:
            driver.suspend_application_mode()
        except Exception:  # noqa: BLE001, S110 - the terminal is already gone
            pass
        self._to_void()
        try:
            driver.resume_application_mode()
            self.app.refresh(layout=True)
        except Exception:  # noqa: BLE001
            return
        self.detached = True
        self._since = self._idle_since = time.time()
        self._publish(attached=False, fresh=True)

    def _unwatch(self, conn: socket.socket) -> None:
        try:
            if self._loop is not None:
                self._loop.remove_reader(conn.fileno())
        except (ValueError, OSError):
            pass

    @staticmethod
    def _tell(conn: socket.socket, event: dict[str, Any]) -> None:
        try:
            conn.settimeout(2)
            conn.sendall((json.dumps(event) + "\n").encode())
            conn.setblocking(False)
        except OSError:
            pass

    # -- telling others what is going on ------------------------------------------------------------------------

    def _state(self) -> tuple[str, str]:
        app = self.app
        waiting = any(getattr(widget, "waiting", False)
                      for widget in (getattr(app, "permission", None), getattr(app, "picker", None)))
        if waiting:
            return background.WAITING, "needs your answer"
        busy = bool(app.turn and not app.turn.done()) or bool(
            getattr(app, "_shell_task", None) and not app._shell_task.done())
        if busy:
            return background.WORKING, str(getattr(app, "_activity", "") or "working")
        return background.IDLE, ""

    def _publish(self, *, attached: bool, fresh: bool = False) -> None:
        app = self.app
        session = app.session
        state, detail = self._state()
        previous = self.entry_id
        if previous and previous != session.id:
            background.remove(previous)
            self.entry_id = ""
        if not session.saved:
            return                                 # nothing said yet: not a session worth listing
        self.entry_id = session.id
        entry = Entry(id=session.id, name=session.name or "", cwd=str(session.sandbox), pid=os.getpid(),
                      state=state, detail=detail, task=str(session.name or ""),
                      socket=getattr(self, "_socket_path", ""), attached=attached,
                      provider=getattr(app.agent, "provider_key", "") or "",
                      model=getattr(app.agent, "model", "") or "", started=getattr(session, "started", time.time()),
                      detached_at=self._since)
        entry.started = getattr(session, "started", None) or self._started
        try:
            background.write(entry)
        except EireneError:
            pass

    def _start_beat(self) -> None:
        if self._timer is None:
            self._timer = self.app.set_interval(background.HEARTBEAT, self._beat)

    def _beat(self) -> None:
        busy = self._state()[0] != background.IDLE
        if busy or not self.detached:
            self._idle_since = time.time()
        self._publish(attached=not self.detached)
        if self.detached and time.time() - self._idle_since > IDLE_LIMIT:
            self.app.exit()                                   # nobody has come back in a day; the session is saved

    # -- the end ----------------------------------------------------------------------------------------------------

    def finish(self, code: int) -> None:
        """The program is ending: tell an attached terminal how it ended."""
        conn, self.client = self.client, None
        if conn is not None:
            self._tell(conn, {"event": "exit", "code": int(code or 0)})
            try:
                conn.close()
            except OSError:
                pass

    def close(self) -> None:
        """Remove what this program left in the registry. Safe to call more than once."""
        if self.entry_id:
            background.remove(self.entry_id)
            self.entry_id = ""
        listener, self.listener = self.listener, None
        if listener is not None:
            try:
                listener.close()
                os.unlink(self._socket_path)
            except OSError:
                pass
        if self._bundle is not None:
            source, keep = self._bundle
            self._bundle = None
            shutil.rmtree(keep, ignore_errors=True)
            if _bootloader and not background.pid_alive(_bootloader):
                shutil.rmtree(source, ignore_errors=True)    # nobody else will clean up the unpacked files


# -- the client: `eirene --resume ID` for a detached program ---------------------------------------------------

def attach(entry: Entry, *, out=None, err=None) -> int:
    """Hand this terminal to a detached program and wait until it lets go. Returns an exit code."""
    out, err = out or sys.stdout, err or sys.stderr
    if not supported():
        err.write("attaching is not available on this system\n")
        return 2
    if not _on_terminal():
        err.write("eirene needs a terminal to attach to a background session\n")
        return 2
    link = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    link.settimeout(5)
    try:
        link.connect(entry.socket)
        hello = {"cmd": "attach", "term": os.environ.get("TERM", ""), "colorterm": os.environ.get("COLORTERM", "")}
        socket.send_fds(link, [(json.dumps(hello) + "\n").encode()], [0])
    except OSError as exc:
        err.write(f"cannot reach the background session ({exc.strerror or exc}); is it still running?\n")
        link.close()
        return 1
    link.settimeout(None)
    pipe_read, pipe_write = os.pipe()
    os.set_blocking(pipe_write, False)

    def resized(number, frame):
        try:
            os.write(pipe_write, b"W")
        except OSError:
            pass

    signal.signal(signal.SIGWINCH, resized)
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    buffer = b""
    argv: list[str] = []
    code, reason = 1, "the background session ended"
    try:
        while True:
            try:
                ready, _, _ = select.select([link, pipe_read], [], [])
            except InterruptedError:
                continue
            if pipe_read in ready:
                os.read(pipe_read, 64)
                try:
                    link.sendall(b"W")
                except OSError:
                    pass
            if link in ready:
                chunk = link.recv(4096)
                if not chunk:
                    break
                buffer += chunk
                finished = False
                while b"\n" in buffer:
                    line, buffer = buffer.split(b"\n", 1)
                    event = _event(line)
                    name = event.get("event")
                    if name == "exit":
                        code, reason, finished = int(event.get("code") or 0), "", True
                    elif name == "detached":
                        code, reason, finished = 0, "", True
                    elif name == "restart":
                        argv = [str(item) for item in event.get("argv") or []]
                        code, reason, finished = 0, "", True
                    elif name == "taken":
                        code, reason, finished = 0, "this session was opened in another terminal", True
                    elif name == "error":
                        code, reason, finished = 1, str(event.get("message") or "cannot attach"), True
                if finished:
                    break
    finally:
        link.close()
    if reason:
        (out if code == 0 else err).write(reason + "\n")
    if argv:                                          # /restart or /update: start the fresh copy on this terminal
        os.environ["PYINSTALLER_RESET_ENVIRONMENT"] = "1"
        signal.signal(signal.SIGINT, signal.default_int_handler)
        try:
            os.execv(argv[0], argv)
        except OSError as exc:
            err.write(f"cannot restart eirene: {exc.strerror or exc}\n")
            return 1
    return code


def _event(line: bytes) -> dict[str, Any]:
    try:
        value = json.loads(line.decode("utf-8", "replace"))
    except ValueError:
        return {}
    return value if isinstance(value, dict) else {}
