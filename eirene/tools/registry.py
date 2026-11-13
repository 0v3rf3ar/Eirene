"""Tool schemas and dispatch."""

from __future__ import annotations

import asyncio
import math
import os
import re
import shlex
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

from ..core.errors import SandboxError, ToolError
from . import browser, files, language, shell, processes, native
from ..core import project as project_ops
from ..core import skills as skill_ops
from ..core import plans as plan_ops
from .sandbox import Sandbox

READ = "read"
WRITE = "write"
EXEC = "exec"
ASK = "ask"

CHAT_OPTION = "__chat__"


@dataclass
class Tool:
    """One callable exposed to the model."""

    name: str
    kind: str
    description: str
    schema: dict[str, Any]
    icon: str = ""


TOOLS: list[Tool] = [
    Tool("read_attachment", READ,
         "Read a file attached to the conversation using its attachment_id from the user's message. "
         "Text is returned in bounded byte pages with continuation offsets. Images load for vision. "
         "Other binary files return base64; set encoding to text or base64 to override auto detection.", {
             "type": "object", "properties": {
                 "attachment_id": {"type": "string", "description": "ID of a file attached to this conversation."},
                 "offset": {"type": "integer", "description": "Starting byte offset, default 0."},
                 "limit": {"type": "integer", "description": "Maximum bytes to read, default 4096."},
                 "encoding": {"type": "string", "enum": ["auto", "text", "base64"]},
             }, "required": ["attachment_id"],
         }),
    Tool("load_plugin_resource", READ,
         "Read a supporting file from an enabled installed plugin, with bounded line ranges. "
         "Use for skill rule files, agent profiles, templates and bundled scripts; does not execute files.", {
             "type": "object", "properties": {
                 "plugin": {"type": "string"}, "path": {"type": "string", "description": "File path relative to the installed plugin directory."},
                 "offset": {"type": "integer"}, "limit": {"type": "integer"},
             }, "required": ["plugin", "path"],
         }),
    Tool("delegate_tasks", EXEC,
         "Run isolated specialist tasks on the current provider/model and return their reports. "
         "Use it when the user asks for agents or subagents, or for independent research or "
         "review that can run at once; do the follow-up edits yourself from the reports. "
         "Up to 4 read-only tasks run in parallel; any write task makes the batch sequential. "
         "Fresh contexts receive only the task you provide plus enabled host/plugin guidance. "
         "Profiles use plugin:agent-name; omit agent for general tasks. Child agents cannot delegate.", {
             "type": "object", "properties": {
                 "tasks": {"type": "array", "items": {"type": "object", "properties": {
                     "name": {"type": "string", "description": "Short unique name for this subagent's job, e.g. football-historian."},
                     "prompt": {"type": "string"}, "agent": {"type": "string"},
                     "read_only": {"type": "boolean", "description": "Default true. Set false only for authorized implementation."},
                 }, "required": ["name", "prompt"]}},
             }, "required": ["tasks"],
         }),
    Tool("request_full_access", EXEC,
         "Request user approval for full host filesystem, network and command access "
         "until this response finishes. Sandbox restrictions then return automatically. "
         "Use for authorized system installation or other host actions; OS privileges still apply.", {
             "type": "object", "properties": {"reason": {"type": "string",
                 "description": "Concrete host action and why sandboxed access is insufficient."}},
             "required": ["reason"],
         }),
    Tool("read_file", READ, "Check file size and read bounded text with line numbers; use pattern/context, tail, or offset/limit to focus. Oversized lines support byte_offset continuation.", {
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File path, relative to the sandbox."},
            "offset": {"type": "integer", "description": "First line to read, 0-based."},
            "limit": {"type": "integer", "description": "Max lines to read."},
            "tail": {"type": "boolean", "description": "Read the last limit lines."},
            "pattern": {"type": "string", "description": "Regex to select matching lines (grep-style)."},
            "context": {"type": "integer", "description": "Neighboring lines around matches; default 2."},
            "byte_offset": {"type": "integer", "description": "Continue an oversized physical line at this byte position."},
        },
        "required": ["path"],
    }, ""),
    Tool("read_image", READ,
         "View an image from the sandbox. Use when you support vision and need to inspect pixels.", {
             "type": "object",
             "properties": {
                 "path": {"type": "string", "description": "PNG, JPEG, GIF or WebP path."},
             },
             "required": ["path"],
         }, ""),
    Tool("write_file", WRITE, "Create or fully rewrite a file. Use edit_file for focused changes.", {
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "File path, relative to the sandbox."},
            "content": {"type": "string", "description": "Full file contents."},
        },
        "required": ["path", "content"],
    }, ""),
    Tool("edit_file", WRITE, "Replace exact text in an existing file. Read first; include unique context, without line numbers.", {
        "type": "object",
        "properties": {
            "path": {"type": "string"},
            "old_string": {"type": "string", "description": "Exact text to replace."},
            "new_string": {"type": "string", "description": "Replacement text."},
            "replace_all": {"type": "boolean", "description": "Replace every occurrence."},
        },
        "required": ["path", "old_string", "new_string"],
    }, ""),
    Tool("edit_files", WRITE,
         "Apply several exact-text edits, in one or many files, as a single all-or-nothing change. "
         "Use it when one change touches more than one place. Edits to the same file apply in the "
         "order given, each to the result of the one before. If any edit fails, no file is changed.", {
        "type": "object",
        "properties": {
            "edits": {
                "type": "array",
                "description": "Up to 50 edits, each with path, old_string, new_string and optional replace_all.",
                "items": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "old_string": {"type": "string", "description": "Exact text to replace."},
                        "new_string": {"type": "string", "description": "Replacement text."},
                        "replace_all": {"type": "boolean", "description": "Replace every occurrence."},
                    },
                    "required": ["path", "old_string", "new_string"],
                },
            },
        },
        "required": ["edits"],
    }, ""),
    Tool("list_dir", READ, "List the entries of a directory.", {
        "type": "object",
        "properties": {"path": {"type": "string", "description": "Defaults to the sandbox root."}},
    }, ""),
    Tool("glob", READ, "Find files with native OS commands; stable paths, optional relevance ranking.", {
        "type": "object",
        "properties": {
            "pattern": {"type": "string", "description": "e.g. '**/*.py'"},
            "path": {"type": "string", "description": "Directory to search from."},
        },
        "required": ["pattern"],
    }, ""),
    Tool("run_command", EXEC,
         "Run a bounded, non-interactive shell command. Long commands return a managed process id; poll it instead of restarting.", {
             "type": "object",
             "properties": {
                 "command": {"type": "string", "description": "Quote paths, set timeout, and narrow output using the detected host command profile. Prefer read_file for ranges."},
                 "timeout": {"type": "integer",
                             "description": "Total time limit in seconds, including background work. Defaults adapt to the command; maximum 86400."},
                 "stdin": {"type": "string", "description": "Optional exact input text; stdin closes after sending it."},
                 "powershell": {"type": "boolean",
                                "description": "Use PowerShell instead of cmd on Windows."},
                 "pty": {"type": "boolean",
                         "description": "Run with terminal emulation when a command requires a TTY."},
             },
             "required": ["command"],
         }, ""),
    Tool("ask_user", ASK,
         "Ask the user to choose between options. Use this instead of ending "
         "your turn with a question, so they can answer with one key. "
         "Use only for missing requirements or result choices. Never ask permission to "
         "create/edit files or run commands; call those tools directly for approval.", {
             "type": "object",
             "properties": {
                 "question": {"type": "string",
                              "description": "What you need decided, in one line."},
                 "options": {
                     "type": "array",
                     "items": {"type": "string"},
                     "description": "Two to five short answers to choose from.",
                 },
             },
             "required": ["question", "options"],
    }, ""),
    Tool("start_process", EXEC,
         "Start a long-running process and return a managed process id.", {
             "type": "object", "properties": {
                 "command": {"type": "string"},
                 "pty": {"type": "boolean", "description": "Use terminal emulation."},
                 "auto_stop": {"type": "integer",
                               "description": "Seconds before automatic termination; default: app lifetime."},
             }, "required": ["command"],
         }),
    Tool("poll_process", READ, "Read output and state from a managed process.", {
        "type": "object", "properties": {
            "process_id": {"type": "string"},
            "all_output": {"type": "boolean"},
        }, "required": ["process_id"],
    }),
    Tool("list_processes", READ, "List managed processes and their state.", {
        "type": "object", "properties": {},
    }),
    Tool("stop_process", EXEC, "Stop a managed process and its child processes.", {
        "type": "object", "properties": {
            "process_id": {"type": "string"},
        }, "required": ["process_id"],
    }),
    Tool("project_info", READ,
         "Show detected project languages, manifests, instructions and verification commands.", {
             "type": "object", "properties": {
                 "refresh": {"type": "boolean"},
             },
         }),
    Tool("search_text", READ, "Search project text with a regular expression.", {
        "type": "object", "properties": {
            "pattern": {"type": "string"},
            "path": {"type": "string", "description": "Directory to search from."},
            "glob": {"type": "string", "description": "Optional file glob such as '*.py'."},
            "limit": {"type": "integer", "description": "Maximum matches, up to 500."},
        }, "required": ["pattern"],
    }),
    Tool("find_symbol", READ, "Find definitions of an exact code symbol.", {
        "type": "object", "properties": {
            "name": {"type": "string"}, "path": {"type": "string"},
            "limit": {"type": "integer"},
        }, "required": ["name"],
    }),
    Tool("find_references", READ,
         "Find bounded whole-identifier references across source files.", {
             "type": "object", "properties": {
                 "symbol": {"type": "string"},
                 "path": {"type": "string", "description": "File or directory; default '.'."},
                 "limit": {"type": "integer", "description": "Maximum matches, up to 500."},
             }, "required": ["symbol"],
         }),
    Tool("language_diagnostics", READ,
         "Run the installed parser/compiler's fast syntax diagnostics for one source file.", {
             "type": "object", "properties": {
                 "path": {"type": "string"},
                 "timeout": {"type": "integer"},
             }, "required": ["path"],
         }),
    Tool("browser_inspect", EXEC,
         "Render a URL with headless Chromium and return the post-JavaScript DOM. "
         "Use for frontend inspection, browser-only pages, and web research.", {
             "type": "object", "properties": {
                 "url": {"type": "string"},
                 "timeout": {"type": "integer", "description": "Seconds, default 30."},
             }, "required": ["url"],
         }),
    Tool("browser_interact", EXEC,
         "Batch up to 25 actions in one ephemeral headless Chromium page. Supports "
         "navigate, click, type, wait, evaluate JavaScript, DOM, and visible text.", {
             "type": "object", "properties": {
                 "url": {"type": "string"},
                 "actions": {"type": "array", "maxItems": 25, "items": {
                     "type": "object", "properties": {
                         "action": {"type": "string", "enum": [
                             "navigate", "click", "type", "wait", "evaluate", "dom", "text"]},
                         "url": {"type": "string"}, "selector": {"type": "string"},
                         "text": {"type": "string"}, "expression": {"type": "string"},
                         "milliseconds": {"type": "integer"}},
                     "required": ["action"]}},
                 "timeout": {"type": "integer"},
             }, "required": ["url", "actions"],
         }),
    Tool("web_search", READ,
         "Search the web and return a small set of titles, URLs, and snippets. Use "
         "for current or unfamiliar facts; make one precise query. May include selected "
         "page passages: use them before fetching again, cite URLs, and do not repeat "
         "a failed search immediately.", {
             "type": "object", "properties": {
                 "query": {"type": "string"},
                 "limit": {"type": "integer", "description": "Results, 1-8; default 5."},
             }, "required": ["query"],
         }),
    Tool("web_fetch", READ,
         "Read compact text from one web-search result URL. Fetch only the most "
         "relevant source and cite its URL in the answer.", {
             "type": "object", "properties": {
                 "url": {"type": "string"},
                 "timeout": {"type": "integer", "description": "Seconds, default 20."},
             }, "required": ["url"],
         }),
    Tool("browser_screenshot", WRITE,
         "Render a URL with headless Chromium and save a PNG in the sandbox; call "
         "read_image afterward to visually review it.", {
             "type": "object", "properties": {
                 "url": {"type": "string"}, "path": {"type": "string"},
                 "width": {"type": "integer"}, "height": {"type": "integer"},
                 "timeout": {"type": "integer"},
             }, "required": ["url", "path"],
         }),
    Tool("http_request", EXEC,
         "Send an explicit bounded HTTP request when the user asks to call an endpoint.", {
             "type": "object", "properties": {
                 "method": {"type": "string"}, "url": {"type": "string"},
                 "headers": {"type": "object", "additionalProperties": {"type": "string"}},
                 "body": {"type": "string"}, "timeout": {"type": "integer"},
             }, "required": ["method", "url"],
         }),
    Tool("load_skill", READ,
         "Load one relevant Markdown skill by its catalogue name.", {
             "type": "object", "properties": {"name": {"type": "string"}},
             "required": ["name"],
         }),
    Tool("plan_show", READ, "Show the durable plan for this session.", {
        "type": "object", "properties": {},
    }),
    Tool("plan_update", READ, "Create or replace the durable session plan metadata.", {
        "type": "object", "properties": {
            "objective": {"type": "string"},
            "steps": {"type": "array", "items": {"type": "object", "properties": {
                "text": {"type": "string"},
                "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "blocked"]},
                "verification": {"type": "string"}}, "required": ["text"]}},
            "notes": {"type": "string"},
        }, "required": ["objective", "steps"],
    }),
    Tool("plan_set_status", READ, "Update one durable session plan step's status.", {
        "type": "object", "properties": {
            "index": {"type": "integer"},
            "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "blocked"]},
        }, "required": ["index", "status"],
    }),
    Tool("plan_clear", READ, "Clear the durable session plan metadata.", {
        "type": "object", "properties": {},
    }),

]

