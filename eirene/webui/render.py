"""What the browser shows for a conversation: saved messages and live events as plain data.

The same summary logic serves both, so a tool line reads the same while it happens and when
the session is opened again later.
"""

from __future__ import annotations

import re
from typing import Any

from ..core import agent as agent_mod
from ..core import user_shell

# Polling tools only refresh an earlier line; they never get one of their own.
HIDDEN_TOOLS = frozenset({"poll_process", "read_output"})
PLAN_TOOLS = frozenset({"plan", "plan_update", "plan_set_status", "plan_clear"})
SHELL_TOOLS = frozenset({"run_command", "start_process", "poll_process", "Bash", "BashOutput"})
EDIT_TOOLS = frozenset({"write_file", "edit_file", "edit_files"})
OUTPUT_LIMIT = 6000

VERBS = {
    "read_file": "Read", "read_attachment": "Read", "read_image": "View", "list_dir": "List",
    "glob": "Find", "search_text": "Search", "file_search": "Search", "find_symbol": "Symbol",
    "find_references": "References", "project_info": "Inspect", "list_processes": "Processes",
    "web_search": "Web search", "web_fetch": "Fetch", "load_skill": "Skill", "remember": "Remember", "symbol_info": "Symbol",
    "language_diagnostics": "Diagnostics", "browser_inspect": "Inspect", "browser_interact": "Browse",
    "browser_screenshot": "Screenshot", "http_request": "Request", "stop_process": "Stop",
    "delegate_tasks": "Delegate", "request_full_access": "Access", "ask_user": "Ask",
    "write_file": "Write", "edit_file": "Edit", "edit_files": "Edit",
    "run_command": "Run", "start_process": "Run", "load_plugin_resource": "Resource",
}


def verb(name: str) -> str:
    if name.startswith("mcp__"):
        parts = name.split("__")
        return f"{parts[1]} · {parts[-1]}" if len(parts) >= 3 else name
    return VERBS.get(name, name)


def diff_stats(diff: str) -> tuple[int, int]:
    """Lines added and removed in a unified diff."""
    added = removed = 0
    for line in (diff or "").splitlines():
        if line.startswith("+") and not line.startswith("+++"):
            added += 1
        elif line.startswith("-") and not line.startswith("---"):
            removed += 1
    return added, removed


_PYTEST_TAIL = re.compile(r"\s+in\s+[\d.]+s(?:\s+\([\d:]+\))?$")
_PROCESS = re.compile(r"^([\w-]+): exited (-?\d+|None); (\w+)[^\n]*(?:\n|$)")
_PENDING = re.compile(r"^Still running as managed process ([\w-]+)")


def process_result(result: str):
    """A finished managed process's report as (id, exit code, state, output), or None."""
    found = _PROCESS.match(result or "")
    if not found:
        return None
    body = result[found.end():]
    body = body.split("\nCommand: ", 1)[0]
    body = "\n".join(line for line in body.splitlines()
                     if not line.startswith(("[output artifact", "Working directory:", "Command: ")))
    if body.strip() == "(no new output)":
        body = ""
    code = None if found.group(2) == "None" else int(found.group(2))
    return found.group(1), code, found.group(3), body.strip("\n")


def pending_process(result: str) -> str:
    """The id of a command that was handed to the background, or an empty string."""
    found = _PENDING.match(result or "")
    return found.group(1) if found else ""


_SUCCEEDED = re.compile(r"^[\w-]+: exited 0; succeeded")


def process_failed(result: str) -> bool:
    """Whether a finished process report describes a failure."""
    return not _SUCCEEDED.match(result or "")


def _last_line(text: str) -> str:
    for line in reversed((text or "").splitlines()):
        cleaned = line.strip().strip("=-_ ").strip()
        if cleaned:
            return _PYTEST_TAIL.sub("", cleaned)
    return ""


def _short(text: str, limit: int = 90) -> str:
    text = " ".join((text or "").split())
    return text if len(text) <= limit else text[:limit - 1] + "…"


