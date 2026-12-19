#!/usr/bin/env python3
"""Reconstruct local agent traces without printing source, prompts, commands or reasoning."""

import argparse
from collections import Counter
from contextlib import closing
from dataclasses import dataclass
import json
from pathlib import Path
import re
import sqlite3


SESSIONS = Path.home() / ".local/share/eirene/sessions"
DATABASE = Path.home() / ".local/share/opencode/opencode.db"
ALIASES = {"read_file": "read", "edit_file": "edit", "write_file": "write",
           "search_text": "grep", "run_command": "shell", "bash": "shell"}
EDITS = {"edit", "write", "apply_patch", "edit_files"}
TOOLS = EDITS | {"read", "shell", "glob", "grep", "read_image", "delegate_tasks", "load_skill", "plan"}
OUTCOMES = {"completed", "failed", "incomplete", "cancelled", "interrupted", "timed_out"}
FINISHES = {"stop", "tool-calls", "length", "content-filter", "error", "other", None}


def safe_prefix(prefix):
    if not re.fullmatch(r"[a-zA-Z0-9_-]{4,128}", prefix):
        raise ValueError("Specify a session ID or a unique prefix of at least four characters")
    return prefix


def unique(rows):
    if len(rows) != 1:
        raise ValueError("Expected exactly one matching session")
    return rows[0]


def byte_len(text):
    return len(text.encode("utf-8"))


@dataclass
class Call:
    name: str
    args: dict
    text: str
    failed: bool
    seconds: float
    step: int | None = None
    images: int = 0
    exit_code: int | None = None
    signalled: bool = False

    @property
    def path(self):
        path = self.args.get("path")
        return path if isinstance(path, str) else ""

    def numbered(self):
        # eirene stores the internal (zero-based) offset. The returned line
        # numbers are one-based in both formats and are authoritative here.
        if (self.step is None and not self.args.keys() & {"offset", "limit", "pattern", "tail"}
                and not self.text.startswith("1: ")):
            return dict(enumerate(self.text.splitlines(), 1))
        return {int(i): line for i, line in re.findall(r"^(\d+): (.*)$", self.text, re.M)}


@dataclass
class Trace:
    prompt: str
    calls: list[Call]
    summary: dict
    steps: list[dict]

    def analyze(self, focus, timeline):
        counts = Counter()
        failures = Counter()
        seen_calls = set()
        seen_output = set()
        paths = {}
        events = []
        initial = {}
        repeated = redundant = identical = repeated_bytes = 0
        first_edit = first_success = None
        focus_reads = focus_repeats = focus_lines = 0
        for i, call in enumerate(self.calls, 1):
            tool = ALIASES.get(call.name, call.name)
            if tool not in TOOLS:
                tool = "other"
            counts[tool] += 1
            if call.failed:
                failures[tool] += 1
            if tool in EDITS:
                first_edit = first_edit or i
                if not call.failed:
                    first_success = first_success or i
            key = (call.name, json.dumps(call.args, sort_keys=True))
            same_call = key in seen_calls
            repeated += same_call
            seen_calls.add(key)
            duplicate = False
            if (tool in {"read", "shell", "grep", "glob"} and call.text
                    and not call.failed and not call.images):
                payload = (tool, call.text)
                duplicate = payload in seen_output
                if duplicate:
                    repeated_bytes += byte_len(call.text)
                    identical += 1
                seen_output.add(payload)
            event = dict(call=i, tool=tool, error=call.failed, text_bytes=byte_len(call.text),
                         seconds=round(call.seconds, 6), same_arguments=same_call,
                         same_output=duplicate)
            if call.step is not None:
                event["step"] = call.step
            if call.images:
                event["images"] = call.images
            if call.exit_code is not None:
                event["exit_code"] = call.exit_code
            if call.signalled:
                event["signalled"] = True
            if call.args.get("sandbox_permissions") == "require_escalated":
                event["escalation_requested"] = True
            if call.path:
                event["target"] = paths.setdefault(call.path, len(paths) + 1)
            if focus and tool == "read" and Path(call.path).name == focus and not call.failed:
                focus_reads += 1
                lines = call.numbered()
                if lines:
                    matches = sum(initial.get(n) == text for n, text in lines.items())
                    event.update(lines=[min(lines), max(lines)], matching_initial_lines=matches)
                    if first_edit is None:
                        focus_lines += len(lines)
                        redundant += matches
                        focus_repeats += matches == len(lines)
                        initial.update(lines)
            if timeline:
                events.append(event)
        result = dict(self.summary, tool_calls=len(self.calls), tools=counts, failures=failures,
                      dedicated_reads=counts["read"] + counts["read_image"],
                      reported_tool_failures=sum(failures.values()),
                      first_edit_attempt=first_edit, first_successful_edit=first_success,
                      calls_before_first_success=first_success - 1 if first_success else None,
                      sum_tool_seconds=round(sum(c.seconds for c in self.calls), 3),
                      sum_change_seconds=round(sum(c.seconds for c in self.calls
                                                   if ALIASES.get(c.name, c.name) in EDITS), 3),
                      same_arguments=repeated, identical_inspection_outputs=identical,
                      identical_inspection_bytes=repeated_bytes,
                      images_returned=sum(c.images for c in self.calls))
        if self.summary["runtime"] == "opencode":
            result.update(nonzero_exits=sum(c.exit_code not in (0, None) for c in self.calls),
                          signals=sum(c.signalled for c in self.calls))
        else:
            result.update(escalations_requested=sum(c.args.get("sandbox_permissions") == "require_escalated"
                                                   for c in self.calls))
        if focus:
            result.update(focus_reads=focus_reads, pre_edit_focus_lines=focus_lines,
                          pre_edit_matching_lines=redundant, pre_edit_unchanged_reads=focus_repeats,
                          pre_edit_distinct_lines=len(initial))
        if timeline:
            result.update(events=events, steps=self.steps)
        return result, initial