BY_NAME = {tool.name: tool for tool in TOOLS}

for _name in ("run_command", "start_process"):
    BY_NAME[_name].schema["properties"].update({
        "read_paths": {"type": "array", "items": {"type": "string"},
                       "description": "Existing external paths to mount read-only; requires approval."},
        "write_paths": {"type": "array", "items": {"type": "string"},
                        "description": "Existing external directories/files to mount writable; requires approval."},
        "network_access": {"type": "boolean", "description": "Request network access for this command; requires approval."},
    })

_output_tool = Tool("read_output", READ, "Read a small page of saved output. Offsets and limits are bytes; follow next_offset by passing offset.", {
    "type": "object", "properties": {"artifact_id": {"type": "string"},
    "offset": {"type": "integer"}, "limit": {"type": "integer"}}, "required": ["artifact_id"]})
TOOLS.append(_output_tool)
BY_NAME[_output_tool.name] = _output_tool


BY_NAME["start_process"].schema["properties"]["powershell"] = {
    "type": "boolean", "description": "Use PowerShell instead of cmd on Windows."}


for _name in ("run_command", "start_process"):
    BY_NAME[_name].schema["properties"].update({
        "cwd": {"type": "string", "description": "Working directory inside permitted paths; defaults to workspace."},
        "shell": {"type": "string", "enum": ["auto", "bash", "sh", "powershell", "cmd"], "description": "Host shell; auto selects the detected default."},
    })