def summary(name: str, result: str, is_error: bool, diff: str = "") -> str:
    """The short detail after a tool's name and target, such as "214 lines" or "1 failed, 41 passed"."""
    result = result or ""
    if name in EDIT_TOOLS:
        added, removed = diff_stats(diff)
        if added or removed:
            return f"+{added} −{removed}"
        return _short(result.splitlines()[0]) if is_error and result else ""
    proc = process_result(result) if name in SHELL_TOOLS else None
    if proc:
        _, code, state, out = proc
        tail = _last_line(out)
        if state == "succeeded":
            return _short(tail) or "no output"
        if state == "timed_out":
            return "timed out" + (f" · {_short(tail, 60)}" if tail else "")
        if state == "cancelled":
            return "cancelled"
        return _short(tail) or (f"exit {code}" if code is not None else "failed")
    if name in SHELL_TOOLS and result.startswith("exit "):
        # A failed command: what it printed last says more than its exit code.
        body = result.split("\n", 1)
        return _short(_last_line(body[1]) if len(body) > 1 and _last_line(body[1]) else body[0])
    if is_error:
        first = result.splitlines()[0] if result else "failed"
        return _short(first.replace("blocked: ", "blocked · "))
    if name in ("read_file", "read_attachment"):
        found = re.search(r"\((?:[\d,.]+ \w+, )?([\d,]+) lines?\)", result)
        return f"{found.group(1)} line{'' if found.group(1) == '1' else 's'}" if found else ""
    if name in SHELL_TOOLS:
        if result.startswith("Still running as managed process"):
            return "running in the background"
        if result.startswith(("timed out", "stuck:")):
            return _short(result.splitlines()[0])
        return _short(_last_line(result)) or "no output"
    if name in ("glob", "list_dir"):
        count = len([line for line in result.splitlines() if line.strip() and not line.startswith("(")])
        word = "entries" if name == "list_dir" else "files"
        return f"{count} {word}" if count else "none"
    if name in ("search_text", "file_search", "find_references", "find_symbol"):
        count = len([line for line in result.splitlines() if line.strip() and not line.startswith(("(", "["))])
        return f"{count} matches" if count else "no matches"
    if name == "web_search":
        return _short(result.splitlines()[0]) if result else ""
    return ""


def shown_output(name: str, result: str) -> str:
    """What opening a tool line reveals: a command's own output, not the bookkeeping around it."""
    proc = process_result(result) if name in SHELL_TOOLS else None
    return (proc[3] if proc else (result or ""))[:OUTPUT_LIMIT]


def tool_item(call_id: str, name: str, label: str, *, result: str = "", is_error: bool = False,
              seconds: float = 0.0, diff: str = "", finished: bool = True) -> dict[str, Any]:
    background = bool(name in SHELL_TOOLS and pending_process(result))
    return {"k": "tool", "id": call_id, "name": name, "verb": verb(name), "label": label,
            "detail": summary(name, result, is_error, diff) if finished else "",
            "error": bool(is_error), "seconds": round(float(seconds or 0), 2), "diff": diff or "",
            "output": shown_output(name, result), "done": finished, "running": background,
            "edit": name in EDIT_TOOLS, "shell": name in SHELL_TOOLS}