def usage(total, cached, output, reasoning, cost, write=0):
    return dict(input=total, cached_input=cached, cache_write=write,
                uncached_input=total - cached if total is not None and cached is not None else None,
                cache_hit_percent=round(100 * cached / total, 4) if total and cached is not None else None,
                output=output, reasoning=reasoning,
                recorded_cost_usd=round(cost, 12) if cost is not None else None)


def eirene(prefix, root=SESSIONS):
    path = unique(list(root.glob(safe_prefix(prefix) + "*.jsonl")))
    with path.open(encoding="utf-8") as file:
        records = [json.loads(row) for row in file if row.strip()]
    args = {}
    calls = []
    turns = []
    meters = []
    users = []
    assistant_rows = 0
    explicit_compactions = unmatched_results = 0
    for row in records:
        kind = row["t"]
        if kind == "assistant":
            assistant_rows += 1
            for call in row.get("tool_calls", []):
                args[call["id"]] = call["arguments"]
        elif kind == "user" and not row.get("compaction_summary"):
            users.append(row["content"])
        elif kind == "tool_result":
            call_id = row["tool_call_id"]
            unmatched_results += call_id not in args
            arguments = args.pop(call_id, {})
            failed = row.get("is_error", False)
            calls.append(Call(row["name"], arguments if isinstance(arguments, dict) else {},
                              row["content"], failed, row.get("seconds", 0),
                              images=int(row["name"] == "read_image" and not failed)))
        elif kind == "turn_status":
            turns.append(row)
            meters.append(row)
        elif kind == "compact":
            explicit_compactions += 1
            if row.get("usage"):
                meters.append(row["usage"])

    def total(key):
        reported = {"input_tokens": "input_reported", "output_tokens": "output_reported",
                    "cached_input_tokens": "cache_reported"}
        values = [t.get(key) if t.get(reported.get(key), True) else None for t in meters]
        return sum(values) if values and None not in values else None

    tokens = usage(total("input_tokens"), total("cached_input_tokens"),
                   total("output_tokens"), total("reasoning_tokens"),
                   total("cost_usd"), total("cache_write_tokens"))
    active_compactions = total("compaction_count")
    compactions = explicit_compactions + active_compactions if active_compactions is not None else None
    # Older eirene sessions synthesize a separate assistant row per tool.
    # They do not identify provider response boundaries.
    summary = dict(runtime="eirene", seconds=sum(t.get("seconds", 0) for t in turns), user_turns=len(users),
                   assistant_rows=assistant_rows, request_count=total("request_count"),
                   tool_call_count=total("tool_call_count"), retries=total("retry_count"),
                   compactions=compactions, transcript_compactions=explicit_compactions,
                   last_input=turns[-1].get("context_tokens") if turns else None,
                   unmatched_calls=len(args), unmatched_results=unmatched_results,
                   turn_outcomes=[t["status"] if t.get("status") in OUTCOMES else "other" for t in turns],
                   tokens=tokens)
    return Trace(users[0] if users else "", calls, summary, [])