BY_NAME["run_command"].schema["properties"]["execution"] = {"type": "string", "enum": ["auto", "background"]}
BY_NAME["poll_process"].schema["properties"]["wait"] = {"type": "boolean", "description": "Wait asynchronously for completion when no independent work remains; interruptible."}
BY_NAME["search_text"].schema["properties"].update({
    "literal": {"type": "boolean", "description": "Search exact text instead of a regex; preferred first."},
    "case_sensitive": {"type": "boolean", "description": "Defaults to true."},
    "whole_word": {"type": "boolean"},
    "patterns": {"type": "array", "items": {"type": "string"}},
    "output": {"type": "string", "enum": ["content", "files", "count"]},
    "context": {"type": "integer", "description": "Surrounding lines, up to 20."},
    "exclude": {"type": "array", "items": {"type": "string"}},
})
for _name in ("glob", "search_text"):
    BY_NAME[_name].schema["properties"].update({
        "hidden": {"type": "boolean", "description": "Include hidden paths; default false."},
        "ignored": {"type": "boolean", "description": "Include generated/ignored files; default false."},
    })
BY_NAME["glob"].schema["properties"]["query"] = {"type": "string", "description": "Rank paths by exact path, basename, component, then substring."}


def specs(include_exec: bool = True) -> list[dict[str, Any]]:
    """Schemas in provider-neutral form."""
    return [{"name": t.name, "description": t.description, "parameters": t.schema}
            for t in TOOLS if include_exec or t.kind != EXEC]


