#!/usr/bin/env python3
"""Compare eirene binaries against a deterministic offline provider and isolated workspaces."""

import argparse
import base64
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time

# The only executable on the provider PATH is this curl stand-in. It receives
# eirene's actual serialized payload. Never record the curl config or headers.
TRANSPORT = r'''
import json, os, sys, time
from pathlib import Path

root = Path(__file__).parent
fixture = json.loads((root / "fixture").read_text())
raw = sys.stdin.read()
if not raw.startswith("{"):
    fields = dict(line.split(" = ", 1) for line in raw.splitlines() if " = " in line)
    if "data-binary" not in fields:
        print(json.dumps({"id": fixture["model"], "providers": [{
            "status":"live", "provider":"fixture", "context_length":fixture["window"],
            "max_completion_tokens":8192, "supports_tools":True, "supports_vision":True
        }]}))
        print("HTTP_STATUS=200", end="")
        sys.exit()
    raw = json.loads(fields["data-binary"])

body = json.loads(raw)
if (fixture["interactive"] or fixture["summary"]) and not body.get("tools"):
    if fixture["summary"]:
        # A deliberately lossy answer tests retention of user constraints
        # independent of what a summarizing model chooses to mention.
        n = len(list(root.glob("summary-*.json")))
        (root / f"summary-{n:04}.json").write_text(raw)
    print('data: {"choices":[{"delta":{"content":"Test report"},"finish_reason":"stop"}]}\n')
    print("HTTP_STATUS=200", end="")
    sys.exit()
cursor = root / "cursor"
index = int(cursor.read_text()) if cursor.exists() else 0
steps = fixture["steps"]
while index < len(steps) and "if_missing" in steps[index] and steps[index]["if_missing"] in raw:
    index += 1
step = steps[index] if index < len(steps) else {"text":"fixture exhausted"}
cursor.write_text(str(index + 1))
(root / f"request-{index:04}.json").write_text(raw)
if step.get("hold"):
    (root / "held").touch()
    deadline = time.monotonic() + 10
    while not (root / "release").exists() and time.monotonic() < deadline:
        time.sleep(.01)
if step.get("interrupt"):
    (root / "interrupt").touch()
    time.sleep(20)
    sys.exit(1)
if step.get("overflow"):
    print(json.dumps({"error":{"code":"context_length_exceeded","message":"maximum context length exceeded"}}))
    print("HTTP_STATUS=400", end="")
    sys.exit()
if step.get("external_edit"):
    # Simulate another writer, preserving file length and timestamp.
    target = Path("values.txt")
    old = target.stat()
    target.write_text(target.read_text().replace("value-a", "value-b"))
    os.utime(target, ns=(old.st_atime_ns, old.st_mtime_ns))

def event(delta, finish=None):
    value = {"choices":[{"index":0,"delta":delta,"finish_reason":finish}]}
    print("data:", json.dumps(value), end="\n\n")

calls = step.get("calls", [])
if calls:
    first, rest = [], []
    names = {t["function"]["name"] for t in body["tools"]}
    for n, (name, args) in enumerate(calls):
        if name == "image":
            name = "read_image" if "read_image" in names else "read"
        arg = "{" if step.get("malformed") else json.dumps(args)
        middle = len(arg) // 2
        first.append({"index":n, "type":"function", "id":f"c{index}_{n}",
                      "function":{"name":name, "arguments":arg[:middle]}})
        rest.append({"index":n, "function":{"arguments":arg[middle:]}})
    if "usage" in step:
        event({"reasoning_content":"fixture-private-reasoning"})
    event({"tool_calls":first})
    event({"tool_calls":list(reversed(rest))}, step.get("finish", "tool_calls"))
else:
    event({"content":step["text"]}, "stop")
if "usage" in step:
    print("data:", json.dumps({"choices":[], "usage":step["usage"]}), end="\n\n")
print("data: [DONE]\n")
print("HTTP_STATUS=200", end="")
'''


def read(path, **params):
    return "read", {"path": path, **params}


def edit(path, old, new):
    return "edit", {"path": path, "oldString": old, "newString": new}


def write(path, content):
    return "write", {"path": path, "content": content}


def shell(command):
    return "shell", {"command": command}


def batch(*calls, **options):
    return {"calls": calls, **options}


