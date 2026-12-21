"""Capture matched startup and draft PTY frames and compare libvterm cells."""

import argparse
from collections import Counter
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import runpy
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
from threading import Thread
import time



REFERENCE_LAUNCHER = """
import os
import random
import runpy
import sys
from unittest.mock import patch

sys.path.insert(0, sys.argv.pop(1))
from eirene.core.session import Session
from eirene.ui import art

art.SIZED = tuple(item for item in art.SIZED if item[0] == art.BANNERS[0].strip())
banner = art.banner
create = Session.create

def fixture_banner(*args, **kwargs):
    with patch.object(art, "random", random.Random(0)):
        return banner(*args, **kwargs)

def fixture_session(sandbox, session_id=None):
    return create(sandbox, session_id or "00000000-0000-4000-8000-000000000001")

art.banner = fixture_banner
art.verb = lambda seed=None: "Composing"
art.spinner_style = lambda: 1
tip_index = art.TIPS.index("Use /sessions search TEXT to find saved conversations in the current workspace.")
art.tip = lambda seed=None, tip=art.tip: tip(tip_index if seed is None else seed)
Session.create = staticmethod(fixture_session)
if os.environ.get("EIRENE_FIXTURE_STEADY_CURSOR"):
    from eirene.ui.composer import Prompt

    prompt_init = Prompt.__init__

    def fixture_prompt(self):
        prompt_init(self)
        self.cursor_blink = False

    Prompt.__init__ = fixture_prompt
runpy.run_module("eirene", run_name="__main__")
"""


def collect(fd, markers, stream, settle=0.25):
    deadline = time.monotonic() + 15
    output = bytearray()
    settled = None
    while (now := time.monotonic()) < deadline:
        if settled is None and all(marker.search(output) if isinstance(marker, re.Pattern) else marker in output
                                   for marker in markers):
            settled = now + settle
        if settled is not None and now >= settled:
            stream.extend(output)
            return
        if not select.select([fd], [], [], 0.05)[0]:
            continue
        try:
            output.extend(os.read(fd, 65536))
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            break
    raise RuntimeError(f"terminal did not settle with {markers!r}: {output[:400]!r} … {output[-800:]!r}")