# Coarse capability groups used to limit scheduled runs. Anything not named
# here only reads (files, plans, skills, process output, attachments).
TOOL_GROUP = {
    "write_file": "edit", "edit_file": "edit", "edit_files": "edit", "browser_screenshot": "web",
    "run_command": "commands", "start_process": "commands", "stop_process": "commands",
    "request_full_access": "commands",
    "web_search": "web", "web_fetch": "web", "http_request": "web",
    "browser_inspect": "web", "browser_interact": "web",
    "delegate_tasks": "agents",
}


def group_of(name: str) -> str:
    """Capability group of a built-in tool; other tools (MCP) belong to "mcp"."""
    if name in TOOL_GROUP:
        return TOOL_GROUP[name]
    return "read" if name in BY_NAME else "mcp"


def harmless(name: str, args: dict[str, Any]) -> bool:
    """True when a call cannot change anything."""
    if name == "ask_user":
        return True
    if name == "web_search":
        # A search only reads public results; it never needs a confirmation.
        return True
    if name == "web_fetch":
        # Read-only, but manual mode still discloses a URL leaving the machine.
        return False
    if name == "run_command":
        return shell.is_safe(str(args.get("command", "")))
    return kind_of(name) == READ


def may_change_files(name: str, args: dict[str, Any]) -> bool:
    """True when a command tool could create, change, move or delete files."""
    if name not in {"run_command", "start_process"}:
        return False
    from .file_changes import changes_files
    return changes_files(str(args.get("command", "")))


def kind_of(name: str) -> str:
    tool = BY_NAME.get(name)
    return tool.kind if tool else EXEC


def validate_arguments(name: str, arguments: dict) -> None:
    """Reject malformed model calls before previews, permissions or execution."""
    tool = BY_NAME.get(name)
    if tool is None:
        raise ToolError(f"unknown tool '{name}'")
    if not isinstance(arguments, dict):
        raise ToolError("arguments must be an object")
    for key in tool.schema.get("required", []):
        if key not in arguments:
            raise ToolError(f"{name}: {key} is required")
    types = {"string": str, "integer": int, "number": (int, float),
             "boolean": bool, "array": list, "object": dict}
    for key, value in arguments.items():
        schema = tool.schema.get("properties", {}).get(key, {})
        expected = schema.get("type")
        if expected in types and (not isinstance(value, types[expected]) or
                                  (expected in {"integer", "number"} and isinstance(value, bool))):
            raise ToolError(f"{name}: {key} must be {expected}")
        if expected in {"integer", "number"} and not math.isfinite(value):
            raise ToolError(f"{name}: {key} must be finite")
        item_type = schema.get("items", {}).get("type")
        if expected == "array" and item_type in types and any(not isinstance(item, types[item_type]) for item in value):
            raise ToolError(f"{name}: {key} must contain {item_type} values")


def describe(name: str, args: dict[str, Any], box: Sandbox) -> str:
    """One-line human summary of a call."""
    if name == "run_command":
        return str(args.get("command", "")).strip() or "(empty)"
    if name == "request_full_access":
        return str(args.get("reason", "")).strip() or "temporary full access"
    if name == "web_search":
        return str(args.get("query", "")).strip() or "(empty search)"
    if name in {"web_fetch", "browser_inspect", "browser_interact"}:
        return str(args.get("url", "")).strip() or "(empty URL)"
    if name == "browser_screenshot":
        url = str(args.get("url", "")).strip() or "(empty URL)"
        path = str(args.get("path", "")).strip() or "(no path)"
        return f"{url} → {path}"
    if name == "http_request":
        method = str(args.get("method", "GET")).strip().upper() or "GET"
        url = str(args.get("url", "")).strip() or "(empty URL)"
        return f"{method} {url}"
    if name == "edit_files":
        shown = []
        for item in args.get("edits") or []:
            raw = item.get("path") if isinstance(item, dict) else None
            if not raw:
                continue
            try:
                label = box.relative(box.resolve(str(raw)))
            except SandboxError:
                label = str(raw)
            if label not in shown:
                shown.append(label)
        if not shown:
            return name
        return ", ".join(shown[:3]) + (f" +{len(shown) - 3} more" if len(shown) > 3 else "")
    path = str(args.get("path", "") or args.get("pattern", ""))
    if name == "glob":
        where = args.get("path") or "."
        return f"{args.get('pattern', '')} in {where}"
    if not path:
        return name
    try:
        return box.relative(box.resolve(path))
    except SandboxError:
        return path


