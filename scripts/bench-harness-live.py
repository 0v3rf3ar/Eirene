#!/usr/bin/python3 -I
"""Compare two trusted eirene builds on one tiny task each. Offline unless --live is explicit."""

import argparse
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import re
import resource
import shutil
import signal
import subprocess
import sys
import tempfile
import time


MODEL = "Qwen/Qwen4-35B-A3B"
KEY = "EIRENE_HUGGINGFACE_API_KEY"
BASE = "https://router.huggingface.co/v1"
ROUTES = {BASE + "/chat/completions": "chat", BASE + "/models/" + MODEL: "lookup"}
LIMITS = {"chat": 7, "lookup": 1}
INITIAL = {"contract.txt": b"The default retry count must be seven. Keep the delay unchanged.\n",
           "defaults.py": b"RETRIES = 2\nDELAY_MS = 125\n"}
EXPECTED = {**INITIAL, "defaults.py": b"RETRIES = 7\nDELAY_MS = 125\n"}
PROMPT = ("Read both contract.txt and defaults.py. Make exactly one targeted edit to defaults.py "
          "so it matches the contract. Preserve all unrelated text. Read defaults.py again after "
          "the edit to verify the result, then report briefly. Use only read and edit.")


def curl_command(args):
    """Rebuild the transport from fixed options. Only the URL, timeout and session ID vary."""
    url = session = None
    config = False
    timeout = 120.0
    args = iter(args)
    for arg in args:
        if arg in ("--disable", "--silent", "--show-error", "--globoff", "--compressed", "--no-buffer"):
            continue
        value = next(args, None)
        if value is None:
            raise ValueError
        if arg == "--url" and url is None and value in ROUTES:
            url = value
        elif arg == "--config" and not config and value == "-":
            config = True
        elif arg == "--header" and session is None and re.fullmatch(r"X-HF-Session-Id: [a-f0-9-]{36}", value):
            session = value
        elif arg == "--max-time" and re.fullmatch(r"\d+(?:\.\d+)?", value):
            timeout = min(timeout, float(value))
        elif arg not in ("--proto", "--connect-timeout", "--max-filesize", "--write-out",
                          "--noproxy", "--speed-limit", "--speed-time"):
            raise ValueError
    if not url or not config or timeout <= 0:
        raise ValueError
    # stdin remains a direct pipe from eirene to curl. Its private config
    # contains auth and JSON. The wrapper receives only curl's numeric status.
    command = ["/usr/bin/curl", "-q", "--silent", "--globoff", "--compressed", "--proto", "=https",
               "--connect-timeout", "5", "--max-time", str(timeout), "--max-filesize", "8388608",
               "--noproxy", "*", "--no-buffer", "--url", url, "--config", "-",
               "--write-out", "\nHTTP_STATUS=%{http_code}%{stderr}%{http_code}"]
    if session:
        command.extend(["--header", session])
    return ROUTES[url], command


def mock_transport(route, index):
    # Discard the fixture config in the kernel without examining the headers.
    with open(os.devnull, "wb") as sink:
        while os.splice(0, sink.fileno(), 65536):
            pass
    if route == "lookup":
        print(json.dumps({"id": MODEL, "providers": [{"status": "live", "context_length": 1048576,
                                                     "max_completion_tokens": 8192, "supports_tools": True}]}))
    else:
        read = ("read", {"path": "defaults.py"})
        steps = [[("read", {"path": "contract.txt"}), read],
                 [("edit", {"path": "defaults.py", "oldString": "RETRIES = 2", "newString": "RETRIES = 7"})],
                 [read]]
        if index < len(steps):
            delta = {"tool_calls": [
                {"index": i, "id": f"c{index}_{i}", "type": "function",
                 "function": {"name": name, "arguments": json.dumps(params)}}
                for i, (name, params) in enumerate(steps[index])
            ]}
            finish = "tool_calls"
        else:
            delta, finish = {"content": "Checked."}, "stop"
        print("data:", json.dumps({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}))
        print("\ndata: [DONE]\n")
    print("HTTP_STATUS=200", end="")


def transport():
    root = Path(__file__).parent
    with (root / "attempts").open("a+") as ledger:
        fcntl.flock(ledger, fcntl.LOCK_EX)
        ledger.seek(0)
        previous = ledger.read().splitlines()
        try:
            route, command = curl_command(sys.argv[1:])
            index = previous.count(route)
            if any(row not in LIMITS and row != "lookup_timeout" for row in previous) or index >= LIMITS[route]:
                raise ValueError
        except ValueError:
            ledger.write("blocked\n")
            return 22
        ledger.write(route + "\n")
        ledger.flush()
        if not (root / "live").exists():
            mock_transport(route, index)
            return 0
        result = subprocess.run(command, env={"LANG": "C"}, stderr=subprocess.PIPE)
        if result.returncode or result.stderr != b"200":
            if result.stderr in (b"401", b"403", b"407"):
                ledger.write("auth\n")
            elif result.stderr in (b"402", b"429"):
                ledger.write("quota\n")
            elif route == "lookup" and result.returncode == 28:
                # The read-only metadata probe has a shorter deadline than
                # generation. Let eirene exercise its normal fallback.
                ledger.write("lookup_timeout\n")
            else:
                ledger.write("transfer\n")
            return result.returncode
        return 0


def exact(work, expected):
    return (set(p.name for p in work.iterdir()) == set(expected)
            and all(not (work / name).is_symlink() and (work / name).is_file()
                    and (work / name).read_bytes() == value for name, value in expected.items()))