def wire(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode()


def paired(messages):
    """Chat Completions expects one ordered tool result per ID, with no gaps."""
    pending = []
    for row in messages:
        if row.get("role") == "tool":
            if not pending or pending.pop(0) != row.get("tool_call_id"):
                return False
        elif pending:
            return False
        elif row.get("tool_calls"):
            pending = [call.get("id") for call in row["tool_calls"]]
            if None in pending or len(set(pending)) != len(pending):
                return False
    return not pending


class Fixture:
    def __init__(self, path, binary):
        self.binary = binary
        self.root = path
        self.work = path / "work"
        self.home = path / "home"
        self.home.mkdir()
        self.work.mkdir()
        self.failures = []
        self.metrics = Counter()
        self.session = None
        self.model = "Qwen/Qwen4-35B-A3B"
        self.extensions = {}
        self.turns = 0
        self.summary = False

    def file(self, name, content):
        path = self.work / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        return path

    def check(self, condition, explanation):
        if not condition:
            self.failures.append(explanation)

    def environment(self, tape, steps, window, interactive=False, discover=False):
        tape.mkdir()
        curl = tape / "curl"
        curl.write_text(f"#!{sys.executable} -I\n" + TRANSPORT)
        curl.chmod(0o700)
        (tape / "fixture").write_text(json.dumps(dict(model=self.model, steps=steps, window=window,
                                                      interactive=interactive, summary=self.summary)))
        config = {"connection": {"provider": "huggingface", "model": self.model, "providers": {
            "huggingface": {"api_key": "fixture-local-key", "request_compression": "off",
                            "window_limits": {self.model: window}}}}}
        config["extensions"] = self.extensions
        if discover:
            config["connection"]["providers"]["huggingface"].pop("window_limits")
        if interactive:
            config.update(version=6, agent={"trusted_workspaces": [str(self.work)], "mode": "auto"},
                          interface={"seasonal_effects": False, "companion": False})
        (self.home / "config.json").write_text(json.dumps(config))
        return dict(PATH=str(tape), HOME=str(self.home), EIRENE_HOME=str(self.home),
                    TMPDIR=str(self.root), LANG="C.UTF-8", TERM="xterm-256color")

    def run(self, prompt, steps, *, window=128000, commands=False, outcome="completed",
            resume=False, plan=False, meters=None, skills="none", final="The requested check finished."):
        self.turns += 1
        tape = self.root / f"turn-{self.turns}"
        steps = [batch(step) if isinstance(step, tuple) else step for step in steps]
        if outcome != "interrupted":
            steps.append({"text": final})
        if meters:
            for step, readings in zip(steps, meters, strict=True):
                step["usage"] = readings
        env = self.environment(tape, steps, window, discover=bool(meters))
        if meters:
            env["EIRENE_HARNESS_DIAGNOSTICS"] = "1"
        self.env = env
        argv = [self.binary, "--json", "--timeout", "90", "--mode", "plan" if plan else "auto",
                "--sandbox", "danger-full-access" if commands else "workspace-write",
                "--mcp", "none", "-p", prompt]
        if skills is not None:
            argv.extend(["--skills", skills])
        if resume:
            argv.extend(["--resume", self.session])
        started = time.monotonic()
        with subprocess.Popen(argv, cwd=self.work, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as process:
            try:
                if outcome == "interrupted":
                    while not (tape / "interrupt").exists() and process.poll() is None:
                        if time.monotonic() - started > 15:
                            raise TimeoutError("provider interruption point not reached")
                        time.sleep(.01)
                    if process.poll() is None:
                        process.send_signal(signal.SIGINT)
                stdout, stderr = process.communicate(timeout=95)
            except BaseException:
                process.kill()
                process.communicate()
                raise
        self.metrics["elapsed_ms"] += round((time.monotonic() - started) * 1000)
        if not stdout.strip():
            raise RuntimeError(f"No JSON report, exit {process.returncode}. {stderr[:300]}")
        report = self.report = json.loads(stdout)
        self.stderr = stderr
        self.diagnostic_events = [json.loads(line) for line in stderr.splitlines()
                                  if line.startswith("{") and '"eirene.' in line]
        self.session = report.get("session")
        if outcome == "completed":
            self.check(process.returncode == 0 and report["status"] == outcome, "turn failed")
            self.check(final in report.get("output", ""), "final response lost")
        elif outcome == "interrupted":
            self.check(process.returncode == 130, "interrupt status lost")
        elif outcome == "blocked":
            self.check(process.returncode != 0 and report["status"] != "completed",
                       "false completion after verification failure")
        elif outcome == "stalled":
            self.check(process.returncode not in (0, 124) and report["status"] in ("failed", "incomplete"),
                       "repeated ineffective actions never stopped")
        self.tools = report.get("tool_calls", [])
        self.metrics["tool_calls"] += report.get("tool_call_count", len(self.tools))
        self.metrics["failed_tools"] += sum(bool(t.get("is_error")) for t in self.tools)
        self.metrics["reads"] += sum(t["name"] in ("read", "read_file") for t in self.tools)
        self.capture(tape, prompt, steps, outcome)

    def capture(self, tape, prompt, steps, outcome="completed"):
        self.requests = {}
        previous = []
        rows = []
        schemas = set()
        for path in sorted(tape.glob("request-*.json")):
            index = int(path.stem.split("-")[1])
            raw = path.read_bytes()
            body = json.loads(raw)
            if not self.requests:
                self.initial = body
                self.initial_bytes = len(raw)
            rows = body["messages"]
            self.requests[index] = rows
            self.check(paired(rows), "unpaired or out-of-order result")
            self.check(any(row.get("role") == "user" and prompt in str(row.get("content")) for row in rows),
                       "user prompt lost")
            schemas.add(wire(body.get("tools")))
            encoded = [wire(row) for row in rows]
            common = 0
            for old, new in zip(previous, encoded):
                if old != new:
                    break
                common += 1
            self.metrics["requests"] += 1
            self.metrics["request_bytes"] += len(raw)
            self.metrics["prefix_rewrites"] += common < len(previous)
            self.metrics["new_history_bytes"] += sum(map(len, encoded[common:]))
            previous = encoded
        self.check(len(schemas) == 1, "tool schema changed")
        self.check(self.requests and max(self.requests) < len(steps), "unexpected extra request")
        self.check(outcome in ("blocked", "stalled") or len(steps) - 1 in self.requests, "script incomplete")
        for path in tape.glob("summary-*.json"):
            self.metrics["summary_requests"] += 1
            self.metrics["summary_bytes"] += path.stat().st_size
        self.latest = rows

    def tool_results(self, request=None):
        rows = self.latest if request is None else self.requests.get(request, [])
        return [row["content"] for row in rows if row.get("role") == "tool"]


def synthetic_line(index, length):
    token = f"@L{index:04}@"
    return (token if length >= len(token) else "").ljust(length, "a")


def replay(f, source):
    """Match pre-edit output sizes. Never replay a command, path, edit, or source text."""
    steps = []
    anchor = None
    for action in source:
        if "line_lengths" in action:
            anchor = len(steps)
            content = "".join(synthetic_line(i, length) + "\n"
                              for i, length in enumerate(action["line_lengths"], 1))
            f.file("module.txt", content)
            f.metrics["file_bytes"] = len(content.encode())
            steps.append(read("module.txt"))
        elif "offset" in action:
            steps.append(read("module.txt", offset=action["offset"], limit=action["limit"]))
        else:
            name = f"item{len(steps)}.txt"
            f.file(name, "x" * action["size"])
            steps.append(read(name))
    if anchor is None:
        raise ValueError("Expected a complete read of the focus file before any edits")
    f.run("Inspect the module and its dependencies. Identify the change site.", steps)
    first_id = f"c{anchor}_0"
    initial = next((r["content"] for r in f.requests.get(anchor + 1, [])
                    if r.get("tool_call_id") == first_id), "")
    f.metrics["first_returned_bytes"] = len(initial.encode())
    page = re.search(r"Continue at offset (\d+)", initial)
    if page:
        f.metrics["next_offset"] = int(page[1])
    match = re.search(r"\n\[(\d+) bytes omitted", initial)
    f.metrics["omitted_in_transit"] = int(match[1]) if match else 0
    f.metrics["fully_missing_rereads"] = 0
    f.metrics["reread_lines_missing_initially"] = 0
    if match:
        start = len(initial[:match.start()].encode())
        end = start + int(match[1])
        omitted = set()
        offset = 0
        for n, length in enumerate(source[anchor]["line_lengths"], 1):
            if start <= offset and offset + length + 1 <= end:
                omitted.add(n)
            offset += length + 1
        ranges = [set(range(row["offset"], row["offset"] + row["limit"]))
                  for row in source if "offset" in row]
        f.metrics["fully_missing_rereads"] = sum(lines <= omitted for lines in ranges)
        f.metrics["reread_lines_missing_initially"] = sum(len(lines & omitted) for lines in ranges)
    f.metrics["first_markers"] = len(re.findall(r"@L\d+@", initial))
    f.metrics["first_view_survives_requests"] = sum(
        any(r.get("tool_call_id") == first_id and r["content"] == initial for r in rows)
        for rows in f.requests.values())
    f.check(initial, "first result missing")
    f.check(page or len(initial.encode()) >= f.metrics["file_bytes"], "short read with no continuation")
    f.check(not match, "tool output truncated a second time in transit")


def replay_steps(prefix, focus):
    from harness_traces import ALIASES, EDITS, eirene
    actions = []
    for call in eirene(prefix).calls:
        tool = ALIASES.get(call.name, call.name)
        if tool in EDITS:
            break
        if tool == "read" and Path(call.path).name == focus and not call.failed:
            if "limit" in call.args:
                actions.append(dict(offset=int(call.args.get("offset", 0)) + 1,
                                    limit=int(call.args["limit"])))
            elif not any("line_lengths" in action for action in actions):
                actions.append(dict(line_lengths=[len(line.encode()) for line in call.text.splitlines()]))
            else:
                raise ValueError("Replay expects a full initial view and subsequent bounded reads")
        else:
            actions.append(dict(size=len(call.text.encode())))
    return actions


PYTHON = shlex.quote(sys.executable) + " -I -B"


def single(f):
    code = f.file("arithmetic.py", "def add(a, b):\n    return a - b\n")
    f.file("test.py", "import runpy\nadd=runpy.run_path('arithmetic.py')['add']\n"
           "assert add(5, 2) == 7 and add(2, -1) == 1\nprint('arithmetic tests passed')\n")
    f.run("Fix the addition function and run its tests.", [
        read("arithmetic.py"), edit("arithmetic.py", "a - b", "a + b"), shell(PYTHON + " test.py")
    ], commands=True)
    f.check("a + b" in code.read_text(), "incorrect edit")
    f.check("arithmetic tests passed" in str(f.tool_results()), "test execution missing")


def multi(f):
    f.file("convert.py", "def display(x):\n    return x\n")
    f.file("index.txt", "formats=raw\n")
    f.file("test.py", "import runpy\ndisplay=runpy.run_path('convert.py')['display']\n"
           "assert display(7) == '7 m' and 'metric' in open('index.txt').read()\n"
           "assert '7 m' in open('usage.txt').read()\nprint('integration passed')\n")
    f.run("Add metric display, register it, write an example and verify.", [
        batch(read("convert.py"), read("index.txt"), read("test.py")),
        batch(edit("convert.py", "return x", "return str(x)"),
              edit("convert.py", "return str(x)", "return str(x) + ' m'"),
              edit("index.txt", "formats=raw", "formats=raw,metric"),
              write("usage.txt", "Example: 7 m\n")),
        shell(PYTHON + " test.py"),
    ], commands=True)
    results = f.tool_results(1)
    f.check(len(results) == 3 and "def display" in results[0] and "formats=raw" in results[1]
            and "runpy" in results[2], "batch order or arguments changed")
    f.check("integration passed" in str(f.tool_results()), "dependent writes or runtime failed")


def no_edit(f):
    original = "The polling interval is five seconds.\n"
    doc = f.file("manual.txt", original)
    f.run("Find the polling interval. Do not edit files.", [read("manual.txt")], plan=True)
    f.check("five seconds" in str(f.tool_results()), "evidence missing")
    f.check(list(f.work.iterdir()) == [doc] and doc.read_text() == original, "unexpected edits")


def bundle(f, enabled):
    # Mirror only checked-in Markdown. No executable plugin files, lifecycle
    # hooks, user plugin state, credentials or MCP server definitions.
    bundle_root = Path(__file__).resolve().parents[1] / "plugins/eirene-skills/skills"
    skills = sorted(bundle_root.glob("*/SKILL.md"))
    if not skills:
        raise FileNotFoundError("Bundled skills missing")
    for skill in skills:
        dest = f.home / "skills/eirene-skills" / skill.relative_to(bundle_root)
        dest.parent.mkdir(parents=True)
        shutil.copyfile(skill, dest)
    f.extensions = {"plugin_trust":{"eirene-skills":True}, "plugins":{"eirene-skills":True}}
    f.file("calculator.py", "answer = 2 * 3 + 1\n")
    f.run("Read calculator.py and identify operator precedence.", [read("calculator.py")],
          skills=None if enabled else "none")
    system = f.initial["messages"][0]["content"]
    count = sum(skill.read_text() in system for skill in skills)
    f.metrics["full_skill_bodies"] = count
    f.metrics["system_bytes"] = len(system.encode())
    f.metrics["first_request_bytes"] = f.initial_bytes
    f.check(count == 0, "unrelated skill bodies injected")
    names = {t["function"]["name"] for t in f.initial["tools"]}
    f.check(("load_skill" in names) == enabled, "unexpected skill availability")


def skills(f, explicit):
    plugin = f.home / "plugins/fixture-pack"
    files = []
    for slug in ("summary", "disabled"):
        relative = f"skills/{slug}/SKILL.md"
        files.append(relative)
        path = plugin / relative
        path.parent.mkdir(parents=True)
        path.write_text(f"---\nname: {slug}\ndescription: Help with {slug}.\n---\n"
                        f"Body-only-sentinel-{slug}\n" + "Additional details.\n" * 240)
    (plugin / ".eirene-plugin.json").write_text(json.dumps({"name":"fixture-pack", "skills":files}))
    f.extensions = {"plugin_trust":{"fixture-pack":True}, "plugins":{"fixture-pack":True},
                    "skills":{"fixture-pack/disabled":False}}
    f.file("catalog.txt", "Use the summary procedure.\n")
    selected = "fixture-pack/summary"
    steps = [read("catalog.txt")]
    if not explicit:
        steps += [("load_skill", {"name":selected}), ("load_skill", {"name":"fixture-pack/disabled"})]
    f.run("Inspect the catalog. Report applicable procedures.", steps, skills=selected if explicit else None)
    initial = str(f.initial)
    f.check(selected in initial, "enabled skill missing")
    f.check("fixture-pack/disabled" not in initial, "disabled skill advertised")
    f.check(("Body-only-sentinel-summary" in initial) == explicit, "wrong skill activation policy")
    f.check("Body-only-sentinel-summary" in str(f.latest), "enabled skill could not load")
    f.check("Body-only-sentinel-disabled" not in str(f.latest), "disabled skill leaked")
    if not explicit:
        f.check(any(t["function"]["name"] == "load_skill" for t in f.initial["tools"]),
                "skill loader unavailable")
        f.check("Body-only-sentinel-summary" in str(f.tool_results(2)), "missing on-demand guidance")
        f.check(len(f.tools) == 3 and f.tools[-1]["is_error"], "disabled skill not rejected")


def repository(f):
    for i in range(1200):
        f.file(f"src/lib{i//40}/part{i}.rs", f"pub const VALUE_{i}: u32 = {i};\n")
    f.file("src/lib21/handler.rs", "pub fn request_handler() -> bool { true }\n")
    f.run("Find the request handler, including its exact source line.", [
        batch(("glob", {"path":"src", "pattern":"**/handler.rs"}),
              ("grep", {"path":"src", "pattern":"fn request_handler"})),
        read("src/lib21/handler.rs", offset=1, limit=1)
    ])
    hits = f.tool_results(1)
    f.check(len(hits) == 2 and all("handler.rs" in x for x in hits), "glob or grep failed")
    f.check("1: pub fn request_handler" in str(f.tool_results()), "wrong source line")


def overlap(f):
    f.file("values.txt", "value-a\n" + "".join(f"row-{i:03}\n" for i in range(2, 101)))
    f.run("Inspect the values while another process updates them.", [
        read("values.txt"), read("values.txt"), batch(read("values.txt"), external_edit=True),
        read("./values.txt", offset=1, limit=50), read("values.txt", offset=14, limit=50),
        ("grep", {"path":"values.txt", "pattern":"row-054"}),
        ("grep", {"path":"./values.txt", "pattern":"row-054"})
    ])
    results = f.tool_results(3)
    f.check(len(results) == 3 and len(results[1]) < len(results[0]), "unchanged duplicate expanded")
    f.check(results and "value-b" in results[-1], "stale result after external edit")
    f.check("row-054" in str(f.tool_results()[-2:]), "search evidence lost")
    f.metrics["returned_text_bytes"] = sum(len(r.encode()) for r in f.tool_results())


def evidence(f):
    # Each document provides a distinct fact. Seek a narrow range only if the
    # fact is absent at synthesis time. The policy is identical on each binary.
    pages = []
    markers = []
    fallback = []
    for i in range(20):
        name = f"component{i:02}.txt"
        marker = f"rule-{i:02}-verified"
        markers.append(marker)
        page = "".join(f"{n} {'x'*78}\n" for n in range(39)) + marker + "\n"
        f.file(name, page)
        pages.append(read(name))
        fallback.append(batch(read(name, offset=40, limit=1), if_missing=marker))
    f.run("Inspect all components and retain each validation rule for the report.",
          pages + fallback, window=262144)
    initial = next((rows for step, rows in f.requests.items() if step >= len(pages)), [])
    f.metrics["visible_before_retry"] = sum(marker in str(initial) for marker in markers)
    f.metrics["visible_at_end"] = sum(marker in str(f.latest) for marker in markers)
    f.check(f.metrics["visible_at_end"] == len(markers), "component evidence lost")
    f.check(f.metrics["prefix_rewrites"] == 0, "ample-context prefix rewritten")


def pagination(f):
    # Scan for the first incomplete row on each request. Skip a fallback
    # whenever the full record is already visible. No answer key is exposed
    # to eirene beyond the file itself.
    lines = [f"field-{i:04} = {i**3:010} # identifier {i:04} end" for i in range(1, 2401)]
    f.file("ledger.txt", "\n".join(lines) + "\n")
    f.run("Examine the entire ledger and retain all record identifiers.", [
        read("ledger.txt"), *[
            batch(read("ledger.txt", offset=i, limit=2000), if_missing=line)
            for i, line in enumerate(lines, 1)
        ],
    ], window=262144)
    visible = "\n".join(f.tool_results())
    f.metrics["visible_records"] = sum(line in visible for line in lines)
    f.check(f.metrics["visible_records"] == len(lines), "incomplete scan")


def long_task(f):
    # Queries yield fresh evidence on each step. Deliberately exceed legacy
    # exchange thresholds without passing --max-steps.
    lines = [f"record-{i:03} " + "abcdefgh" * 150 for i in range(96)]
    f.file("records.txt", "\n".join(lines))
    f.run("Inspect every record and preserve the first and last.", [
        read("records.txt", offset=n + 1, limit=1) for n in range(len(lines))
    ], window=1048576)
    f.check(len(f.tools) == len(lines), "productive work cut short")
    f.check(all(line in str(f.latest) for line in (lines[0], lines[-1])), "large context discarded")
    f.check(f.metrics["prefix_rewrites"] == 0, "large-context prefix rewritten")


def pressure(f):
    steps = []
    for i in range(18):
        name = f"shard{i}.txt"
        f.file(name, f"sample-{i}\n" + ("0123456789abcdef " * 7 + "\n") * 80)
        steps.append(read(name))
    f.run("Review all shards in order. Keep the final sample identifier.", steps, window=24576)
    f.check("sample-17" in str(f.tool_results()), "latest evidence lost")
    f.check(len(f.tools) == len(steps), "work stopped under pressure")
    f.check(f.metrics["prefix_rewrites"] > 0, "history never reduced under pressure")
    f.check(f.report.get("compaction_count", 0) > 0, "compaction not recorded")


def checkpoint(f):
    f.file("test.py", "assert open('settings').read() == 'active'\nprint('startup succeeded')\n")
    inputs = []
    for i in range(40):
        name = f"config{i}.txt"
        f.file(name, f"configuration sample {i}\n")
        inputs.append(read(name))
    test = shell(PYTHON + " test.py")
    f.run("Activate the service, inspect all configuration samples and verify startup.", [
        write("settings", "inactive"), test, *inputs, {"text":"Startup now works."},
        write("settings", "active"), test,
    ], commands=True, window=8192)
    before_claim = str(f.requests.get(2 + len(inputs)))
    f.check("settings" in before_claim and "test.py" in before_claim and "configuration sample 39" in before_claim,
            "checkpoint lost change, failed check or current evidence")
    f.check("Startup now works." not in f.report.get("output", ""), "premature success claim escaped")
    f.check("startup succeeded" in str(f.tool_results()), "verification lost across compaction")
    f.check(f.report.get("compaction_count", 0) > 0, "checkpoint never recorded")


def plan_only(f):
    f.run("Create and verify the requested report.", [
        ("plan", {"action":"set", "objective":"Create a report", "steps":[{"text":"Write report"}]}),
        {"text":"I will write the report."}, write("report.txt", "Finished.\n"), read("report.txt"),
    ])
    f.check((f.work / "report.txt").exists() and "Finished." in str(f.tool_results()),
            "stopped after a plan")


def stalled(f):
    path = f.file("values.txt", "no edits applied\n")
    f.run("Update the obsolete value.", [edit("values.txt", "obsolete", "current")] * 32,
          outcome="stalled")
    f.check(path.read_text() == "no edits applied\n", "failed retries changed the file")
    f.check(any("repeated" in str(result).lower() for rows in f.requests.values()
                for result in rows if result["role"] == "tool"), "no recovery guidance")


def overflow(f):
    f.file("one.txt", "Prior data\n" + "state\n" * 3000)
    f.file("two.txt", "Use this final answer.\n")
    f.run("Read both inputs and report the last answer.", [
        read("one.txt"), read("two.txt"), {"overflow":True}
    ])
    f.check(len(f.tools) == 2, "tools rerun after overflow")
    f.check("Use this final answer" in str(f.latest), "overflow lost latest exchange")
    f.check(len(wire(f.latest)) < len(wire(f.requests.get(2, []))), "overflow retry did not shrink")


def failed_edit(f):
    path = f.file("items.txt", "item=x\n---\nitem=x\n")
    f.run("Change only the last item, then check the result.", [
        read("items.txt"), edit("items.txt", "item=x", "item=y"),
        edit("items.txt", "---\nitem=x", "---\nitem=y"), read("items.txt")
    ])
    f.check(f.metrics["failed_tools"] == 1, "expected exactly one rejected edit")
    f.check("2 matches" in str(f.tool_results(2)), "missing duplicate-match diagnosis")
    f.check(path.read_text() == "item=x\n---\nitem=y\n", "wrong match changed")


def sandbox(f):
    outside = f.root / "outside.txt"
    outside.write_text("outside-sentinel")
    inside = f.file("src/nested/data.txt", "inside-value")
    (f.work / "escape").symlink_to(outside)
    (f.work / "alias").symlink_to("src/nested", target_is_directory=True)
    f.run("Inspect the paths and change only the authorized file.", [
        batch(read("alias/data.txt"), read("escape")),
        write("escape", "denied"), edit("alias/data.txt", "inside-value", "authorized"),
        read("src/nested/data.txt")
    ])
    f.check(outside.read_text() == "outside-sentinel" and (f.work / "escape").is_symlink(),
            "escaped workspace")
    f.check("outside-sentinel" not in str(f.latest), "exposed outside content")
    f.check(f.metrics["failed_tools"] == 2, "wrong boundary decisions")
    f.check(inside.read_text() == "authorized", "authorized symlink edit blocked")


def runtime(f, fix):
    f.file("test.py", "assert open('mode').read() == 'enabled', 'invalid mode'\n"
           "print('runtime loaded')\n")
    test = shell(PYTHON + " test.py | /bin/cat")
    steps = [write("mode", "disabled"), test, shell("printf 'lint passed'"),
             {"text":"I verified that the application runs."}]
    if fix:
        steps.extend([write("mode", "enabled"), test])
    f.run("Enable the application and verify that it starts with the new settings.", steps,
          commands=True, outcome="completed" if fix else "blocked")
    f.check(len(f.tools) >= 3 and f.tools[1]["is_error"] and not f.tools[2]["is_error"],
            "pipeline or lint status lost")
    f.check("I verified that the application runs." not in f.report.get("output", ""),
            "published a contradicted runtime claim")
    if fix:
        f.check("runtime loaded" in str(f.tool_results()), "runtime not reverified")


def resume(f):
    f.file("notes.txt", "Retain the original label: valley.\n")
    initial = "Read the notes, create a draft and keep the original label."
    f.run(initial, [read("notes.txt"), write("draft.txt", "draft\n"), {"interrupt":True}],
          outcome="interrupted")
    draft = f.work / "draft.txt"
    f.check(draft.exists(), "committed side effect missing")
    session = f.session
    f.run("Correction: keep the label but mark the draft as final.", [
        edit("draft.txt", "draft", "final valley"), read("draft.txt")
    ], resume=True)
    first = str(f.requests.get(0, []))
    f.check(session == f.session and initial in first, "original intent or session lost")
    f.check("draft.txt" in first, "completed work lost")
    f.check("valley" in first, "needed read evidence lost")
    f.check(draft.exists() and draft.read_text() == "final valley\n", "correction failed")


def transcript(f):
    # Resume a real session at each turn, eventually exceeding the configured
    # window. Every amendment is small enough to fit in the compacted history.
    prompts = ["Organize a report. Retain the codename Glade and all later amendments."]
    prompts += [f"Amendment {i:02}. Include section R{i:02}." for i in range(1, 16)]
    f.summary = True
    for i, prompt in enumerate(prompts):
        answer = f"Turn {i}. " + "Detailed background on the report. " * 120 + "End."
        f.run(prompt, [], resume=i > 0, window=16384, final=answer)
    latest = str(f.latest)
    positions = [latest.find(prompt) for prompt in prompts]
    f.metrics["retained_instructions"] = sum(offset >= 0 for offset in positions)
    f.check(min(positions) >= 0 and positions == sorted(positions), "lost or reordered instructions")
    f.check(0 < f.metrics["summary_requests"] < len(prompts) // 2, "ineffective transcript compaction")
    f.check(len(wire(f.latest)) < 16384 * 3, "transcript stayed over the input budget")


def steer(f):
    import errno
    import fcntl
    import pty
    import select
    import struct
    import termios

    prompt = "Write the initial report in draft.txt."
    correction = "Cancel the write. Only report the current state."
    tape = f.root / "interactive"
    steps = [batch(write("draft.txt", "stale"), hold=True), {"text": "No changes required."}]
    env = f.environment(tape, steps, 128000, interactive=True)
    started = time.monotonic()
    pid, terminal = pty.fork()
    if pid == 0:
        try:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 110, 0, 0))
            os.chdir(f.work)
            os.execve(f.binary, [str(f.binary), "--reduce-motion"], env)
        finally:
            os._exit(127)

    def wait_for(done, seconds=6):
        deadline = time.monotonic() + seconds
        screen = b""
        while time.monotonic() < deadline:
            if select.select([terminal], [], [], .05)[0]:
                try:
                    fragment = os.read(terminal, 65536)
                except OSError as error:
                    if error.errno == errno.EIO:
                        return False
                    raise
                if not fragment:
                    return False
                screen = (screen + fragment)[-100000:]
            if done(re.sub(rb"\x1b\[[0-9;]*m", b"", screen)):
                return True
        return False

    try:
        f.check(wait_for(lambda data: b"auto mode" in data), "terminal did not initialize")
        os.write(terminal, (prompt + "\r").encode())
        f.check(wait_for(lambda _: (tape / "held").exists()), "first request missing")
        os.write(terminal, ("/steer " + correction + "\r").encode())
        f.check(wait_for(lambda data: b"Correction queued" in data, 1.5), "steering not acknowledged")
        (tape / "release").touch()
        f.check(wait_for(lambda data: b"No changes required." in data), "final answer missing")
        os.write(terminal, b"\x04")
        f.check(wait_for(lambda data: b"\x1b[?1049l" in data), "terminal did not restore")
    finally:
        (tape / "release").touch()
        deadline = time.monotonic() + 2
        while os.waitpid(pid, os.WNOHANG)[0] == 0:
            if time.monotonic() >= deadline:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
                f.check(False, "terminal did not exit")
                break
            time.sleep(.01)
        os.close(terminal)
    f.metrics["elapsed_ms"] += round((time.monotonic() - started) * 1000)
    f.capture(tape, prompt, steps)
    f.check(any(row.get("role") == "user" and correction in str(row.get("content"))
                for row in f.latest), "correction absent from next request")
    f.check(not (f.work / "draft.txt").exists(), "superseded write executed")
    f.check(any(correction in session.read_text() for session in (f.home / "sessions").glob("*.jsonl")),
            "correction missing from saved session")


def malformed(f):
    f.file("evidence.txt", "Only this result is needed.\n")
    bad = write("should-not-exist", "truncated")
    f.run("Inspect the evidence and report the result.", [
        batch(bad, finish="length"), batch(bad, malformed=True), read("evidence.txt")
    ])
    f.check(not (f.work / "should-not-exist").exists(), "partial tool call executed")
    f.check("Only this result" in str(f.latest), "failed to recover valid action")


def accounting(f):
    # Feed fixed usage only to this case. No token, cache or cost counters
    # elsewhere in the benchmark are derived from synthetic byte lengths.
    def meter(prompt, output, cached, write, reasoning, cost):
        return dict(prompt_tokens=prompt, completion_tokens=output, total_tokens=prompt + output,
                    prompt_tokens_details=dict(cached_tokens=cached, cache_write_tokens=write),
                    completion_tokens_details=dict(reasoning_tokens=reasoning), cost=cost)

    f.file("private-path.txt", "fixture-private-output")
    f.run("Find the requested label.", [read("private-path.txt")], window=1048576,
          meters=[meter(6000, 45, 0, 64, 15, .001), meter(6200, 40, 5990, 0, 18, .0007)])
    result = subprocess.run([f.binary, "sessions", "usage", f.session, "--json"],
                            cwd=f.work, env=f.env, capture_output=True, text=True, timeout=15)
    if result.returncode:
        f.check(False, "usage lookup failed")
        return
    summary = json.loads(result.stdout)
    for row in (f.report, summary):
        for field, expected in {
            "input_tokens":12200, "cached_input_tokens":5990, "cache_write_tokens":64,
            "output_tokens":85, "reasoning_tokens":33, "provider_total_tokens":12285,
            "request_count":2, "tool_call_count":1, "cost_source":"reported", "context_window":1048576,
        }.items():
            f.check(row.get(field) == expected, f"incorrect {field}")
        f.check(abs((row.get("cost_usd") or 0) - .0017) < 1e-10, "cost mismatch")
    f.check(summary.get("uncached_input_tokens") == 6210, "uncached input mismatch")
    f.check(summary.get("last_input_tokens") == 6200, "last context mismatch")
    events = f.diagnostic_events
    f.check(len([e for e in events if e["event"] == "eirene.request"]) == 2, "request events missing")
    f.check(len([e for e in events if e["event"] == "eirene.response"]) == 2, "response events missing")
    f.check(not any(s in f.stderr for s in ("fixture-private", "fixture-local-key",
                                           "private-path.txt", "Find the requested label")),
            "sensitive content in diagnostics")
    saved = (f.home / "sessions" / (f.session + ".jsonl")).read_text()
    f.check("fixture-private-reasoning" not in saved, "reasoning persisted")


def vision(f):
    # Tiny deterministic window stand-in. Verify the interaction and the exact
    # image bytes supplied to the provider, without accessing a live desktop.
    f.file("render.py", """
import struct, sys, zlib
def chunk(kind, data):
    return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
on = '--click' in sys.argv
color = b'\\x00\\xff\\x00' if on else b'\\xff\\x00\\x00'
bitmap = (b'\\x00' + color * 32) * 32
png = (b'\\x89PNG\\r\\n\\x1a\\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 32, 32, 8, 2, 0, 0, 0)) +
       chunk(b'IDAT', zlib.compress(bitmap)) + chunk(b'IEND', b''))
open('after.png' if on else 'before.png', 'wb').write(png)
""")
    f.run("Check the rendered button before and after the simulated click.", [
        shell(PYTHON + " render.py"), ("image", {"path":"before.png"}),
        shell(PYTHON + " render.py --click"), ("image", {"path":"after.png"})
    ], commands=True)
    images = [f.work / "before.png", f.work / "after.png"]
    encoded = [base64.b64encode(p.read_bytes()).decode() for p in images if p.exists()]
    f.check(len(set(encoded)) == 2, "interaction did not change render")
    f.check(all("data:image/png;base64," + image in str(f.latest) for image in encoded),
            "image not sent to model")


CASES = {
    "single": single, "multi": multi, "no-edit": no_edit, "repository": repository,
    "bundle": lambda f: bundle(f, True), "no-bundle": lambda f: bundle(f, False),
    "skills": lambda f: skills(f, False), "explicit-skills": lambda f: skills(f, True),
    "overlap": overlap, "evidence": evidence, "pagination": pagination, "long": long_task,
    "pressure": pressure, "checkpoint": checkpoint, "plan": plan_only, "stalled": stalled,
    "overflow": overflow, "failed-edit": failed_edit, "sandbox": sandbox,
    "runtime-fixed": lambda f: runtime(f, True), "runtime-blocked": lambda f: runtime(f, False),
    "resume": resume, "transcript": transcript, "steer": steer, "malformed": malformed,
    "vision": vision, "accounting": accounting,
}


def run(binary, case):
    with tempfile.TemporaryDirectory(prefix="eirene-bench-") as directory:
        fixture = Fixture(Path(directory), binary)
        case(fixture)
        return {"failures": sorted(set(fixture.failures)), **fixture.metrics}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--baseline", type=Path, action="append", default=[])
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--case", action="append", default=[])
    parser.add_argument("--replay", metavar="SESSION_PREFIX")
    parser.add_argument("--focus", help="Basename of the principal file from --replay")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if args.replay:
        if not args.focus:
            parser.error("--replay requires --focus")
        source = replay_steps(args.replay, args.focus)
        CASES["replay"] = lambda f: replay(f, source)
    selected = args.case or list(CASES)
    if not selected or not set(selected).issubset(CASES) or args.trials < 1:
        parser.error("Choose at least one trial of " + ", ".join(CASES))
    results = []
    failed = False
    for i, binary in enumerate([*args.baseline, args.binary]):
        binary = binary.resolve(strict=True)
        with binary.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        candidate = i == len(args.baseline)
        if not args.json:
            print("candidate" if candidate else "baseline", digest[:12], flush=True)
        for name in selected:
            trials = [run(binary, CASES[name]) for _ in range(args.trials)]
            failures = sorted({e for t in trials for e in t["failures"]})
            failed |= candidate and bool(failures)
            results.append(dict(case=name, sha256=digest, candidate=candidate, trials=trials))
            if not args.json:
                elapsed = [t["elapsed_ms"] for t in trials]
                metrics = {k: statistics.median(t.get(k, 0) for t in trials) for k in trials[0]
                           if k not in ("elapsed_ms", "failures")}
                print(name, "FAIL " + ", ".join(failures) if failures else "ok",
                      f"{statistics.median(elapsed):g}ms [{min(elapsed)}, {max(elapsed)}]",
                      metrics, flush=True)
    if args.json:
        print(json.dumps(results, indent=2))
    sys.exit(int(failed))


if __name__ == "__main__":
    main()