async def execute(name: str, args: dict[str, Any], box: Sandbox, *,
                  timeout: float | None = None, max_bytes: int = 200_000,
                  on_output: Callable[[str], None] | None = None,
                  isolation: str = "none", isolate_network: bool = False,
                  plan_scope: str | None = None, read_only: bool = False,
                  search_service=None, call_id="", config=None,
                  file_attachments: dict[str, dict] | None = None,
                  expected_file: files.FileVersion | None = None) -> str:
    """Run a tool call and return its text result."""
    if name not in BY_NAME:
        raise ToolError(f"unknown tool '{name}'")
    if not isinstance(args, dict):
        raise ToolError("arguments must be an object")

    if name == "read_attachment":
        from ..core.attachments import read_attachment
        attachment_id = _text(args, "attachment_id")
        item = (file_attachments or {}).get(attachment_id)
        if item is None:
            raise ToolError("attachment is not available in this conversation")
        return read_attachment(item, int(args.get("offset", 0)), int(args.get("limit", 4096)),
                               encoding=str(args.get("encoding", "auto")), max_chars=max_bytes)

    if name == "ask_user":
        return str(args.get("question", "")).strip() or "a question"
    if name == "request_full_access":
        _text(args, "reason")
        if not box.full_access:
            raise ToolError("full access has not been approved")
        return "Full host access approved until this response finishes. Continue the authorized task; OS privileges still apply."
    if name == "read_output":
        from ..core import artifacts
        try:
            return artifacts.read_page(_text(args, "artifact_id"), int(args.get("offset", 0)),
                                       int(args.get("limit", 4096)), max_chars=max_bytes)
        except (ValueError, OSError) as exc:
            raise ToolError(f"cannot read output: {exc}") from exc

    if name in {"run_command", "start_process"}:
        command = _text(args, "command").strip()
        cwd = box.resolve(str(args.get("cwd") or "."), write=True)
        if not cwd.is_dir():
            raise ToolError("cwd must be an existing directory")
        options = dict(owner=plan_scope or "", call_id=call_id, sandbox_root=box.root, powershell=bool(args.get("powershell")),
            shell_name=str(args.get("shell") or "auto"), pty=bool(args.get("pty")),
            isolation=isolation, isolate_network=isolate_network and not args.get("network_access", False),
            read_paths=[*args.get("read_paths", []), *skill_mounts(command)],
            write_paths=args.get("write_paths", []))
        if name == "start_process":
            return await processes.start(command, cwd,
                auto_stop=float(_number(args.get("auto_stop"), 0) or 0), **options)
        execution = str(args.get("execution") or "auto")
        if execution not in {"auto", "background"}:
            raise ToolError("execution must be auto or background")
        result = await shell.run(command, cwd,
            timeout=_number(args.get("timeout"), None), max_bytes=max_bytes,
            on_output=on_output, input_text=args.get("stdin"), yield_after=1,
            # A skill's script is usually a quick step in its instructions; give it the
            # short wait so its result comes back instead of "still running".
            wait_when_new=bool(skill_mounts(command)),
            execution=execution, read_only=read_only, default_timeout=timeout, **options)
        if result.refused or (not result.ok and not result.process_id):
            raise ToolError(result.summary())
        return result.summary()
    if name == "poll_process":
        return await processes.poll(_text(args, "process_id"),
                                    all_output=bool(args.get("all_output")), wait=bool(args.get("wait")))
    if name == "list_processes":
        return processes.listing()
    if name == "stop_process":
        return await processes.stop(_text(args, "process_id"))
    if name == "project_info":
        profile = project_ops.discover(box.root, refresh=bool(args.get("refresh")))
        token = native.POLICY.set(dict(isolation=isolation, isolate_network=True, read_only=isolation != "none"))
        try:
            paths, partial, note = await native.inventory(box)
        finally:
            native.POLICY.reset(token)
        from collections import Counter
        counts = Counter(project_ops.EXTENSIONS[p.suffix.lower()] for p in paths if p.suffix.lower() in project_ops.EXTENSIONS)
        profile.languages = [lang for lang, _ in counts.most_common(6)]
        profile.file_count = len(paths)
        return profile.prompt_block() + ("\nPartial inventory; narrow discovery." if partial else "") + ("\n"+note if note else "")
    if name in {"read_file", "list_dir", "glob", "search_text", "find_symbol", "find_references"}:
        token = native.POLICY.set(dict(isolation=isolation, isolate_network=True, read_only=isolation != "none"))
        try:
            if name == "read_file":
                path = _text(args, "path")
                scoped = project_ops.scoped_instructions(box.root, box.resolve(path))
                body = await native.read_file(box, path,
                    int(_number(args.get("offset"), 0) or 0), int(_number(args.get("limit"), 0) or 0),
                    max_chars=max(0, min(24000, max_bytes) - len(scoped) - 2),
                    tail=bool(args.get("tail")), pattern=str(args.get("pattern") or ""),
                    context=int(_number(args.get("context"), 2)), byte_offset=args.get("byte_offset"))
                return body + ("\n\n" + scoped if scoped else "")
            if name == "list_dir":
                return await native.list_dir(box, str(args.get("path") or "."))
            if name == "glob":
                return await native.glob_files(box, _text(args, "pattern"), str(args.get("path") or "."),
                    hidden=bool(args.get("hidden")), ignored=bool(args.get("ignored")), query=str(args.get("query") or ""))
            path = str(args.get("path") or ".")
            limit = int(_number(args.get("limit"), 100) or 100)
            if name == "find_references":
                return await native.references(box, _text(args,"symbol"), path, limit=limit)
            if name == "find_symbol":
                return await native.find_symbol(box, _text(args, "name"), path, limit)
            options = {key: args[key] for key in ("literal", "case_sensitive", "whole_word", "patterns", "output", "context", "hidden", "ignored", "exclude") if key in args}
            return await native.search_text(box, _text(args, "pattern"), path,
                str(args.get("glob") or ""), limit, **options)
        finally:
            native.POLICY.reset(token)
    if name == "language_diagnostics":
        return await language.diagnostics(
            box, _text(args, "path"),
            float(_number(args.get("timeout"), 30) or 30),
            isolation=isolation, isolate_network=isolate_network,
            read_only=read_only)
    if name == "browser_inspect":
        if isolate_network:
            raise ToolError("browser access is disabled by isolate_network")
        return await browser.inspect(_text(args, "url"),
                                     timeout=float(_number(args.get("timeout"), 30) or 30))
    if name == "browser_interact":
        if isolate_network:
            raise ToolError("browser access is disabled by isolate_network")
        actions = args.get("actions")
        if not isinstance(actions, list):
            raise ToolError("actions must be an array")
        return await browser.interact(
            _text(args, "url"), actions,
            timeout=float(_number(args.get("timeout"), 30) or 30))
    if name == "web_search":
        if isolate_network:
            raise ToolError("web search is disabled by isolate_network")
        search = search_service.search if search_service is not None else browser.search
        return await search(
            _text(args, "query"), limit=int(_number(args.get("limit"), 5) or 5))
    if name == "web_fetch":
        if isolate_network:
            raise ToolError("web access is disabled by isolate_network")
        fetch = search_service.fetch if search_service is not None else browser.fetch_text
        return await fetch(
            _text(args, "url"),
            timeout=float(_number(args.get("timeout"), 20) or 20))
    if name == "browser_screenshot":
        if isolate_network:
            raise ToolError("browser access is disabled by isolate_network")
        return await browser.screenshot(
            box, _text(args, "url"), _text(args, "path"),
            width=int(_number(args.get("width"), 1440) or 1440),
            height=int(_number(args.get("height"), 900) or 900),
            timeout=float(_number(args.get("timeout"), 30) or 30))
    if name == "http_request":
        if isolate_network:
            raise ToolError("HTTP access is disabled by isolate_network")
        raw_headers = args.get("headers") or {}
        if not isinstance(raw_headers, dict):
            raise ToolError("headers must be an object")
        return await browser.request(
            _text(args, "method"), _text(args, "url"), headers=raw_headers,
            body=str(args.get("body") or ""),
            timeout=float(_number(args.get("timeout"), 30) or 30))
    if name == "load_plugin_resource":
        from ..core.config import Config
        from ..core.plugin_resources import read_resource
        return await read_resource(_text(args, "plugin"), _text(args, "path"), config or Config.load(),
            offset=max(0, int(args.get("offset", 0))), limit=max(1, min(int(args.get("limit", 100)), 500)),
            max_chars=min(max_bytes, 24000))
    if name == "load_skill":
        wanted = _text(args, "name")
        skill = skill_ops.find(skill_ops.discover(), wanted)
        if skill is None:
            raise ToolError(f"no skill '{wanted}'")
        body = skill_ops.load(skill)
        return (f"# Skill: {skill.title}\nSkill directory: {skill.path.parent}\n"
                f"{skill_ops.supporting_files(skill)}{body}" if body else "skill is empty")
    if name == "plan_show":
        return plan_ops.load(box.root, plan_scope).render()
    if name == "plan_update":
        raw_steps = args.get("steps")
        if not isinstance(raw_steps, list):
            raise ToolError("steps must be an array")
        return plan_ops.update(box.root, str(args.get("objective") or ""), raw_steps,
                               str(args.get("notes") or ""), plan_scope)
    if name == "plan_set_status":
        return plan_ops.set_status(box.root, int(_number(args.get("index"), 0) or 0),
                                   _text(args, "status"), plan_scope)
    if name == "plan_clear":
        return plan_ops.clear(box.root, plan_scope)

    return _run_file_tool(name, args, box, max_chars=min(24000, max_bytes), expected_file=expected_file)