def opencode(prefix, path=DATABASE):
    # Keep SQLite WAL handling enabled. immutable=1 can miss committed WAL rows.
    with closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA query_only=ON")
        db.execute("BEGIN")
        session = unique(db.execute(
            "SELECT * FROM session_v2 WHERE substr(id,1,length(?))=? LIMIT 2",
            (safe_prefix(prefix), prefix)).fetchall())
        sid = (session["id"],)
        messages = db.execute(
            "SELECT id,type,data FROM session_message WHERE session_id=? ORDER BY seq", sid)
        steps = []
        index = {}
        users = []
        for row in messages:
            data = json.loads(row["data"])
            if row["type"] == "user":
                users.append(data["text"])
            if row["type"] != "assistant":
                continue
            tokens = data["tokens"]
            read, write = tokens["cache"]["read"], tokens["cache"]["write"]
            stats = usage(tokens["input"] + read + write, read, tokens["output"],
                          tokens["reasoning"], data["cost"], write)
            index[row["id"]] = len(steps) + 1
            times = data["time"]
            finish = data.get("finish")
            steps.append(dict(step=len(steps) + 1, tokens=stats, finish=finish if finish in FINISHES else "other",
                              elapsed_ms=times.get("completed", times["created"]) - times["created"],
                              first_token_ms=times["firstToken"] - times["created"] if "firstToken" in times else None))
        calls = []
        parts = db.execute("""
            SELECT p.message_id, p.data FROM session_message m
            JOIN session_part p ON m.session_id=p.session_id AND m.id=p.message_id
            WHERE m.session_id=? AND p.type='tool' ORDER BY m.seq,p.ordinal
        """, sid)
        for row in parts:
            data = json.loads(row["data"])
            state = data["state"]
            content = state.get("content", [])
            text = "\n".join(p.get("text", "") for p in content if p["type"] == "text")
            images = sum(p["type"] == "image" or p["type"] == "file" and
                         p.get("mediaType", p.get("mime", "")).startswith("image/")
                         for p in content)
            times = data["time"]
            duration = (times.get("completed", times["created"]) -
                        times.get("ran", times["created"])) / 1000
            meta = state.get("metadata", {})
            code = meta.get("exit")
            calls.append(Call(data["name"], state["input"], text, state["status"] != "completed",
                              duration, index[row["message_id"]], images,
                              code if type(code) is int else None, bool(meta.get("signal"))))

    def total(key):
        return sum(s["tokens"][key] for s in steps)

    cache = session["tokens_cache_read"]
    writes = session["tokens_cache_write"]
    reported = usage(session["tokens_input"] + cache + writes, cache, session["tokens_output"],
                     session["tokens_reasoning"], session["cost"], writes)
    main = usage(total("input"), total("cached_input"), total("output"), total("reasoning"),
                 total("recorded_cost_usd"), total("cache_write"))
    active = [s["tokens"]["input"] for s in steps]
    sizes = Counter(c.step for c in calls)
    version = session["version"] or ""
    summary = dict(runtime="opencode", version=version if re.fullmatch(r"\d+\.\d+\.\d+", version) else None,
                   seconds=(session["time_idle"] - session["time_created"]) / 1000,
                   user_turns=len(users), assistant_rows=len(steps),
                   tools_per_step=Counter(sizes.get(s["step"], 0) for s in steps),
                   peak_step_input=max(active, default=0),
                   decreases=sum(a > b for a, b in zip(active, active[1:])),
                   tokens=reported, step_tokens=main)
    return Trace(users[0] if users else "", calls, summary, steps)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--eirene", nargs="+", default=[], metavar="ID")
    parser.add_argument("--opencode", metavar="ID")
    parser.add_argument("--session-root", type=Path, default=SESSIONS)
    parser.add_argument("--database", type=Path, default=DATABASE)
    parser.add_argument("--focus", help="Compare numbered reads of this basename before the first edit")
    parser.add_argument("--timeline", action="store_true", help="Include every tool and OpenCode step")
    options = parser.parse_args()
    traces = [eirene(prefix, options.session_root) for prefix in options.eirene]
    if options.opencode:
        traces.append(opencode(options.opencode, options.database))
    if not traces:
        parser.error("Pass --eirene or --opencode")
    output = []
    reference = None
    for trace in traces:
        record, initial = trace.analyze(options.focus, options.timeline)
        if reference is None:
            reference = initial
        else:
            record["same_prompt_trimmed"] = trace.prompt.strip() == traces[0].prompt.strip()
            record["same_prompt_exact"] = trace.prompt == traces[0].prompt
            if options.focus:
                record["same_pre_edit_lines"] = initial == reference and bool(initial)
        output.append(record)
    print(json.dumps(output, indent=2))


if __name__ == "__main__":
    main()
