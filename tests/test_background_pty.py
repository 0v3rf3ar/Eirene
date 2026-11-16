"""/bg for real: an interactive shell on a pseudo-terminal, the real program, a second terminal.

Nothing here is faked except the model: a tiny local server answers like an OpenAI-style API,
slowly when asked, so that a reply can be in flight at the moment of /bg.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import select
import signal
import struct
import sys
import time

import pytest

# These exist only on POSIX; importing them at the top would stop collection on Windows.
fcntl = pytest.importorskip("fcntl")
pty = pytest.importorskip("pty")
termios = pytest.importorskip("termios")

from eirene.core import paths

pytestmark = [pytest.mark.skipif(os.name == "nt", reason="needs a POSIX pseudo-terminal"),
              pytest.mark.skipif(not hasattr(os, "fork"), reason="needs fork")]

ESCAPES = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07]*(\x07|\x1b\\)|\x1b[()][A-Z0-9]|\x1b[=>]")


async def _model(reader, writer):
    head = await reader.readuntil(b"\r\n\r\n")
    length = re.search(rb"content-length: *(\d+)", head, re.I)
    body = await reader.readexactly(int(length.group(1))) if length else b""
    if b"models" in head.split(b"\r\n")[0]:
        out = json.dumps({"data": [{"id": "fake-model"}]}).encode()
        writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: %d\r\n"
                     b"Connection: close\r\n\r\n" % len(out) + out)
    else:
        last = str(json.loads(body or b"{}")["messages"][-1].get("content", ""))
        if "slow job" in last:
            await asyncio.sleep(5)
        reply = "REPLY-FOR[" + last[:20].replace("\n", " ") + "]"
        chunks = b"".join(b"data: " + json.dumps({"choices": [{"delta": {"content": part}}]}).encode() + b"\n\n"
                          for part in (reply[:8], reply[8:]))
        chunks += (b"data: " + json.dumps({"choices": [{"delta": {}, "finish_reason": "stop"}]}).encode()
                   + b"\n\ndata: [DONE]\n\n")
        writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: %d\r\n"
                     b"Connection: close\r\n\r\n" % len(chunks) + chunks)
    await writer.drain()
    writer.close()


class Shell:
    """An interactive bash on a terminal of its own, driven like a person would."""

    def __init__(self, env: dict, cwd, rows: int = 40, cols: int = 130):
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(cwd)
            os.execvpe("bash", ["bash", "--norc", "--noprofile", "-i"], dict(env, PS1="PROMPT$ ", TERM="xterm-256color"))
        self.pid, self.fd, self.buffer = pid, fd, bytearray()
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    async def pump(self, seconds: float) -> None:
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            if select.select([self.fd], [], [], 0)[0]:
                try:
                    self.buffer.extend(os.read(self.fd, 65536))
                except OSError:
                    return
            else:
                await asyncio.sleep(0.03)

    def send(self, text: str) -> None:
        os.write(self.fd, text.encode())

    def mark(self) -> int:
        return len(self.buffer)

    def text(self, since: int = 0) -> str:
        return ESCAPES.sub(b"", bytes(self.buffer[since:])).decode("utf-8", "replace")

    async def until(self, needle: str, seconds: float, since: int = 0) -> bool:
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            await self.pump(0.25)
            if needle in self.text(since):
                return True
        return False

    def kill(self) -> None:
        try:
            os.kill(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)
        except OSError:
            pass


async def _registered(seconds: float) -> str:
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        for path in paths.background_dir().glob("*.json"):
            if not json.loads(path.read_text()).get("attached", True):
                return path.stem
        await asyncio.sleep(0.2)
    raise AssertionError("the session never went to the background")


async def test_a_session_detaches_keeps_working_and_is_taken_back_from_another_terminal(workdir, tmp_path, monkeypatch):
    server = await asyncio.start_server(_model, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    config = paths.config_file()
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(json.dumps({"trusted_workspaces": [str(workdir)], "reduce_motion": True, "notifications": False,
                                  "provider": "custom-openai", "model": "fake-model", "providers": {"custom-openai": {
                                      "api_key": "k" * 20, "base_url": f"http://127.0.0.1:{port}/v1",
                                      "model": "fake-model"}}}))
    env = {key: value for key, value in os.environ.items() if key not in ("EIRENE_NO_DETACH", "EIRENE_SUPERVISOR")}
    env.update(EIRENE_NO_UPDATE_CHECK="1", EIRENE_REDUCE_MOTION="1")
    program = f"{sys.executable} -m eirene"
    first = second = None
    try:
        first = Shell(env, workdir)
        await first.pump(1.0)
        first.send(f"{program} -C {workdir}\r")
        assert await first.until("Ask", 20) or await first.until("eirene", 5), first.text()[-600:]

        # a reply is in flight (it takes five seconds) when the window is sent away
        first.send("slow job please\r")
        await first.pump(1.5)
        mark = first.mark()
        first.send("/bg\r")
        session_id = await _registered(10)
        assert "keeps running" not in first.text(mark)        # nothing is printed into the terminal

        # the shell has its prompt back, and the terminal works as a terminal again
        mark = first.mark()
        first.send("echo SHELL-IS-BACK-$((40+2))\r")
        assert await first.until("SHELL-IS-BACK-42", 8, mark)

        # it is listed as working, then idle once the reply that was in flight has arrived
        mark = first.mark()
        first.send(f"{program} ls\r")
        await first.pump(2.5)
        assert session_id[:8] in first.text(mark) and "background" in first.text(mark) and "working" in first.text(mark)
        await first.pump(5)
        mark = first.mark()
        first.send(f"{program} ls\r")
        await first.pump(2.5)
        assert "idle" in first.text(mark)

        # a second terminal takes the very same process over: the reply is there, and chat carries on
        second = Shell(env, tmp_path)
        await second.pump(1.0)
        mark = second.mark()
        second.send(f"{program} --resume {session_id[:8]}\r")
        assert await second.until("REPLY-FOR[slow job", 20, mark), second.text(mark)[-800:]
        assert "slow job please" in second.text(mark)
        mark = second.mark()
        second.send("another one\r")
        assert await second.until("REPLY-FOR[another one", 15, mark)

        # sent away again, then back in the first terminal, and finally quit for good
        mark = second.mark()
        second.send("/bg\r")
        await second.pump(2)
        assert "keeps running" not in second.text(mark)
        mark = first.mark()
        first.send(f"{program} --resume {session_id}\r")
        assert await first.until("another one", 20, mark)
        mark = first.mark()
        os.write(first.fd, b"\x04")
        await first.pump(2)
        first.send("echo AFTER-QUIT-$((1+1))\r")
        assert await first.until("AFTER-QUIT-2", 10, mark)
        mark = first.mark()
        first.send(f"{program} ls\r")
        await first.pump(2.5)
        assert "no sessions are running" in first.text(mark)
    finally:
        for shell in (first, second):
            if shell is not None:
                shell.kill()
        server.close()
        await server.wait_closed()
        for entry in __import__("eirene.core.background", fromlist=["x"]).entries():
            if entry.pid:
                try:
                    os.kill(entry.pid, signal.SIGKILL)
                except OSError:
                    pass