def _run_file_tool(name: str, args: dict[str, Any], box: Sandbox, *, max_chars: int = 24000,
                   expected_file: files.FileVersion | None = None) -> str:
    if name == "read_file":
        scoped = project_ops.scoped_instructions(box.root, box.resolve(_text(args, "path")))
        allowance = max(0, max_chars - len(scoped) - (2 if scoped else 0))
        body = files.read_file(box, _text(args, "path"),
                               int(_number(args.get("offset"), 0) or 0),
                               int(_number(args.get("limit"), 0) or 0),
                               max_chars=allowance, tail=bool(args.get("tail")),
                               pattern=str(args.get("pattern") or ""),
                               context=int(_number(args.get("context"), 2)),
                               byte_offset=args.get("byte_offset"))
        return body + ("\n\n" + scoped if scoped else "")
    if name == "read_image":
        from ..core.attachments import prepare_image
        prepare_image(box, _text(args, "path"))
        return f"loaded {box.relative(box.resolve(_text(args, 'path')))} for vision"
    if name == "write_file":
        content = args.get("content")
        if content is None:
            raise ToolError("content is required")
        return files.write_file(box, _text(args, "path"), str(content), expected=expected_file)
    if name == "edit_file":
        if not isinstance(args.get("old_string"), str) or not isinstance(args.get("new_string"), str):
            raise ToolError("old_string and new_string must be strings; use an empty new_string to delete text")
        return files.edit_file(box, _text(args, "path"), str(args.get("old_string", "")),
                               str(args.get("new_string", "")),
                               args.get("replace_all", False), expected=expected_file)
    if name == "edit_files":
        return files.edit_files(box, args.get("edits"),
                                expected=expected_file if isinstance(expected_file, dict) else None)
    if name == "list_dir":
        return files.list_dir(box, str(args.get("path") or "."))
    if name == "glob":
        return files.glob_files(box, _text(args, "pattern"), str(args.get("path") or "."))
    raise ToolError(f"unknown tool '{name}'")