def capture(command, root, workspace, rows, cols, theme, scenario, chat_fixture, animate):
    config = {
        "version": 6,
        "agent": {"mode": "manual", "trusted_workspaces": [] if scenario == "trust" else [str(workspace)]},
        "interface": {
            "theme": theme, "companion": False, "seasonal_effects": False,
            "recap": False, "prompt_suggest": False,
        },
        "system": {"check_updates": False},
    }
    fixture = None
    if chat_fixture:
        models = ("fixture:latest", "other-fixture") if scenario == "models" else ("fixture:latest",)
        if scenario == "models-large":
            models = ("fixture:latest", *(f"model-{index:02d}" for index in range(1, 16)))
        fixture = chat_fixture["StreamFixture"](models)
    if fixture:
        config["connection"] = {
            "provider": "ollama-local", "model": "fixture:latest",
            "providers": {"ollama-local": {"base_url": fixture.url, "model": "fixture:latest"}},
        }
    if scenario == "usage-cached":
        config["connection"] = {
            "provider": "custom-openai", "model": "fixture:latest",
            "providers": {"custom-openai": {
                "api_key": "fixture-token", "base_url": fixture.url + "/v1", "model": "fixture:latest",
            }},
        }
    if scenario == "connect-saved":
        config.setdefault("connection", {})["providers"] = {
            "chatgpt": {"api_key": "sk-fixture-saved-key"},
        }
    if scenario in ("usage-priced", "usage-cached"):
        config["context"] = {"costs": {"fixture:latest": {
            "input_per_million": 2.5,
            "output_per_million": 5,
            "cached_input_per_million": 0.5,
        }}}
    root.mkdir()
    (root / "config.json").write_text(json.dumps(config), encoding="utf-8")
    if scenario in ("usage-reopened", "usage-live", "usage-priced", "usage-cached"):
        session_id = "00000000-0000-4000-8000-000000000001"
        (root / "sessions").mkdir()
        records = [
            {"t": "meta", "sandbox": str(workspace), "name": "Usage fixture"},
            {"t": "user", "content": "Fixture question"},
            {"t": "assistant", "content": "Fixture answer", "model": "fixture"},
            {"t": "turn_status", "turn_count": 4, "input_tokens": 80, "output_tokens": 30},
        ]
        (root / "sessions" / f"{session_id}.jsonl").write_text(
            "".join(json.dumps(record) + "\n" for record in records), encoding="utf-8",
        )
        command = [*command, "--resume", session_id]

    env = {
        "PATH": os.environ["PATH"], "HOME": str(root), "EIRENE_HOME": str(root),
        "TERM": "xterm-256color", "COLORTERM": "truecolor", "LC_ALL": "C.UTF-8",
        "EIRENE_NO_UPDATE_CHECK": "1", "EIRENE_REDUCE_MOTION": "1",
        "PYTHONHASHSEED": "0", "EIRENE_STARTUP_SEED": str((21 << 16) | 1),
    }
    if scenario in ("diff", "keys", "usage", "usage-reopened", "usage-live", "usage-priced", "usage-cached", "connect", "connect-saved", "models", "models-large", "btw", "effects"):
        env["EIRENE_FIXTURE_STEADY_CURSOR"] = "1"
    if animate or scenario == "effects":
        env.pop("EIRENE_REDUCE_MOTION")
    if fixture:
        env.update(OLLAMA_HOST=fixture.url, NO_PROXY="localhost,127.0.0.1")
    pid, fd = pty.fork()
    if pid == 0:
        try:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
            os.chdir(workspace)
            os.execve(command[0], command, env)
        finally:
            os._exit(127)
    stream = bytearray()
    server = None
    try:
        if fixture:
            server = Thread(target=fixture.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
            server.start()
        if scenario == "trust":
            collect(fd, (b"Trust this workspace?", b"No, exit eirene"), stream)
            opened = bytes(stream)
            os.write(fd, b"\x1b[B")
            collect(fd, ("→ No, exit eirene".encode(),), stream)
            decline = bytes(stream)
            os.write(fd, b"\x1b[A\r")
            collect(fd, (b"manual mode", "❯".encode()), stream)
            saved = json.loads((root / "config.json").read_text(encoding="utf-8"))
            trusted = saved.get("trusted_workspaces", saved.get("agent", {}).get("trusted_workspaces"))
            assert trusted == [str(workspace)], trusted
            return {"trust-open": [(cols, opened)], "trust-decline-selected": [(cols, decline)],
                    "trust-accept": [(cols, bytes(stream))]}
        collect(fd, (b"manual mode", "❯".encode()), stream)
        startup = bytes(stream)
        if scenario == "models-large":
            os.write(fd, b"/model")
            collect(fd, (b"/model",), stream)
            os.write(fd, b"\r")
            collect(fd, (b"Ollama models (16)", b"model-09"), stream)
            frames = {"large-open": [(cols, bytes(stream))]}
            os.write(fd, b"\x1b[A")
            collect(fd, ("→ model-15".encode(),), stream)
            frames["large-wrapped"] = [(cols, bytes(stream))]
            repaint = bytearray()
            width = max(cols - 16, 20)
            fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, width, 0, 0))
            collect(fd, (b"Ollama models (16)", "→ model-15".encode()), repaint)
            segments = [(cols, bytes(stream)), (width, bytes(repaint))]
            frames["large-resized"] = segments.copy()
            selected = bytearray()
            os.write(fd, b"\r")
            collect(fd, (b"using model-15",), selected)
            frames["large-selected"] = [*segments, (width, bytes(selected))]
            saved = json.loads((root / "config.json").read_text(encoding="utf-8"))
            assert saved["connection"]["model"] == "model-15"
            return frames
        if scenario == "models":
            os.write(fd, b"/model")
            collect(fd, (b"/model",), stream)
            os.write(fd, b"\r")
            collect(fd, (b"Ollama models (2)", b"other-fixture"), stream)
            frames = {"models-open": [(cols, bytes(stream))]}
            os.write(fd, b"\x1b[B\r")
            collect(fd, (b"using other-fixture",), stream)
            saved = json.loads((root / "config.json").read_text(encoding="utf-8"))
            assert saved["connection"]["model"] == "other-fixture"
            frames["models-selected"] = [(cols, bytes(stream))]
            os.write(fd, b"/model")
            collect(fd, (b"/model",), stream)
            os.write(fd, b"\r")
            collect(fd, (b"Ollama models (2)",), stream)
            os.write(fd, b"missing")
            collect(fd, (b"no match for 'missing'", b"Filter: missing"), stream)
            frames["models-no-match"] = [(cols, bytes(stream))]
            os.write(fd, b"\x1b")
            collect(fd, (), stream, settle=0.5)
            frames["models-cancel"] = [(cols, bytes(stream))]
            assert json.loads((root / "config.json").read_text(encoding="utf-8")) == saved
            os.write(fd, b"/model")
            collect(fd, (b"/model",), stream)
            os.write(fd, b"\r")
            collect(fd, (b"Ollama models (2)",), stream)
            os.write(fd, b"fixture:")
            collect(fd, (b"Filter: fixture:",), stream)
            frames["models-filtered"] = [(cols, bytes(stream))]
            return frames
        if scenario == "btw":
            os.write(fd, b"/btw " + chat_fixture["STREAM_PROMPT"])
            collect(fd, (chat_fixture["STREAM_PROMPT"],), stream)
            os.write(fd, b"\r")
            collect(fd, ("asking…".encode(), b"[x]"), stream)
            frames = {"btw-pending": [(cols, bytes(stream))]}
            for index, marker in enumerate(chat_fixture["STREAM_MARKERS"], 1):
                fixture.pending.put(marker)
                collect(fd, (marker,), stream)
                frames[f"btw-stream-{index}"] = [(cols, bytes(stream))]
            fixture.pending.put(None)
            collect(fd, (), stream, settle=0.5)
            frames["btw-finished"] = [(cols, bytes(stream))]
            os.write(fd, b"draft outside popup")
            collect(fd, (b"draft outside popup",), stream)
            frames["btw-draft"] = [(cols, bytes(stream))]
            os.write(fd, b"\x1b")
            collect(fd, (), stream, settle=0.5)
            frames["btw-closed"] = [(cols, bytes(stream))]
            assert not list((root / "sessions").glob("*.jsonl"))
            return frames
        if fixture:
            os.write(fd, chat_fixture["STREAM_PROMPT"] + b"\r")
            frames = {"startup": [(cols, startup)]}
            if animate:
                collect(fd, ("✢".encode(), "✶".encode(), "Composing…".encode()), stream)
                frames["chat-animated"] = [(cols, bytes(stream))]
                collect(fd, (b"(5s",), stream)
                frames["chat-idle"] = [(cols, bytes(stream))]
            for index, marker in enumerate(chat_fixture["STREAM_MARKERS"], 1):
                fixture.pending.put(marker)
                collect(fd, (marker,), stream)
                frames[f"chat-stream-{index}"] = [(cols, bytes(stream))]
            fixture.pending.put(None)
            collect(fd, ("✻".encode(), b"3 tokens"), stream)
            frames["chat-complete"] = [(cols, bytes(stream))]
            if scenario in ("usage-live", "usage-priced", "usage-cached"):
                os.write(fd, b"/usage")
                collect(fd, (b"/usage",), stream)
                os.write(fd, b"\r")
                markers = (b"Turns", b"Input")
                if scenario == "usage-priced":
                    markers += (b"$0.000035",)
                elif scenario == "usage-cached":
                    markers += (b"Cached input", b"$0.000029", b"1,234 / 2,000 left", b"1,500 left")
                collect(fd, markers, stream)
                return {scenario: [(cols, bytes(stream))]}
            os.write(fd, chat_fixture["ERROR_PROMPT"] + b"\r")
            collect(fd, (chat_fixture["ERROR_MESSAGE"], "· failed".encode()), stream)
            frames["chat-error"] = [(cols, bytes(stream))]
            return frames
        if scenario == "effects":
            frames = {"startup": [(cols, startup)]}
            click = b"\x1b[<0;2;2M\x1b[<0;2;2m"
            os.write(fd, click)
            collect(fd, (re.compile(rb"\x1b\[1(?:;[^m]*)?m"),), stream)
            frames["banner-effect"] = [(cols, bytes(stream))]
            collect(fd, (), stream, settle=4.2)
            frames["banner-restored"] = [(cols, bytes(stream))]
            os.write(fd, b"/snow debug")
            collect(fd, (b"/snow debug",), stream)
            os.write(fd, b"\r")
            flake = re.compile(rb"\xe2[\xa0-\xa3][\x80-\xbf]")
            collect(fd, (flake,), stream, settle=0.35)
            frames["snowing"] = [(cols, bytes(stream))]
            collect(fd, (), stream, settle=1.6)
            frames["snow-descending"] = [(cols, bytes(stream))]
            off = bytearray()
            os.write(fd, b"/snow debug")
            collect(fd, (b"/snow debug",), stream)
            os.write(fd, b"\r")
            collect(fd, (), off, settle=0.7)
            stream.extend(off)
            frames["snow-off"] = [(cols, bytes(stream))]
            return frames
        if scenario == "connect-saved":
            command = b"/connect openai"
            os.write(fd, command)
            collect(fd, (command,), stream)
            os.write(fd, b"\r")
            collect(fd, (b"already has a key", b"replace the key"), stream)
            frames = {"saved-key": [(cols, bytes(stream))]}
            os.write(fd, b"\x1b[B\r")
            collect(fd, (b"API key",), stream)
            frames["replace-key"] = [(cols, bytes(stream))]
            os.write(fd, b"short\r")
            collect(fd, (b"key is too short to be valid, 2 tries left",), stream)
            frames["retry-key"] = [(cols, bytes(stream))]
            os.write(fd, b"sk-fixture")
            typed = bytearray()
            collect(fd, ("••••".encode(),), typed)
            assert b"sk-fixture" not in typed
            stream.extend(typed)
            frames["masked-key"] = [(cols, bytes(stream))]
            os.write(fd, b"\x1b")
            collect(fd, (b"cancelled",), stream)
            frames["cancel-key"] = [(cols, bytes(stream))]
            return frames
        if scenario == "keys":
            os.write(fd, b"\x0b")
            collect(fd, (b"Keybindings",), stream)
            return {"open": [(cols, bytes(stream))]}
        if scenario in ("usage", "usage-reopened", "connect"):
            command, marker = {
                "usage": (b"/usage", b"Usage"),
                "usage-reopened": (b"/usage", b"Turns"),
                "connect": (b"/connect", b"provider"),
            }[scenario]
            os.write(fd, command)
            collect(fd, (command,), stream)
            os.write(fd, b"\r")
            collect(fd, (marker,), stream)
            frames = {"open": [(cols, bytes(stream))]}
            if scenario == "connect":
                os.write(fd, b"Ollama")
                collect(fd, (b"Filter: Ollama",), stream)
                os.write(fd, b"\r")
                collect(fd, (b"Ollama connection", b"Cloud", b"Local"), stream)
                frames["ollama"] = [(cols, bytes(stream))]
            return frames
        if scenario == "diff":
            os.write(fd, b"/diff on")
            collect(fd, (b" on",), stream)
            os.write(fd, b"\r")
            frames = {"startup": [(cols, startup)]}
            narrow = cols < 100
            if narrow:
                collect(fd, ("diff→".encode(),), stream)
                frames["diff-ready"] = [(cols, bytes(stream))]
                def click_toggle(column):
                    os.write(fd, f"\x1b[<0;{column};1M\x1b[<0;{column};1m".encode())

                click_toggle(cols - 2)
                collect(fd, ("← chat".encode(), b"working", b"[ ask ]"), stream)
            else:
                collect(fd, (b"2 files", b"changed", b"working", b"[ ask ]"), stream)
            frames["diff-open"] = [(cols, bytes(stream))]
            if narrow:
                # Textual chains consecutive clicks at the same coordinate
                # into text selection. Use two cells of the same control.
                click_toggle(cols - 3)
                collect(fd, ("diff→".encode(), b"manual mode"), stream)
                frames["diff-chat"] = [(cols, bytes(stream))]
            os.write(fd, b"/diff off")
            collect(fd, (b" off",), stream)
            os.write(fd, b"\r")
            collect(fd, (f"\x1b[{rows - 2};4H".encode(),), stream)
            frames["diff-close"] = [(cols, bytes(stream))]
            return frames
        if scenario == "theme":
            os.write(fd, b"\x14")
            collect(fd, (b"interface themes", b"Default", b"Matrix"), stream)
            opened = bytes(stream)
            os.write(fd, b"\x1b[B")
            collect(fd, (b"48;2;0;0;0", b"Matrix"), stream)
            preview = bytes(stream)
            os.write(fd, b"\x1b")
            collect(fd, (b"manual mode", "❯".encode()), stream)
            return {"startup": [(cols, startup)], "theme-open": [(cols, opened)],
                    "theme-preview": [(cols, preview)], "theme-cancel": [(cols, bytes(stream))]}
        if scenario == "slash":
            os.write(fd, b"/c")
            collect(fd, (b"/compact", b"/connect"), stream)
            opened = bytes(stream)
            os.write(fd, b"\x1b[B")
            collect(fd, (b"/compact",), stream)
            moved = bytes(stream)
            os.write(fd, b"\t")
            collect(fd, (b"/compact ",), stream)
            return {"startup": [(cols, startup)], "slash-open": [(cols, opened)],
                    "slash-down": [(cols, moved)], "slash-tab": [(cols, bytes(stream))]}
        if scenario == "resize":
            banner = ("┏━╸╻┏━┓".encode(), "┗━╸╹╹┗╸".encode())
            if not all(line in startup for line in banner):
                raise AssertionError("startup did not show the line-drawing banner")
            segments = [(cols, startup)]
            frames = {"startup": segments.copy()}
            for state, width in (("narrow", 22), ("restored", cols)):
                fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, width, 0, 0))
                repaint = bytearray()
                collect(fd, banner, repaint)
                segments.append((width, bytes(repaint)))
                frames[state] = segments.copy()
            return frames
        text = b"parity draft"
        os.write(fd, text)
        collect(fd, (text,), stream)
        draft = bytes(stream)
        os.write(fd, b"\x1b[D")
        collect(fd, (f"\x1b[{rows - 2};{3 + len(text)}H".encode(),), stream)
        draft_left = bytes(stream)
        continuation = b"second row"
        os.write(fd, b"\x1b[200~\n" + continuation + b"\x1b[201~")
        collect(fd, (continuation,), stream)
        multiline = bytes(stream)
        os.write(fd, b"\x1b[A")
        collect(fd, (f"\x1b[{rows - 3};{4 + len(continuation)}H".encode(),), stream)
        frames = {"startup": [(cols, startup)], "draft": [(cols, draft)],
                  "draft-left": [(cols, draft_left)], "draft-multiline": [(cols, multiline)],
                  "draft-multiline-up": [(cols, bytes(stream))]}
        if 24 <= cols <= 120:
            os.write(fd, b"\x1b[H")
            collect(fd, (f"\x1b[{rows - 3};4H".encode(),), stream)
            words = b"word " * ((cols - 4) // 5 - 1)
            os.write(fd, b"\x1b[200~" + words + b"wraptarget " + b"\x1b[201~")
            collect(fd, (b"wraptarget",), stream)
            frames["draft-wrapped"] = [(cols, bytes(stream))]
        return frames
    finally:
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        os.waitpid(pid, 0)
        os.close(fd)
        if server:
            fixture.shutdown()
            server.join()
        if fixture:
            fixture.server_close()


def compare(expected, actual):
    reference_cursor, *reference_cells = expected.splitlines()
    candidate_cursor, *candidate_cells = actual.splitlines()
    fields = ("width", "glyph", "foreground", "background", "attributes")
    _, ref_row, ref_col, ref_visible = reference_cursor.split("\t")
    _, row, col, visible = candidate_cursor.split("\t")
    counts = Counter(cursor_position=int((ref_row, ref_col) != (row, col)),
                     cursor_visibility=int(ref_visible != visible))
    for reference, candidate in zip(reference_cells, candidate_cells, strict=True):
        reference = reference.split("\t")
        candidate = candidate.split("\t")
        if reference[:2] != candidate[:2]:
            raise ValueError(f"mismatched coordinates {reference[:2]} and {candidate[:2]}")
        counts["cells"] += reference != candidate
        for field, a, b in zip(fields, reference[2:], candidate[2:], strict=True):
            counts[field] += a != b
    return dict(counts)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--python", type=Path, required=True, help="frozen Python executable")
    parser.add_argument("--reference", type=Path, help="run frozen source using --python as interpreter")
    parser.add_argument("--rust", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--rows", type=int, default=32)
    parser.add_argument("--cols", type=int, default=100)
    parser.add_argument("--theme", default="default")
    parser.add_argument("--report-only", action="store_true")
    scenarios = parser.add_mutually_exclusive_group()
    scenarios.add_argument("--resize-startup", dest="scenario", action="store_const", const="resize",
                           help="verify the live banner at 22 columns and after restoring the initial width")
    scenarios.add_argument("--slash-completion", dest="scenario", action="store_const", const="slash",
                           help="capture opening, navigating, and accepting slash completion")
    scenarios.add_argument("--chat", dest="scenario", action="store_const", const="chat",
                           help="capture streaming and completion using the loopback Ollama fixture")
    scenarios.add_argument("--theme-picker", dest="scenario", action="store_const", const="theme",
                           help="capture opening, previewing, and cancelling the theme picker from Default")
    scenarios.add_argument("--trust-dialog", dest="scenario", action="store_const", const="trust",
                           help="capture workspace trust, moving to Decline, and accepting")
    scenarios.add_argument("--effects", dest="scenario", action="store_const", const="effects",
                           help="capture terminal animation frames")
    scenarios.add_argument("--menu", choices=("keys", "usage", "usage-reopened", "usage-live", "usage-priced", "usage-cached", "connect", "connect-saved", "models", "models-large", "btw"), dest="scenario")
    scenarios.add_argument("--git-diff", dest="scenario", action="store_const", const="diff",
                           help="capture docked or narrow diff interaction for a local Git fixture")
    parser.add_argument("--diff-source", choices=("text", "python", "json"), default="text",
                        help="tracked file contents for --git-diff")
    parser.add_argument("--animate", action="store_true",
                        help="verify spinner motion and a five-second idle interval with --chat")
    args = parser.parse_args()
    if args.diff_source != "text" and args.scenario != "diff":
        parser.error("--diff-source requires --git-diff")
    if args.animate and args.scenario != "chat":
        parser.error("--animate requires --chat")
    if not (6 <= args.rows <= 300 and 20 <= args.cols <= 500):
        parser.error("supported dimensions are 6–300 rows and 20–500 columns")
    if args.scenario == "resize" and (not args.reference or args.cols < 32):
        parser.error("--resize-startup requires frozen source and an initial width of at least 32")
    if args.scenario == "theme" and args.theme != "default":
        parser.error("--theme-picker starts from Default")
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="eirene-cells-") as temp:
        root = Path(temp)
        decoder = root / "terminal-cells"
        source = Path(__file__).with_name("terminal-cells.c")
        subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", str(source), "-lvterm", "-o", decoder], check=True)
        workspace = (root if args.scenario == "diff" else args.output.resolve()) / "project"
        workspace.mkdir(exist_ok=True)
        if any(workspace.iterdir()):
            parser.error("the capture workspace in --output must be empty")
        if args.scenario == "diff":
            git_env = dict(os.environ, HOME=str(root), GIT_CONFIG_NOSYSTEM="1")
            def git(*args):
                subprocess.run(["git", "-c", "core.hooksPath=/dev/null", *args],
                               cwd=workspace, env=git_env, check=True)
            git("init", "-q")
            if args.diff_source == "python":
                tracked = workspace / "fixture.py"
                original = ("def scale(amount: int) -> int:\n"
                            "\t# Scale the input\n"
                            "\treturn amount * 2\t# original\n")
                working = original.replace("2\t# original", "3\t# working")
            elif args.diff_source == "json":
                tracked = workspace / "fixture.json"
                original = ('{\n'
                            '  "name": "sample",\n'
                            '  "values": ["working", true, null, -2.5e+3]\n'
                            '}\n')
                working = original.replace("-2.5e+3", "-3.5e+3").replace("true", "false")
            else:
                tracked = workspace / "notes.txt"
                original = "fixture original\ncontext\n"
                working = "fixture working\ncontext\n"
            tracked.write_text(original, encoding="utf-8")
            git("add", tracked.name)
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "commit", "-qm", "Fixture baseline")
            tracked.write_text(working, encoding="utf-8")
            (workspace / "scratch.txt").write_text("untracked\n", encoding="utf-8")
        python = [str(args.python.absolute())]
        if args.reference:
            python += ["-c", REFERENCE_LAUNCHER, str(args.reference.resolve())]
        chat_fixture = runpy.run_path(str(Path(__file__).with_name("bench-terminal.py"))) if args.scenario in ("chat", "models", "models-large", "usage-live", "usage-priced", "usage-cached", "btw") else None
        captures = {}
        for name, command in (("python", python), ("rust", [str(args.rust.resolve())])):
            captures[name] = {}
            frames = capture(command, root / name, workspace, args.rows, args.cols,
                             args.theme, args.scenario, chat_fixture, args.animate)
            for state, segments in frames.items():
                decoder_args = [decoder, str(args.rows)]
                normalized = []
                for width, stream in segments:
                    stream = re.sub(rb"(session )[0-9a-f]{8}(?![0-9a-f])",
                                    rb"\g<1>00000000", stream)
                    if args.scenario in ("usage", "usage-live", "usage-priced", "usage-cached"):
                        stream = re.sub(rb"(Session )[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}",
                                        rb"\g<1>00000000-0000-4000-8000-000000000001", stream)
                    if state in ("usage-live", "usage-priced", "usage-cached"):
                        stream = re.sub(rb"(Open for (?:\x1b\[[0-9;]*m)*)([0-9])s",
                                        rb"\g<1>0s", stream)
                    if state == "usage-cached":
                        stream = re.sub(rb"Last reported [0-9]s ago", b"Last reported 0s ago", stream)
                    if state == "chat-error":
                        stream = re.sub(rb"127\.0\.0\.1:\d+(?= rejected the request)", b"127.0.0.1:00000", stream)
                    decoder_args.extend((str(width), str(len(stream))))
                    normalized.append(stream)
                cells = subprocess.check_output(decoder_args, input=b"".join(normalized)).decode("ascii")
                captures[name][state] = cells
                (args.output / f"{name}-{state}.tsv").write_text(cells, encoding="ascii")
        results = {
            state: compare(expected, captures["rust"][state])
            for state, expected in captures["python"].items()
        }
        report = {"rows": args.rows, "cols": args.cols, "theme": args.theme, "differences": results}
        print(json.dumps(report, indent=2))
        return 0 if args.report_only or not any(any(result.values()) for result in results.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
