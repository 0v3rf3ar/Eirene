"""Bounded provider-neutral specialist execution using the normal agent policy."""
from __future__ import annotations

import asyncio
import copy
import json
import time

from .config import Config
from .errors import ToolError
from .modes import Mode
from .plugin_resources import agent_definitions
from .session import Session
from ..tools.sandbox import Sandbox


def validate_tasks(raw, config):
    if not isinstance(raw, list) or not 1 <= len(raw) <= 8:
        raise ToolError("delegate_tasks needs 1 to 8 tasks")
    profiles = agent_definitions(config)
    tasks, names = [], set()
    for task in raw:
        if not isinstance(task, dict) or not isinstance(task.get("prompt"), str) or not task["prompt"].strip():
            raise ToolError("each delegated task needs a nonempty prompt")
        if len(task["prompt"]) > 60000:
            raise ToolError("delegated task prompt exceeds 60000 characters")
        name = task.get("agent", "")
        if not isinstance(name, str) or name and name not in profiles:
            raise ToolError(f"plugin agent '{name}' is disabled or unavailable; use its namespaced name")
        read_only = task.get("read_only", True)
        if not isinstance(read_only, bool):
            raise ToolError("task read_only must be a boolean")
        title = task.get("name")
        if not isinstance(title, str) or not title.strip():
            raise ToolError("each delegated task needs a name describing its job, such as 'football-historian'")
        title = " ".join(title.split())[:40]
        if title.casefold() in names:
            raise ToolError(f"delegated task names must be unique; '{title}' is used twice")
        names.add(title.casefold())
        tasks.append({"prompt": task["prompt"], "agent": name, "name": title, "read_only": read_only})
    return tasks, profiles


async def run_tasks(parent, raw, on_output=None):
    from .agent import Agent, Answer, Failed, ToolStarted, TurnDone
    from ..providers.registry import build
    from ..tools import processes

    if parent._delegation_depth:
        raise ToolError("delegated agents cannot start more agents")
    if parent.mode is Mode.PLAN:
        raise ToolError("agent execution is disabled in plan mode")
    tasks, profiles = validate_tasks(raw, parent.config)
    # Never race implementations in a shared workspace. Approval dialogs also
    # need serialization, even for independent reviewers.
    semaphore = asyncio.Semaphore(4 if all(t["read_only"] for t in tasks) else 1)
    dialog = asyncio.Lock()

    async def approve(name, *args):
        async with dialog:
            # Another subagent may have been told "don't ask again" while this one waited.
            from .agent import ALWAYS, CHANGE_TOOLS
            key = "session_edits" if name in CHANGE_TOOLS else name
            if key in parent.always and name != "request_full_access":
                return ALWAYS
            return await parent.approve(name, *args)

    async def choose(*args):
        async with dialog:
            return await parent.choose(*args)

    async def worker(index, task):
        async with semaphore:
            label = task["name"]
            config = Config(copy.deepcopy(parent.config.data), parent.config.path)
            config.set("mode", Mode.PLAN.value if task["read_only"] else parent.mode.value)
            config.set("max_iterations", min(parent.iteration_limit or 40, 40))
            session = Session.create(parent.sandbox.root)
            session.start()
            session.add_note("delegation", parent_id=parent.session.id, agent=label,
                             profile=task["agent"], read_only=task["read_only"], status="running")
            parent.session.start()
            parent.session.add_note("subagent", session_id=session.id, agent=label,
                                    profile=task["agent"], read_only=task["read_only"],
                                    status="running")
            info = parent.session.subagents[session.id] = dict(
                name=label, status="running", read_only=task["read_only"], activity="",
                tools=0, started=time.time(), seconds=0.0)
            child = Agent(session, config, Sandbox(parent.sandbox.root))
            child._delegation_depth = parent._delegation_depth + 1
            # What a specialist changes belongs to the turn that sent it, for /undo.
            child.checkpoint_scope = parent.checkpoint_scope
            child.tool_groups = parent.tool_groups
            child.mcp_servers, child.skill_names = parent.mcp_servers, parent.skill_names
            # "Don't ask again" answers hold for the whole session, subagents included.
            child.always = parent.always
            child.approve = approve if parent.approve else None
            child.choose = choose if parent.choose else None
            child.reload_skills()
            child.plugin_runtime.context = dict(parent.plugin_runtime.context)
            child.plugin_runtime.started = set(parent.plugin_runtime.started)
            child.plugin_runtime.ponytail_mode = parent.plugin_runtime.ponytail_mode
            child.plugin_runtime.failed = set(parent.plugin_runtime.failed)
            text = task["prompt"]
            if task["agent"]:
                plugin, path, _, body = profiles[task["agent"]]
                from .plugins import expand_definition
                body = expand_definition(body, plugin.path)
                text = (f"Specialist profile: {task['agent']}\nPlugin directory: {plugin.path}\n"
                        f"Profile directory: {path.parent}\n{body}\n\nTask:\n{text}")
            text += ("\n\nReturn your completed findings with file references, verification evidence, "
                     "and any blockers. Follow the parent task's scope and host permissions.")
            replies, failures, status = [], [], "failed"
            try:
                child.use(build(parent.provider_key, config), parent.provider_key, parent.model)
                if on_output:
                    on_output(f"[{label}] started ({'read-only' if task['read_only'] else 'implementation'})\n")
                async with asyncio.timeout(600):
                    async for event in child.run(text):
                        if isinstance(event, Answer):
                            replies.append(event.text)
                        elif isinstance(event, Failed):
                            failures.append(event.text)
                        elif isinstance(event, ToolStarted):
                            info.update(activity=event.name, tools=info["tools"] + 1)
                            if on_output:
                                on_output(f"[{label}] {event.name}: {event.label}\n")
                        elif isinstance(event, TurnDone):
                            status = event.status
                            parent._delegated_usage.input_tokens += event.usage.input_tokens
                            parent._delegated_usage.output_tokens += event.usage.output_tokens
                            parent._delegated_usage.cached_input_tokens += event.usage.cached_input_tokens
            except TimeoutError:
                failures.append("task timed out after 600 seconds; inspect any partial work before retrying")
            except asyncio.CancelledError:
                status = "interrupted"
                raise
            except Exception as exc:  # noqa: BLE001 - a specialist's failure is a report for the caller, not a crash
                failures.append(str(exc))
            finally:
                if failures:
                    status = "failed"
                session.add_note("delegation_status", status=status)
                info.update(status=status, activity="", seconds=time.time() - info["started"])
                parent.session.add_note("subagent_status", session_id=session.id, status=status,
                                        tools=info["tools"], seconds=round(info["seconds"], 1))
                try:
                    await child.close()
                finally:
                    await processes.stop_owned(session.id, since=0)
                    session.close()
            if failures:
                status = "failed"
            if on_output:
                on_output(f"[{label}] {status}\n")
            return {"agent": label, "profile": task["agent"], "status": status, "report": "\n".join(replies),
                    "errors": failures, "session_id": session.id}

    pending = [asyncio.create_task(worker(index, task)) for index, task in enumerate(tasks)]
    try:
        return json.dumps(await asyncio.gather(*pending), ensure_ascii=False)
    finally:
        for task in pending:
            if not task.done():
                task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)