def _text(args: dict[str, Any], key: str) -> str:
    value = args.get(key)
    if value is None or str(value).strip() == "":
        raise ToolError(f"{key} is required")
    return str(value)


def _number(value: Any, fallback: float | None) -> float | None:
    try:
        if value is None:
            return fallback
        return float(value)
    except (TypeError, ValueError):
        return fallback


def skill_mounts(command: str) -> list[str]:
    """Read-only roots a command refers to, so a skill's scripts can run in the sandbox."""
    from ..core import paths
    text = command.casefold() if os.name == "nt" else command
    found = []
    for root in paths.readable_roots():
        forms = {str(root), root.as_posix()}
        try:
            # What people and models also write for the same folder.
            relative = root.relative_to(Path.home()).as_posix()
            forms |= {f"~/{relative}", f"$HOME/{relative}", f"${{HOME}}/{relative}"}
        except ValueError:
            pass
        if any((form.casefold() if os.name == "nt" else form) in text for form in forms):
            found.append(str(root))
    return found


def touched_path(name: str, args: dict[str, Any]) -> str | None:
    """Path a call would modify, if any."""
    if name in ("write_file", "edit_file", "browser_screenshot"):
        value = args.get("path")
        return str(value) if value else None
    return None


def batch_paths(args: dict[str, Any]) -> list[str]:
    """Every distinct path an edit_files call names, in order."""
    found: list[str] = []
    for item in args.get("edits") or []:
        value = item.get("path") if isinstance(item, dict) else None
        if value and str(value) not in found:
            found.append(str(value))
    return found


def escape_paths(name: str, args: dict[str, Any]) -> list[str]:
    """Paths a call needs outside the root, mirroring sandbox_escape."""
    if name in ("run_command", "start_process"):
        return [str(p) for key in ("read_paths", "write_paths") for p in args.get(key, [])]
    if name == "edit_files":
        return batch_paths(args)
    value = args.get("path")
    return [str(value)] if value else []


def prepare_change(name: str, args: dict[str, Any], box: Sandbox) -> tuple[str, Any]:
    """Render the preview from the exact version execution must validate."""
    if name == "edit_files":
        versions: dict = {}
        for raw in batch_paths(args):
            try:
                version = files.file_version(box, raw)
            except OSError as exc:
                raise files._edit_error(raw, exc) from exc
            versions[version.path] = version
        return files.edit_files_preview(box, args.get("edits"), expected=versions), versions
    path = _text(args, "path")
    try:
        version = files.file_version(box, path)
    except OSError as exc:
        raise files._edit_error(path, exc) from exc
    if name == "write_file":
        body = files.diff_preview(box, path, args["content"], version=version)
    else:
        body = files.edit_preview(box, path, args["old_string"], args["new_string"],
                                  args.get("replace_all", False), version=version)
    return body, version


def preview(name: str, args: dict[str, Any], box: Sandbox) -> str:
    """Diff or command preview for approval."""
    if name == "write_file":
        try:
            return files.diff_preview(box, str(args.get("path", "")),
                                      str(args.get("content", "")))
        except Exception:
            return ""
    if name == "edit_file":
        try:
            return files.edit_preview(box, str(args.get("path", "")),
                                      str(args.get("old_string", "")),
                                      str(args.get("new_string", "")),
                                      args.get("replace_all", False))
        except Exception:  # noqa: BLE001
            return ""
    if name == "edit_files":
        try:
            return files.edit_files_preview(box, args.get("edits"))
        except Exception:  # noqa: BLE001
            return ""
    if name == "run_command":
        return str(args.get("command", ""))
    return ""