def items_from_messages(messages: list[dict]) -> list[dict[str, Any]]:
    """The visible conversation for a list of saved messages."""
    items: list[dict[str, Any]] = []
    by_call: dict[str, dict[str, Any]] = {}
    polls: dict[str, str] = {}           # a poll's call id -> the process it asks about
    processes: dict[str, dict[str, Any]] = {}   # process id -> the command's line
    for message in messages:
        role = message.get("role")
        body = str(message.get("content") or "")
        if role == "user":
            record = user_shell.parse_record(body)
            if record is not None:
                items.append({"k": "shell", "command": record.command, "exit": record.exit_code,
                              "output": record.output[:OUTPUT_LIMIT], "seconds": record.seconds})
            elif not message.get("host_generated") and body.strip():
                files = [item.get("name", "") for item in message.get("files") or []]
                if files:
                    body = body.split("\n\nAttached files (use read_attachment", 1)[0]
                items.append({"k": "user", "text": body, "files": files})
        elif role == "assistant":
            hosted = bool(message.get("host_generated"))
            if body.strip() and not hosted:
                items.append({"k": "assistant", "text": body})
            for call in message.get("tool_calls") or []:
                name = str(call.get("name") or "")
                if name == "poll_process":
                    # Includes the polls Eirene makes itself when a background command finishes.
                    polls[str(call.get("id") or "")] = str((call.get("arguments") or {}).get("process_id", ""))
                    continue
                if hosted:
                    continue
                if name in HIDDEN_TOOLS or name in PLAN_TOOLS:
                    continue
                item = tool_item(str(call.get("id") or ""), name, str(call.get("label") or ""),
                                 diff=str(call.get("preview") or ""), finished=False)
                items.append(item)
                by_call[item["id"]] = item
        elif role == "tool":
            call_id = str(message.get("tool_call_id") or "")
            item = by_call.get(call_id)
            failed = bool(message.get("is_error"))
            if call_id in polls:
                # A hidden poll: its final report belongs to the command it asked about.
                process = polls[call_id]
                if not body.startswith(f"{process}: exited ") or process not in processes:
                    continue
                item = processes[process]
                failed = process_failed(body)
            if item is None:
                continue
            name = item["name"]
            item.update(tool_item(item["id"], name, item["label"], result=body, is_error=failed,
                                  seconds=item["seconds"] + float(message.get("seconds") or 0),
                                  diff=item["diff"]))
            started = pending_process(body) if name in SHELL_TOOLS else ""
            if started:
                processes[started] = item
    for item in by_call.values():
        if not item["done"]:
            # A call that never returned: the session ended mid-work.
            item.update(done=True, detail="no result", error=True)
        elif item.get("running"):
            item.update(running=False, detail="left running in the background")
    return items


def encode(event) -> dict[str, Any] | None:
    """One agent event as the browser's message, or None when nothing should be shown."""
    A = agent_mod
    if isinstance(event, A.Answer):
        return {"t": "answer", "text": event.text} if event.text else None
    if isinstance(event, A.Thought):
        return {"t": "thought", "text": event.text} if event.text else None
    if isinstance(event, A.Phase):
        return {"t": "phase", "name": event.name}
    if isinstance(event, (A.ToolStarted, A.ToolPreview, A.ToolFinished)) and event.name in HIDDEN_TOOLS:
        return None
    if isinstance(event, (A.ToolStarted, A.ToolFinished)) and event.name == "poll_process":
        return None
    if isinstance(event, A.ToolPreview):
        return {"t": "tool_preview", "id": event.id, "name": event.name, "verb": verb(event.name),
                "label": event.label, "diff": event.diff}
    if isinstance(event, A.ToolStarted):
        if event.name in PLAN_TOOLS:
            return None
        return {"t": "tool_start", "id": event.id, "name": event.name, "verb": verb(event.name),
                "label": event.label, "kind": event.kind, "shell": event.name in SHELL_TOOLS,
                "edit": event.name in EDIT_TOOLS}
    if isinstance(event, A.ToolOutput):
        return {"t": "tool_output", "id": event.id, "chunk": event.chunk[-2000:]} if event.chunk else None
    if isinstance(event, A.ToolFinished):
        if event.name in PLAN_TOOLS:
            return None
        return {"t": "tool_end", "id": event.id, "name": event.name, "verb": verb(event.name),
                "label": event.label, "error": bool(event.is_error), "seconds": round(event.seconds, 2),
                "output": shown_output(event.name, event.result), "reused": bool(event.reused),
                "_result": event.result or ""}
    if isinstance(event, A.Tokens):
        return {"t": "tokens", "input": event.input_tokens, "output": event.output_tokens}
    if isinstance(event, A.PlanChanged):
        return {"t": "plan", "steps": event.steps, "explanation": event.explanation}
    if isinstance(event, A.Notice):
        return {"t": "notice", "text": event.text, "transient": bool(event.transient)}
    if isinstance(event, A.ContextCompaction):
        return {"t": "compaction", "stage": event.stage}
    if isinstance(event, A.Failed):
        return {"t": "failed", "text": event.text, "kind": event.kind}
    if isinstance(event, A.TurnDone):
        return {"t": "turn_done", "status": event.status, "seconds": round(event.seconds, 2),
                "input": event.usage.input_tokens, "output": event.usage.output_tokens}
    return None
