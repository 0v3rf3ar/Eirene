"""Measure packaged terminal startup, editing, and optionally streamed output."""

import argparse
import errno
import fcntl
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import pty
from queue import Queue
import re
import select
import signal
import statistics
import struct
import sys
import tempfile
import termios
from threading import Thread
import time

READY = (b"manual mode", "❯".encode())
EDIT = b"qzxq"


def read_until(fd, markers, timeout=12):
    output = bytearray()
    deadline = time.perf_counter() + timeout
    while (remaining := deadline - time.perf_counter()) > 0:
        if not select.select([fd], [], [], remaining)[0]:
            break
        try:
            output.extend(os.read(fd, 65536))
        except OSError as error:
            if error.errno == errno.EIO:
                break
            raise
        if all(marker in output for marker in markers):
            return time.perf_counter()
    text = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", output)
    excerpt = b" ".join(text.split())
    raise RuntimeError(f"terminal did not render {markers!r}: {excerpt[:1800]!r}")


ERROR_PROMPT = b"Trigger a fixture provider error"
ERROR_MESSAGE = b"fixture provider rejected the request"
STREAM_PROMPT = b"Reply with the fixture stream"
STREAM_MARKERS = (b"eirenefirst", b"eirenemiddle", b"eirenelast")


class StreamFixture(ThreadingHTTPServer):
    def __init__(self, models=("fixture:latest",)):
        try:
            super().__init__(("127.0.0.1", 0), StreamHandler)
        except PermissionError as error:
            raise SystemExit(f"Streaming benchmark requires a loopback HTTP socket: {error}") from error
        self.models = models
        self.requests = []
        self.pending = Queue()
        self.timestamps = Queue()
        self.url = f"http://127.0.0.1:{self.server_port}"


class StreamHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, body, status=200):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        self.reply({"models": [{"name": name, "model": name} for name in self.server.models]})

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/v1/chat/completions":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("x-ratelimit-limit-requests", "2000")
            self.send_header("x-ratelimit-remaining-requests", "1234")
            self.send_header("x-ratelimit-remaining-tokens", "invalid")
            self.send_header("anthropic-ratelimit-output-tokens-remaining", "1500")
            self.end_headers()
            for expected in STREAM_MARKERS:
                marker = self.server.pending.get(timeout=12)
                if marker != expected:
                    raise RuntimeError("unexpected stream fixture marker")
                body = {"choices": [{"delta": {"content": marker.decode() + "\n"}}]}
                self.wfile.write(f"data: {json.dumps(body)}\n\n".encode())
                self.wfile.flush()
            self.server.pending.get(timeout=12)
            body = {"choices": [{"delta": {}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 8, "completion_tokens": 3,
                              "prompt_tokens_details": {"cached_tokens": 3}}}
            self.wfile.write(f"data: {json.dumps(body)}\n\ndata: [DONE]\n\n".encode())
            self.wfile.flush()
            return
        if self.path != "/api/chat":
            self.server.requests.append((self.path, None))
            self.reply({"model_info": {"fixture.context_length": 8192}})
            return
        prompt = payload["messages"][-1]["content"].encode()
        self.server.requests.append((self.path, prompt))
        if prompt == ERROR_PROMPT:
            self.reply({"error": ERROR_MESSAGE.decode()}, status=400)
            return
        if prompt != STREAM_PROMPT:
            self.reply({"error": f"unexpected fixture prompt: {prompt.decode()!r}"}, status=400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/x-ndjson")
        self.end_headers()
        for expected in STREAM_MARKERS:
            marker = self.server.pending.get(timeout=12)
            if marker != expected:
                raise RuntimeError("unexpected stream fixture marker")
            body = json.dumps({"message": {"content": marker.decode() + "\n"}, "done": False})
            self.server.timestamps.put(time.perf_counter())
            self.wfile.write(body.encode() + b"\n")
            self.wfile.flush()
        self.server.pending.get(timeout=12)
        self.wfile.write(b'{"message":{"content":""},"done":true,"done_reason":"stop","prompt_eval_count":8,"eval_count":3}\n')
        self.wfile.flush()


def sample(binary, workspace, home, fixture=None):
    home.mkdir()
    config = {
        "version": 6,
        "agent": {"mode": "manual", "trusted_workspaces": [str(workspace)]},
        "interface": {"theme": "default", "companion": False, "seasonal_effects": False},
        "system": {"check_updates": False},
    }
    if fixture:
        config["connection"] = {
            "provider": "ollama-local", "model": "fixture:latest",
            "providers": {"ollama-local": {"base_url": fixture.url, "model": "fixture:latest"}},
        }
    (home / "config.json").write_text(json.dumps(config))
    env = dict(os.environ, EIRENE_HOME=str(home), TERM="xterm-256color",
               EIRENE_NO_UPDATE_CHECK="1", EIRENE_REDUCE_MOTION="1")
    for key in ("NO_COLOR", "TMUX", "STY", "SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"):
        env.pop(key, None)
    if fixture:
        env["OLLAMA_HOST"] = fixture.url
        env["NO_PROXY"] = "localhost,127.0.0.1"
    launched = time.perf_counter()
    pid, fd = pty.fork()
    if pid == 0:
        try:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
            os.chdir(workspace)
            os.execve(binary, [str(binary)], env)
        finally:
            os._exit(127)
    server = None
    try:
        if fixture:
            server = Thread(target=fixture.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
            server.start()
        ready = read_until(fd, READY)
        draft = STREAM_PROMPT[:len(EDIT)] if fixture else EDIT
        sent = time.perf_counter()
        os.write(fd, draft)
        rendered = read_until(fd, (draft,))
        chunks = []
        if fixture:
            os.write(fd, STREAM_PROMPT[len(draft):] + b"\r")
            for marker in STREAM_MARKERS:
                fixture.pending.put(marker)
                visible = read_until(fd, (marker,))
                flushed = fixture.timestamps.get(timeout=1)
                chunks.append(visible - flushed)
            fixture.pending.put(None)
            read_until(fd, ("✻".encode(), b"3 tokens"), timeout=12)
        os.write(fd, b"\x04")
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            exited, status, usage = os.wait4(pid, os.WNOHANG)
            if exited:
                pid = 0
                if status:
                    raise RuntimeError(f"terminal exited with status {os.waitstatus_to_exitcode(status)}")
                break
            if select.select([fd], [], [], 0.05)[0]:
                try:
                    os.read(fd, 65536)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
        if pid:
            raise RuntimeError("terminal did not exit after Ctrl+D")
        rss_mib = usage.ru_maxrss / (1024**2 if sys.platform == "darwin" else 1024)
        return (ready - launched, rendered - sent, *chunks), rss_mib
    finally:
        if pid:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
        os.close(fd)
        if server and server.is_alive():
            fixture.shutdown()
            server.join()


def measure(binaries, runs, streaming, samples_json):
    samples = {name: [] for name in binaries}
    with tempfile.TemporaryDirectory(prefix="eirene-pty-bench-") as temp:
        root = Path(temp)
        workspace = root / "workspace"
        workspace.mkdir()
        for index in range(runs + 1):
            for name in list(binaries)[::(-1 if index % 2 else 1)]:
                try:
                    if streaming:
                        with StreamFixture() as fixture:
                            try:
                                timing = sample(binaries[name], workspace, root / f"{name}-{index}", fixture)
                            except RuntimeError as error:
                                raise RuntimeError(f"{error}; provider requests {fixture.requests!r}") from error
                    else:
                        timing = sample(binaries[name], workspace, root / f"{name}-{index}")
                except RuntimeError as error:
                    raise RuntimeError(f"{name} sample {index} failed: {error}") from error
                if index:
                    samples[name].append(timing)

    labels = ("first frame", "draft edit")
    if streaming:
        labels += ("first streamed chunk", "middle streamed chunk", "last streamed chunk")
    if samples_json:
        samples_json.write_text(json.dumps({
            name: [
                {**dict(zip(labels, (value * 1000 for value in timing), strict=True)),
                 "peak RSS MiB": rss}
                for timing, rss in timings
            ]
            for name, timings in samples.items()
        }, indent=2) + "\n", encoding="utf-8")
    for name, timings in samples.items():
        for column, label in enumerate(labels):
            values = sorted(timing[column] * 1000 for timing, _ in timings)
            print(f"{name} {label}: median {statistics.median(values):.2f} ms, "
                  f"p95 {values[math.ceil(len(values) * 0.95) - 1]:.2f} ms")

        rss = sorted(value for _, value in timings)
        print(f"{name} peak RSS: median {statistics.median(rss):.2f} MiB, "
              f"p95 {rss[math.ceil(len(rss) * 0.95) - 1]:.2f} MiB")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", required=True, type=Path, help="frozen Python executable")
    parser.add_argument("--rust", required=True, type=Path, help="Rust release executable")
    parser.add_argument("--runs", type=int, default=21)
    parser.add_argument("--stream", action="store_true", help="also measure streamed output from a loopback fixture")
    parser.add_argument("--samples-json", type=Path, help="write raw latency samples in ms and peak RSS in MiB")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    measure({"Python": args.python.resolve(), "Rust": args.rust.resolve()}, args.runs, args.stream, args.samples_json)