def sandbox_escape(name: str, args: dict[str, Any], box: Sandbox, *, isolated: bool = False) -> str:
    """Reason a call leaves the sandbox, or empty.

    isolated: commands run under kernel isolation, which contains whatever a
    command expands to; only paths it names outside the workspace ask first.
    """
    if name == "load_plugin_resource":
        # This reader validates against the enabled bundle root, not the
        # workspace root. It cannot widen general file access.
        return ""
    if name in ("run_command", "start_process"):
        for key in ("read_paths", "write_paths"):
            if not isinstance(args.get(key, []), list) or any(not isinstance(p, str) for p in args.get(key, [])):
                raise ToolError(f"{key} must be an array of paths")
        requests = []
        if args.get("read_paths"):
            requests.append("read mounts: " + ", ".join(args["read_paths"]))
        if args.get("write_paths"):
            requests.append("write mounts: " + ", ".join(args["write_paths"]))
        if args.get("network_access"):
            requests.append("network access")
        if requests:
            return "requesting " + "; ".join(requests)
    if name == "edit_files":
        for value in batch_paths(args):
            if not box.contains(value, write=True):
                return f"{value} is outside {box.root}"
    for key in ("path", "cwd"):
        value = args.get(key)
        reading = key == "path" and kind_of(name) == READ
        if value and not box.contains(str(value), write=not reading):
            return f"{value} is outside {box.root}"
    if name in ("run_command", "start_process"):
        return _command_escape(str(args.get("command", "")), box, isolated=isolated)
    return ""


DANGEROUS = (":(){", "mkfs", "dd if=", "> /dev/sd",
             "shutdown", "reboot", "format c:", "del /f /s /q c:\\")
# rm -rf on the filesystem root itself, not on any absolute path such as the workspace's.
ROOT_WIPE = re.compile(r"\brm\s+-(?:rf|fr)\s+/(?=\s|\*|$)")
# A cmd or Windows program switch such as /s, /q or /MIR, which Windows tools take where
# POSIX tools take -s; "rmdir /s /q build" changes only the workspace.
WINDOWS_SWITCH = re.compile(r"/[^/\\]{1,15}")

HARMLESS_DEVICES = frozenset({"/dev/null", "/dev/stdout", "/dev/stderr", "/dev/stdin",
                              "/dev/tty"})

MUTATING = {"rm","rmdir", "mv", "cp", "chmod", "chown", "chgrp", "ln", "dd", "tee",
            "truncate", "install", "mkdir", "touch", "shred", "sed", "systemctl",
            "launchctl", "schtasks", "apt", "apt-get", "dnf", "yum", "pacman",
            "brew", "npm", "pip", "pip3", "cargo", "go", "make", "git"}


SHELL_NAMES = frozenset({"sh", "bash", "zsh", "dash", "ash", "ksh", "fish", "busybox", "su", "sudo"})
_SHELL_FLAG = re.compile(r"^-[a-z]*c[a-z]*$")


def _with_inner_scripts(tokens: list[str], depth: int = 2) -> list[str]:
    """Tokens plus the words of any script handed to a shell (sh -c '...', eval '...').

    Quoted text normally stays one word, but a quoted script is code, so its own words
    must be read like the rest of the command.
    """
    if depth <= 0:
        return tokens
    result = list(tokens)
    for index, token in enumerate(tokens):
        previous = tokens[index - 1] if index else ""
        runs_script = previous == "eval" or (
            index >= 2 and bool(_SHELL_FLAG.match(previous))
            and Path(tokens[index - 2].strip("'\"")).name in SHELL_NAMES)
        if not runs_script or not any(ch.isspace() for ch in token):
            continue
        text = token.replace(">>", " > ").replace(">", " > ")
        try:
            inner = shlex.split(text)
        except ValueError:
            inner = text.split()
        result.extend(_with_inner_scripts(inner, depth - 1))
    return result


def _command_escape(command: str, box: Sandbox, *, isolated: bool = False) -> str:
    lowered = command.lower()
    if ROOT_WIPE.search(lowered):
        return "contains 'rm -rf /'"
    for pattern in DANGEROUS:
        if pattern in lowered:
            return f"contains '{pattern.strip()}'"
    # Without isolation this text check is the only guard, so what it cannot read asks.
    # Under isolation the kernel confines the command anyway: asking would turn
    # ordinary PowerShell ("$($x.Count)", `t escapes, multi-line scripts) into a
    # request for full host access when it can run in the sandbox.
    if not isolated and ("$(" in command or "`" in command):
        return "uses indirect shell command expansion that cannot be preflighted"
    if not isolated and ("\n" in command or "\r" in command):
        return "contains multiple shell lines that require explicit approval"
    text = command.replace(">>", " > ").replace(">", " > ")
    try:
        # Quoted text stays one word: a commit message's "/api" is not a path.
        tokens = shlex.split(text, posix=not shell.IS_WINDOWS)
    except ValueError:
        tokens = text.split()
    tokens = _with_inner_scripts(tokens)
    verbs = {Path(t.strip("'\"")).name for t in tokens}
    mutating = bool(verbs & MUTATING)
    for index, token in enumerate(tokens):
        stripped = token.strip("'\"")
        if not stripped.startswith("/") or stripped.startswith("//"):
            continue
        if shell.IS_WINDOWS and WINDOWS_SWITCH.fullmatch(stripped):
            continue
        redirect = index > 0 and tokens[index - 1] == ">"
        if not (mutating or redirect):
            continue
        if stripped in HARMLESS_DEVICES or stripped.startswith("/dev/fd/"):
            continue  # `2>/dev/null`, `>&2` targets: no file outside is touched
        if not box.contains(stripped):
            return f"touches {stripped}, outside {box.root}"
    return ""