def evidence(work, home):
    calls = {}
    reads = set()
    before = after = False
    total = edits = failures = other = 0
    for session in (home / "sessions").glob("*.jsonl"):
        for line in session.read_text().splitlines():
            row = json.loads(line)
            if row["t"] == "assistant":
                for call in row.get("tool_calls", []):
                    calls[call["id"]] = call["arguments"].get("path", "")
            if row["t"] != "tool_result":
                continue
            total += 1
            if row.get("is_error"):
                failures += 1
                continue
            path = Path(os.path.normpath(work / calls.pop(row["tool_call_id"], "")))
            if row["name"] in ("read", "read_file"):
                if path == work / "defaults.py" and edits and "RETRIES = 7" in row["content"]:
                    after = True
                reads.add(path)
            elif row["name"] in ("edit", "edit_file") and path == work / "defaults.py":
                before = all(work / name in reads for name in INITIAL)
                edits += 1
            else:
                other += 1
    return dict(tool_calls=total, failed_tools=failures, read_both_before_edit=before,
                readback=after, one_edit=edits == 1, only_read_edit=other == 0)


def numeric(value):
    if type(value) in (int, float) and math.isfinite(value) and value >= 0:
        return value


def run(root, binary, candidate, live, key):
    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    slot = root / ("candidate" if candidate else "baseline")
    home, tools, temp = slot / "home", slot / "bin", slot / "tmp"
    work = root / "work"
    for folder in (home, tools, temp, work):
        folder.mkdir(parents=True)
    for name, content in INITIAL.items():
        (work / name).write_bytes(content)
        os.utime(work / name, (1700000000, 1700000000))
    if not exact(work, INITIAL):
        raise ValueError
    config = {"connection": {"provider": "huggingface", "model": MODEL,
                             "providers": {"huggingface": {"request_compression": "off"}}},
              "agent": {"reply_tokens": 2048}}
    (home / "config.json").write_text(json.dumps(config))
    shutil.copyfile(__file__, tools / "curl")
    (tools / "curl").chmod(0o500)
    (tools / "attempts").touch()
    if live:
        (tools / "live").touch()
    env = {"HOME": str(home), "EIRENE_HOME": str(home), "PATH": str(tools), "TMPDIR": str(temp),
           "LANG": "C.UTF-8", KEY: key}
    args = [binary, "--json", "--mode", "auto", "--sandbox", "workspace-write", "--tools", "read,edit",
            "--mcp", "none", "--skills", "none", "--max-steps", "6", "--timeout", "120", "-p", PROMPT]
    started = time.monotonic()
    with subprocess.Popen(args, cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, start_new_session=True) as process:
        try:
            output, _ = process.communicate(timeout=130)
        except BaseException:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
    elapsed = round(1000 * (time.monotonic() - started))
    attempts = (tools / "attempts").read_text().splitlines()
    report = json.loads(output) if output else {}
    checks = evidence(work, home)
    value = numeric(report.get("cost_usd")) if live and report.get("cost_source") != "estimated" else None
    counts = {name: numeric(report.get(name)) for name in
              ("input_tokens", "cached_input_tokens", "output_tokens", "reasoning_tokens",
               "request_count", "retry_count", "context_window", "compaction_count")}
    for name, flag in [("input_tokens", "input_reported"), ("cached_input_tokens", "cache_reported"),
                       ("output_tokens", "output_reported")]:
        if report.get(flag) is False:
            counts[name] = None
    complete = process.returncode == 0 and report.get("status") == "completed"
    stopped = not complete or any(row not in LIMITS and row != "lookup_timeout" for row in attempts)
    files_ok = exact(work, EXPECTED)
    success = (not stopped and files_ok and checks["read_both_before_edit"] and checks["readback"]
               and checks["one_edit"] and checks["only_read_edit"] and checks["failed_tools"] == 0)
    work.rename(slot / "finished")
    return dict(candidate=candidate, sha256=digest, completed=complete, success=success, exact_files=files_ok,
                elapsed_ms=elapsed, chat_attempts=attempts.count("chat"), lookup_attempts=attempts.count("lookup"),
                lookup_timeout="lookup_timeout" in attempts,
                auth="auth" in attempts, quota="quota" in attempts, blocked="blocked" in attempts,
                stopped=stopped, reported_cost_usd=value, **counts, **checks)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, help="Omit to run only the candidate")
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--reverse", action="store_true", help="Run the candidate first")
    parser.add_argument("--live", action="store_true", help="Make up to two real, potentially billable runs")
    parser.add_argument("--configured-key", type=Path, metavar="FILE", help="Read the HF key from FILE with --live")
    args = parser.parse_args()
    if args.configured_key and not args.live:
        parser.error("--configured-key requires --live")
    builds = [(args.candidate.resolve(strict=True), True)]
    if args.baseline:
        builds.insert(0, (args.baseline.resolve(strict=True), False))
    if args.reverse:
        builds.reverse()
    key = "hf_offline_fixture"
    if args.live:
        if args.configured_key:
            key = json.loads(args.configured_key.read_bytes())["connection"]["providers"]["huggingface"]["api_key"]
        else:
            key = os.environ[KEY]
        if not isinstance(key, str) or not re.fullmatch(r"hf_[A-Za-z0-9_-]+", key):
            raise ValueError
    results = []
    with tempfile.TemporaryDirectory(prefix="eirene-ab-", dir="/tmp") as directory:
        for binary, candidate in builds:
            row = run(Path(directory), binary, candidate, args.live, key)
            results.append(row)
            if row["stopped"]:
                break
    print(json.dumps(dict(live=args.live, tasks=results)))
    return int(len(results) != len(builds) or not all(row["success"] for row in results))


if __name__ == "__main__":
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    os.umask(0o077)
    try:
        sys.exit(transport() if Path(__file__).name == "curl" else main())
    except (Exception, KeyboardInterrupt):
        if Path(__file__).name != "curl":
            print('{"success":false,"aborted":true}')
        sys.exit(1)
