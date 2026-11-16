"""The model-and-tools loop."""

from __future__ import annotations

import asyncio
import json
import platform
import time
from dataclasses import dataclass, field
from datetime import date
from typing import Any, AsyncIterator, Awaitable, Callable

from ..providers import base as pbase
from ..providers.base import Done, TextDelta, ThinkingDelta, ToolCall
from ..tools import registry as tools
from ..tools.sandbox import Sandbox
from . import prompt as prompts
from . import questions
from . import skills as skills_mod
from .text import scrub, scrub_deep
from .errors import (AuthError, EireneError, ProviderError, RateLimitError, SandboxError,
                     ToolError, error_kind)
from .modes import ALLOW, ASK, BLOCK, Mode, decide
from .session import Message, Session
from .usage import Usage, estimate_messages, estimate_tokens
from . import project as project_mod
from . import hooks as hook_mod
from .mcp import MCPManager
from .plugins import merged_hooks, merged_mcp_servers
from . import plans as plan_mod
from . import checkpoints
from . import retry
from . import artifacts
from . import context_window as context_window_mod
from .tool_memory import compact_output, fingerprint
from .logging import get as get_logger

CHANGE_TOOLS = ("write_file", "edit_file", "edit_files")
# Input budget when no window can be resolved at all (no provider); a model always has one.
DEFAULT_INPUT_BUDGET = 60_000
# A provider may refuse a request as too large twice in one call (estimate wrong, then shrunk)
# before the error is passed on.
MAX_OVERFLOW_RECOVERIES = 2
ASIDE_HISTORY = 40
# Reasoning models spend tokens thinking before they answer.
TITLE_TOKENS = 1024
TRUNCATED = ("length", "max_tokens", "max_output_tokens")
DEFAULT_MAX_TOKENS = 16384
RETRY_ATTEMPTS = 12
RETRY_DELAY = 1.0
RETRY_MAX_DELAY = 60.0
CONNECTION_STATUS_AFTER = 15.0
# 0 means the agent keeps going until the work is done.
DEFAULT_ITERATIONS = 0

THINKING = "thinking"
WRITING = "writing"
RUNNING = "running"
IDLE = "idle"
ANSWERING = "answering"
WAITING = "waiting for confirmation"

YES, NO, ALWAYS = "yes", "no", "always"

# What reads system facts inside the Windows AppContainer, measured on Windows 11.
WINDOWS_SANDBOX_GUIDANCE = (
    " Windows sandbox: WMI/CIM, the service manager and event logs refuse sandboxed callers, so "
    "systeminfo, tasklist, Get-ComputerInfo, Get-CimInstance, Get-WmiObject, Get-Service, sc query, "
    "Get-NetIPAddress, Get-NetTCPConnection, Get-Volume, Get-Disk, Get-HotFix and Get-WinEvent fail there. "
    "Use these instead, which work in the sandbox: OS: Get-ItemProperty "
    "'HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion' (its ProductName says Windows 10 even on Windows 11; CurrentBuild 22000 or later is Windows 11), "
    "[Environment]::OSVersion, $PSVersionTable; CPU: [Environment]::ProcessorCount and Get-ItemProperty "
    "'HKLM:\\HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0'; memory: Add-Type -AssemblyName "
    "Microsoft.VisualBasic; New-Object Microsoft.VisualBasic.Devices.ComputerInfo; disks: "
    "[System.IO.DriveInfo]::GetDrives(), Get-PSDrive; network: ipconfig /all, netstat -an, "
    "[System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces(); processes: Get-Process; "
    "installed services and programs: their HKLM registry keys. Request host access only for what these "
    "cannot answer, such as service state or event logs.")

@dataclass
class Phase:
    name: str


@dataclass
class Thought:
    text: str


@dataclass
class Answer:
    text: str


@dataclass
class ToolPreview:
    id: str
    name: str
    label: str
    diff: str


@dataclass
class ToolStarted:
    id: str
    name: str
    label: str
    kind: str
    attachment_id: str = ""


@dataclass
class ToolOutput:
    id: str
    chunk: str
    artifact_id: str = ""


@dataclass
class ToolFinished:
    id: str
    name: str
    label: str
    result: str
    is_error: bool
    seconds: float
    artifact_id: str = ""
    reused: bool = False


@dataclass
class Tokens:
    input_tokens: int
    output_tokens: int


@dataclass
class PlanChanged:
    steps: list[dict[str, str]]
    explanation: str = ""


@dataclass
class Notice:
    text: str
    transient: bool = False
    phase: str = "working"


@dataclass
class ContextCompaction:
    stage: str


@dataclass
class Failed:
    text: str
    kind: str = ""


@dataclass
class TurnDone:
    seconds: float
    thinking_seconds: float
    usage: Usage = field(default_factory=Usage)
    status: str = "completed"
    finished: float = 0.0  # wall clock; also what the saved session records


AgentEvent = (Phase | Thought | Answer | ToolPreview | ToolStarted | ToolOutput
              | ToolFinished | Tokens | PlanChanged | Notice | ContextCompaction | Failed | TurnDone)

ApprovalFn = Callable[[str, str, str, str], Awaitable[str]]
ChoiceFn = Callable[[str, list], Awaitable[str | None]]


# In-process tools that reach the network themselves; command isolation does not cover them.
NETWORK_TOOLS = frozenset({"web_search", "web_fetch", "http_request", "browser_inspect", "browser_interact", "browser_screenshot"})

@dataclass
class _Round:
    """What one model reply contained, as the turn loop needs it."""

    reply: str = ""
    thinking: str = ""
    finish: str = ""
    calls: list[ToolCall] = field(default_factory=list)
    usage_in: int = 0
    usage_out: int = 0
    usage_cached: int = 0
    first_text: float = 0.0             # monotonic time the first text arrived, 0 if none did
    response_items: Any = None
    gemini_parts: Any = None
    reasoning_content: Any = None
    anthropic_blocks: Any = None


class Agent:
    """Drives one session against one provider."""

    def __init__(self, session: Session, config, sandbox: Sandbox):
        self.session = session
        self.config = config
        self.sandbox = sandbox
        from .permissions import full_access, isolation, isolate_network
        self.sandbox.full_access = full_access(config)
        from ..tools.search import SearchService
        self.search_service = SearchService(config)
        from .platforms import Host
        self.host = Host.detect()
        self.mode = Mode(config.mode) if config.mode in Mode._value2member_map_ else Mode.MANUAL
        self.provider = None
        self.provider_key = ""
        self._announced_windows: set[tuple[str, str]] = set()
        self.model = ""
        self.usage = Usage()
        self.skills: list[skills_mod.Skill] = []
        self.approve: ApprovalFn | None = None
        self.choose: ChoiceFn | None = None
        self.always: set[str] = set()
        self._temporary_permissions: str | None = None
        self._temporary_access_started = 0.0
        self.project = project_mod.discover(self.sandbox.root)
        definitions = {name: {**definition, "_isolation": isolation(config),
                              "_isolate_network": isolate_network(config) and definition.get("network") is not True}
                       for name, definition in merged_mcp_servers(config).items()}
        self.mcp = MCPManager(definitions, self.sandbox.root)
        self.logger = get_logger()
        self.pending_input: list[tuple[str, list[dict] | None, list[dict] | None]] = []
        self._input_arrived = asyncio.Event()
        from .plugin_runtime import PluginRuntime
        self.plugin_runtime = PluginRuntime(session.id)
        self._turn_instructions = ""
        self._mcp_definitions = merged_mcp_servers(config)
        self._mcp_permissions = config.get("permissions", "sandboxed")
        self._scoped_seen: set[str] = set()
        self._tool_cache: dict[str, tuple[str, bool, str, int]] = {}
        self._work_revision = 0
        self._delegation_depth = 0
        self._checkpoint_scope = ""
        self._notes: tuple[tuple[str, str], str] | None = None
        self._servers: tuple[tuple[str, str], list[str]] | None = None
        # Capability groups a scheduled run was given; None means no limit.
        self.tool_groups: frozenset[str] | None = None
        # Per-run caps from a headless launch; None defers to the config.
        self.step_limit: int | None = None
        self.token_limit: int | None = None
        # MCP servers an unattended run was granted up front. None keeps the
        # interactive rule: every enabled server, each call approved by a person.
        self.mcp_servers: frozenset[str] | None = None
        # Skills an unattended run may load; None keeps the saved skill settings.
        self.skill_names: frozenset[str] | None = None
        self._delegated_usage = Usage()
        self._context_overhead = 0
        self._effective_context_window = 0
        self._aside_activity = ""
        self._aside_reply = ""

    def steer(self, text: str, *, attachments: list[dict] | None = None,
              files: list[dict] | None = None) -> None:
        self.pending_input.append((text, attachments, files))
        self._input_arrived.set()

    def _consume_input(self) -> bool:
        pending, self.pending_input = self.pending_input, []
        self._input_arrived.clear()
        if pending:
            self._tool_cache.clear()
            self._work_revision += 1
        for text, attachments, files in pending:
            self.session.add_user(text, attachments, files)
        return bool(pending)

    # setup

    def use(self, provider, provider_key: str, model: str) -> None:
        previous = self.provider
        self.provider = provider
        if provider is not None:
            provider.fast = bool(self.config.get("fast_mode", False))
        self.provider_key = provider_key
        self.model = model
        self._context_overhead = 0
        self._effective_context_window = 0
        self._configure_provider_context()
        if previous is not None and previous is not provider:
            close = getattr(previous, "close", None)
            if close:
                try:
                    asyncio.get_running_loop().create_task(close())
                except RuntimeError:
                    pass

    def set_fast(self, enabled: bool) -> None:
        """Ask for the fast tier from the next request on."""
        if self.provider is not None:
            self.provider.fast = enabled
            # An explicit choice ends any rate-limit cooldown.
            self.provider._fast_cooldown_until = 0.0

    def fast_state(self) -> str:
        """"on", "cooling" (fast limit hit), "unsupported" or "off"."""
        provider = self.provider
        if provider is None or not getattr(provider, "fast", False):
            return "off"
        supported = getattr(provider, "fast_supported", None)
        if supported is None or not supported(self.model):
            return "unsupported"
        return "cooling" if getattr(provider, "fast_cooling", False) else "on"

    def fast_supported(self) -> bool:
        """The current model has a provider fast tier (from cached catalogs)."""
        check = getattr(self.provider, "fast_supported", None)
        return bool(self.model and check and check(self.model))

    def reload_skills(self) -> list[skills_mod.Skill]:
        self.skills = skills_mod.apply_config(skills_mod.discover(), self.config)
        if self.skill_names is not None:
            for skill in self.skills:
                # Naming a skill overrides its own setting, never its plugin's trust.
                skill.enabled = skill.name in self.skill_names and skills_mod.group_on(skill.name, self.config)
        return self.skills

    @property
    def ready(self) -> bool:
        return self.provider is not None and bool(self.model)

    def context_size(self) -> int:
        """Rough token count of the history."""
        return estimate_messages(self.session.messages)

    def context_window(self) -> context_window_mod.Window:
        """The model's window and where that number came from."""
        return context_window_mod.resolve(
            self.provider, self.provider_key, self.model,
            self.config.model_context_limit(self.provider_key, self.model))

    def context_limit(self) -> int:
        return self.context_window().tokens

    def _context_input_budget(self, hard: int, reserve: int) -> int:
        ratio = getattr(self.provider, "context_input_ratio", lambda model: 0.8)(self.model)
        budget = min(int(hard * ratio), hard - reserve) if hard else DEFAULT_INPUT_BUDGET
        threshold = int(self.config.get("context_warning", 0) or 0)
        return min(budget, threshold) if threshold > 0 else budget

    def _configure_provider_context(self) -> None:
        setter = getattr(self.provider, "set_context_limits", None)
        if setter:
            setter(self.config.model_context_limit(self.provider_key, self.model),
                   int(self.config.get("context_warning", 0) or 0))

    async def compaction_budget(self) -> tuple[int, int]:
        """Resolve capacity and reserve instructions, tools and reply space."""
        self._configure_provider_context()
        resolve = getattr(self.provider, "resolve_context_window", None)
        # A local server states its own window in prepare_context; no model list is needed.
        if (resolve and getattr(self.provider, "profile", None) is None
                and not self.config.model_context_limit(self.provider_key, self.model)):
            await resolve(self.model)
        hard = self.context_limit()
        prepare = getattr(self.provider, "prepare_context", None)
        local = await prepare(self.model) if prepare else 0
        profile = getattr(self.provider, "profile", None)
        local = local or (profile.context_tokens if profile else 0)
        if local:
            hard = min(hard, local) if hard else local
        system, specs = self.system_prompt(), self.tool_specs()
        if local and profile:
            system, specs = profile.system(system), profile.tools(specs)
        overhead = estimate_tokens(system) + estimate_tokens(json.dumps(specs))
        self._context_overhead = overhead
        self._effective_context_window = hard
        reserve = self.max_tokens + (256 if local else 2048)
        if self.config.get("auto_compact", True):
            budget = self._context_input_budget(hard, reserve)
        else:
            # Disabling proactive compaction still recycles history before an
            # over-capacity request. A growing conversation is not a stop cap.
            budget = hard - reserve if hard else DEFAULT_INPUT_BUDGET
        return hard, budget - overhead

    def compaction_target(self, budget: int) -> int:
        latest = next((m for m in reversed(self.session.messages)
                       if m.get("role") == "user" and not m.get("compaction_summary")), None)
        request = estimate_messages([latest]) if latest else 0
        return max(1, min(budget, max(int(budget * 0.65), request + 1024)))

    def context_usage(self) -> tuple[int, int]:
        """Cheap display estimate; local capacity follows the effective profile."""
        limit = self.context_limit()
        profile = getattr(self.provider, "profile", None)
        if profile:
            local = self._effective_context_window or profile.context_tokens
            limit = min(limit, local) if limit else local
        return self.context_size() + self._context_overhead, limit

    def context_is_heavy(self) -> bool:
        """True once the history is worth compacting."""
        model_limit = self.context_limit()
        limit = self._context_input_budget(model_limit, self.max_tokens + 2048)
        # An output reserve larger than the window leaves no input room; it
        # must not disable the warning by making the threshold negative.
        return self.context_size() > max(1, limit)

    @property
    def retry_attempts(self) -> int:
        """Tries allowed for one provider call before the turn gives up."""
        try:
            wanted = int(self.config.get("retry_attempts", RETRY_ATTEMPTS))
        except (TypeError, ValueError):
            return RETRY_ATTEMPTS
        return max(1, min(wanted, 100))

    @property
    def iteration_limit(self) -> int:
        """Tool rounds allowed in one turn; 0 means no limit."""
        try:
            wanted = int(self.config.get("max_iterations", DEFAULT_ITERATIONS)
                         if self.step_limit is None else self.step_limit)
        except (TypeError, ValueError):
            return DEFAULT_ITERATIONS
        wanted = max(wanted, 0)
        profile = getattr(self.provider, "profile", None)
        if profile is not None:
            return min(wanted or profile.max_iterations, profile.max_iterations)
        return wanted

    @property
    def max_tokens(self) -> int:
        """Room the model gets for one reply."""
        try:
            wanted = int(self.config.get("max_tokens", DEFAULT_MAX_TOKENS)
                         or DEFAULT_MAX_TOKENS)
        except (TypeError, ValueError):
            return DEFAULT_MAX_TOKENS
        output_limit = getattr(self.provider, "output_limit", lambda model: 200_000)(self.model)
        wanted = min(max(512, wanted), output_limit)
        profile = getattr(self.provider, "profile", None)
        if profile is not None:
            return min(wanted, profile.max_tokens)
        return wanted

    def system_prompt(self) -> str:
        extra = ""
        if self._turn_instructions:
            extra += "\n\nCurrent command instructions:\n" + self._turn_instructions
        extra += "\n\n" + self.plugin_runtime.block(self.config)
        from .plugin_resources import guidance
        extra += "\n\n" + guidance(self.config, delegation=not self._delegation_depth)
        instructions = getattr(self.mcp, "instruction_block", None)
        if instructions:
            extra += "\n\n" + instructions()
        return self._base_system_prompt() + self._model_notes() + extra

    def _model_notes(self) -> str:
        """Operating notes for the active model; small local profiles keep their own short prompt."""
        profile = getattr(self.provider, "profile", None)
        if profile is not None and getattr(profile, "tier", "full") != "full":
            return ""
        from .model_profile import notes
        text = notes(self.provider_key or "", self.model or "")
        return "\n\n" + text if text else ""

    def _base_system_prompt(self) -> str:
        active_skills = self.skills
        if self.plugin_runtime.ponytail_mode == "off":
            active_skills = [s for s in self.skills if s.name != "ponytail:ponytail"]
        self.project = project_mod.discover(self.sandbox.root)
        text = prompts.build(sandbox=str(self.sandbox.root),
                             os_name={"Darwin": "macOS"}.get(self.host.system, self.host.system),
                             shell=self.host.shell, host=self.host)
        block = skills_mod.catalog_block(active_skills)
        if block:
            text = f"{text}\n{block}"
        project = self.project.prompt_block()
        if project:
            text = f"{text}\n\n{project}"
        notes = self._project_notes()
        if notes:
            text = f"{text}\n\n{notes}"
        if not self._state_inline():
            return text
        # A small local profile rebuilds its own short prompt from these lines.
        plan = plan_mod.load(self.sandbox.root, self.session.id)
        if plan.active:
            text = f"{text}\n\nDurable session plan:\n{plan.render()}"
        return f"{text}\n\nMode is {self.mode.value}.\n\n{self._permission_guidance()}"

    def _project_notes(self) -> str:
        """Project memory as it stood when this session first asked: a note kept mid-session
        must not rewrite the prompt the provider has cached."""
        key = (self.session.id, str(self.sandbox.root))
        if self._notes is None or self._notes[0] != key:
            from . import memory
            self._notes = (key, memory.prompt_block(self.sandbox.root))
        return self._notes[1]

    def _language_servers(self) -> list[str]:
        """Installed language servers for this project, looked up once per session so the
        tool list a provider has cached does not change under it."""
        key = (self.session.id, str(self.sandbox.root))
        if self._servers is None or self._servers[0] != key:
            from ..tools import lsp
            self._servers = (key, lsp.relevant(self.sandbox.root))
        return self._servers[1]

    @property
    def checkpoint_scope(self) -> str:
        """Whose /undo covers this agent's file changes: its own session, or the one that sent it."""
        return self._checkpoint_scope or self.session.id

    @checkpoint_scope.setter
    def checkpoint_scope(self, value: str) -> None:
        self._checkpoint_scope = value

    def _checkpoint_targets(self, call) -> list:
        """The files a change tool is about to write, for /undo; a command is only noted."""
        scope = self.checkpoint_scope
        if not scope:
            return []
        if call.name in {"run_command", "start_process"}:
            if tools.may_change_files(call.name, call.arguments):
                checkpoints.note_command(scope, str(call.arguments.get("command", "")))
            return []
        if call.name not in CHANGE_TOOLS:
            return []
        names = (tools.batch_paths(call.arguments) if call.name == "edit_files"
                 else [tools.touched_path(call.name, call.arguments)])
        found = []
        for name in names:
            try:
                found.append(self.sandbox.resolve(str(name), write=True))
            except EireneError:
                continue  # the tool will refuse this path itself
        return found

    def _state_inline(self) -> bool:
        profile = getattr(self.provider, "profile", None)
        return profile is not None and getattr(profile, "tier", "full") != "full"

    def _sync_session_state(self) -> None:
        """Record the date, mode, permissions and plan in the conversation when they change.

        They used to sit in the system prompt, which comes before every message: one plan
        step or mode switch then made the provider reread the whole conversation uncached.
        A message is only ever added, never edited, so everything before it stays cached.
        """
        if self._state_inline():
            return
        today = date.today().isoformat()
        permissions = self._permission_guidance()
        key = f"{self.mode.value}|{today}|{permissions}"
        for message in reversed(self.session.messages):
            if message.get("context_state"):
                if message["context_state"] == key:
                    return
                break
        plan = plan_mod.load(self.sandbox.root, self.session.id)
        text = prompts.session_state(self.mode.value, today, permissions, plan.render() if plan.active else "")
        last = self.session.messages[-1] if self.session.messages else None
        if (last is not None and last.get("role") == "user" and not last.get("context_state")
                and not last.get("compaction_summary")):
            # The usual case: it travels with the request that is about to be sent.
            self.session.attach_state(key, text)
        else:
            self.session.add_assistant(text, host_generated=True, context_state=key)

    def _permission_guidance(self) -> str:
        from .permissions import full_access
        if self.mode is Mode.PLAN:
            return "Permissions: plan mode is read-only, regardless of access level."
        if full_access(self.config):
            return ("Permissions: full-access. Host file access, network and command execution "
                    "are enabled without command isolation. Approval still follows the selected mode. "
                    "Perform authorized work; OS privileges still apply. Use sudo -n when needed. "
                    + ("This approval lasts only until the current response finishes."
                       if self._temporary_permissions is not None else ""))
        request = "Request execution approval for host actions, or use request_full_access with a concrete reason. "
        return ("Permissions: sandboxed. " + request + "A yes grants temporary "
                "full access for host actions until this response finishes, then sandboxing returns automatically. Manual approvals still apply; workspace edit approval never grants host access. "
                "System installation needs host access; approval must precede execution. "
                "Do not substitute project dependencies for a requested system installation. "
                "Do not ask for approval and then claim the tool was executed."
                + (WINDOWS_SANDBOX_GUIDANCE if platform.system() == "Windows" and self._isolated() else ""))

    def tool_specs(self) -> list[dict[str, Any]] | None:
        if not self.provider or not self.provider.supports_tools:
            return None
        specs = tools.specs(include_exec=self.mode is not Mode.PLAN)
        from .plugins import discover
        if not any(self.config.plugin_active(plugin.name) for plugin in discover()):
            specs = [spec for spec in specs if spec["name"] != "load_plugin_resource"]
        if not any(skill.enabled for skill in self.skills):
            specs = [spec for spec in specs if spec["name"] != "load_skill"]
        if self._delegation_depth:
            specs = [spec for spec in specs if spec["name"] != "delegate_tasks"]
        if not self._language_servers():
            specs = [spec for spec in specs if spec["name"] != "symbol_info"]
        if self.mode is Mode.PLAN:
            specs.extend(spec for spec in tools.specs() if spec["name"] == "run_command")
        if self.mode is not Mode.PLAN:
            specs.extend(self.mcp.specs())
        if self.tool_groups is not None:
            specs = [spec for spec in specs if self._tool_allowed(spec["name"])]
        return self.host.tool_specs(specs)

    def _tool_allowed(self, name: str) -> bool:
        if self.tool_groups is None or name == "ask_user":
            return True
        group = "mcp" if self.mcp.owns(name) else tools.group_of(name)
        return group == "read" or group in self.tool_groups

    # the loop

    async def run(self, text: str, *, record_text: str | None = None,
                  attachments: list[dict] | None = None, files: list[dict] | None = None
                  ) -> AsyncIterator[AgentEvent]:
        """Keep approved host access inside this response's lifetime."""
        stream = self._run(text, record_text=record_text, attachments=attachments, files=files)
        self._aside_activity = THINKING
        self._aside_reply = ""
        try:
            async for event in stream:
                if isinstance(event, Phase):
                    self._aside_activity = event.name
                    if event.name == THINKING:
                        self._aside_reply = ""
                elif isinstance(event, Answer):
                    self._aside_reply += event.text
                if isinstance(event, TurnDone):
                    self._aside_activity = ""
                    self._aside_reply = ""
                    await self._revoke_turn_access()
                yield event
        finally:
            try:
                await stream.aclose()
            finally:
                self._aside_activity = ""
                self._aside_reply = ""
                await self._revoke_turn_access()

    def _isolated(self) -> bool:
        """Whether this turn's commands run under kernel isolation."""
        from .permissions import isolation
        return isolation(self.config) != "none"

    def _grant_turn_access(self) -> None:
        from .permissions import full_access
        if self.mode is Mode.PLAN or full_access(self.config):
            return
        self._temporary_permissions = self.config.get("permissions", "sandboxed")
        self._temporary_access_started = time.monotonic()
        self.config.set("permissions", "full-access")
        self.sandbox.full_access = True
        self.session.add_note("permissions", level="full-access", scope="turn")

    async def _revoke_turn_access(self) -> None:
        if self._temporary_permissions is None:
            return
        previous = self._temporary_permissions
        self._temporary_permissions = None
        self.config.set("permissions", previous)
        self.sandbox.full_access = previous == "full-access"
        self._tool_cache.clear()
        from ..tools import processes
        await processes.stop_owned(self.session.id, since=self._temporary_access_started)
        if self._mcp_permissions == "full-access":
            await self.mcp.close()
        self.session.add_note("permissions", level=previous, scope="turn-ended")

    async def _sync_mcp_permissions(self) -> None:
        from .permissions import isolation, isolate_network
        wanted = self.config.get("permissions", "sandboxed")
        if wanted != self._mcp_permissions:
            await self.mcp.close()
            self._mcp_permissions = wanted
            self.mcp = MCPManager({name: {**definition,
                "_isolation": isolation(self.config),
                "_isolate_network": isolate_network(self.config) and definition.get("network") is not True}
                for name, definition in self._mcp_definitions.items()}, self.sandbox.root)
            await self.mcp.ensure()

    async def _run(self, text: str, *, record_text: str | None = None,
                   attachments: list[dict] | None = None, files: list[dict] | None = None
                   ) -> AsyncIterator[AgentEvent]:
        if not self.ready:
            yield Failed("no provider selected; run /connect", "config")
            yield TurnDone(0.0, 0.0, Usage())
            return
        async for event in self._prepare_mcp():
            yield event
        self.session.repair_pending()
        self._consume_input()
        self._turn_instructions = text if record_text is not None and record_text != text else ""
        if not self._delegation_depth:
            checkpoints.begin(self.checkpoint_scope)
        self._delegated_usage = Usage()
        self.session.add_user(record_text if record_text is not None else text, attachments, files)
        self._tool_cache.clear()
        self._work_revision = 0
        self.logger.info("turn.started", extra={"session_id": self.session.id,
                                                "provider": self.provider_key,
                                                "model": self.model,
                                                "attachment_count": len(attachments or []) + len(files or [])})
        started = time.monotonic()
        first_token = 0.0
        turn_usage = Usage()
        prepare = getattr(self.provider, "prepare_context", None)
        # Preparation happens inside the turn's error boundary below.
        local_context = 0
        limit = self.iteration_limit
        iteration = 0
        signatures: list[str] = []
        outcomes: list[str] = []
        redirected = False
        truncated_recoveries = 0
        status = "completed"

        try:
            for notice in await self.plugin_runtime.submit(
                    record_text if record_text is not None else text,
                    self.sandbox, self.config, plan=self.mode is Mode.PLAN):
                yield Notice(notice)
            if prepare:
                local_context = await prepare(self.model)
                limit = self.iteration_limit
            while True:
                async for event in self._background_completions():
                    yield event
                self._consume_input()
                # An explicit --max-steps is a hard stop, not a cue to recover.
                if limit and iteration >= limit and local_context and self.step_limit is None:
                    if len(outcomes) >= 2 and outcomes[-1] != outcomes[-2]:
                        yield Notice("continuing with another local model work batch", transient=True)
                        iteration = 0
                    elif not redirected:
                        self.session.add_assistant("Review the current objective and tool results. Continue with the next unfinished step; change approach if an action failed.", host_generated=True)
                        redirected = True
                        iteration = 0
                    elif await self._recover_local("I need a different approach to finish this task."):
                        iteration = 0
                        signatures.clear()
                        outcomes.clear()
                    else:
                        status = "blocked"
                        yield Notice("waiting for input: continue, try a different approach, or switch models")
                        break
                if limit and iteration >= limit:
                    note = (f"stopped after {limit} steps; raise max_iterations "
                            "in the config, or set it to 0 for no limit")
                    self.session.add_note("guard", reason=note)
                    yield Notice(note)
                    status = "incomplete"
                    break
                iteration += 1
                yield Phase(THINKING)
                async for event in self._budget_context():
                    yield event
                heard = _Round()
                async for event in self._stream_round(heard):
                    yield event
                if heard.first_text and not first_token:
                    first_token = heard.first_text - started
                reply, calls, finish = heard.reply, heard.calls, heard.finish
                usage_in, usage_out, usage_cached = heard.usage_in, heard.usage_out, heard.usage_cached

                turn_usage.input_tokens += usage_in
                turn_usage.output_tokens += usage_out
                turn_usage.cached_input_tokens += usage_cached
                if not first_token:
                    first_token = time.monotonic() - started
                spent = (turn_usage.input_tokens + turn_usage.output_tokens
                         + self._delegated_usage.input_tokens + self._delegated_usage.output_tokens)
                over_budget = self.token_limit is not None and spent >= self.token_limit

                serialised = [self._serialise_call(c) for c in calls]
                self.session.add_assistant(reply, serialised, heard.thinking,
                                           response_items=heard.response_items, gemini_parts=heard.gemini_parts,
                                           reasoning_content=heard.reasoning_content,
                                           anthropic_blocks=heard.anthropic_blocks)

                if finish in TRUNCATED:
                    note = ("the model ran out of room and was cut off; "
                            f"raise max_tokens (now {self.max_tokens}) in "
                            "the config, or ask for something smaller")
                    self.session.add_note("guard", reason=note)
                    yield Notice(note, transient=bool(local_context), phase="working")
                    if calls:
                        self.session.repair_pending("not executed: the tool request was cut off; retry with complete, smaller arguments")
                    if local_context and truncated_recoveries < 2:
                        truncated_recoveries += 1
                        self.session.add_assistant("The previous response was cut off. Continue exactly where it ended without repeating text. Any tool calls in that response were not executed; use smaller complete calls.", host_generated=True)
                        continue
                    if calls:
                        status = "incomplete"
                        break

                if not calls:
                    from ..tools import processes
                    pending = processes.pending(self.sandbox.root, self.session.id)
                    if pending:
                        async for event in self._wait_for_background(pending):
                            yield event
                        continue
                    if self.pending_input:
                        continue
                    if finish in TRUNCATED or finish in {"cancelled", "interrupted", "failed", "incomplete"}:
                        status = "incomplete"
                    break

                if over_budget:
                    note = f"stopped: used {spent} tokens, reaching the {self.token_limit}-token limit"
                    self.session.add_note("guard", reason=note)
                    yield Notice(note)
                    self.session.repair_pending("not executed: the run's token limit was reached")
                    status = "incomplete"
                    break

                signature = _signature(calls)
                signatures.append(signature)
                del signatures[:-3]
                if (signatures[-3:].count(signature) >= 3 and len(outcomes) >= 2
                        and outcomes[-1] == outcomes[-2]
                        and not all(c.name == "poll_process" for c in calls)):
                    note = "stopped: the same tool call repeated three times"
                    self.session.add_note("guard", reason=note)
                    yield Notice(note, transient=bool(local_context), phase="adjusting approach")
                    self.session.repair_pending("not executed: repeated-call guard stopped the turn")
                    if local_context and not redirected:
                        self.session.add_assistant("That action already ran. Use its recorded result. Choose a different action that advances the unfinished task, or explain the specific blocker without repeating the action.", host_generated=True)
                        redirected = True
                        signatures.clear()
                        outcomes.clear()
                        iteration = 0
                        continue
                    if local_context and await self._recover_local("The same action keeps producing the same result."):
                        signatures.clear()
                        outcomes.clear()
                        iteration = 0
                        continue
                    status = "incomplete"
                    break

                stop = False
                batch_results = []
                async for event in self._dispatch(calls):
                    if isinstance(event, ToolFinished):
                        batch_results.append((event.name, event.result.split("[output artifact:")[0], event.is_error))
                    if isinstance(event, Notice) and event.text in (_ABORT, _BLOCKED):
                        stop = True
                        status = "blocked" if event.text == _BLOCKED else "cancelled"
                    else:
                        yield event
                outcomes.append(json.dumps(sorted(batch_results), default=str))
                del outcomes[:-2]
                if stop:
                    yield Notice("waiting for required user input" if status == "blocked" else "stopped by you")
                    break

                # A poll-only batch means the model has no independent work.
                # Wait locally even when it forgot wait=true, rather than calling
                # the provider repeatedly to rediscover the same running state.
                if not stop and all(c.name == "poll_process" for c in calls):
                    from ..tools import processes
                    ids = {str(c.arguments.get("process_id", "")) for c in calls}
                    pending = [p for p in processes.pending(self.sandbox.root, self.session.id)
                               if p.id in ids and p.running]
                    if pending and not self.pending_input:
                        async for event in self._wait_for_background(pending):
                            yield event

        except asyncio.CancelledError:
            from ..tools import processes
            await asyncio.gather(*(processes.stop(p.id)
                                   for p in processes.pending(self.sandbox.root, self.session.id)
                                   if p.running))
            self.session.repair_pending()
            self._consume_input()
            self.session.add_note("cancelled")
            self.logger.info("turn.cancelled", extra={"session_id": self.session.id})
            raise
        except (ProviderError, EireneError) as exc:
            status = "failed"
            self.session.repair_pending()
            self.session.add_note("error", message=str(exc))
            yield Failed(exc.user_message(), error_kind(exc))
            self.logger.error("turn.failed", extra={"session_id": self.session.id,
                                                    "error_type": type(exc).__name__,
                                                    "error": str(exc)[:500]})
        except Exception as exc:  # noqa: BLE001
            status = "failed"
            self.session.repair_pending()
            self.session.add_note("error", message=repr(exc))
            yield Failed(f"unexpected failure: {exc}", "failed")
            self.logger.exception("turn.crashed", extra={"session_id": self.session.id})

        yield self._finish_turn(started, first_token, turn_usage, status)

    async def _prepare_mcp(self) -> AsyncIterator[AgentEvent]:
        """Bring the MCP servers in line with the config, mode and grants before a turn."""
        definitions = merged_mcp_servers(self.config)
        if self.mcp_servers is not None:
            for name in sorted(self.mcp_servers - set(definitions)):
                yield Notice(f"MCP server '{name}' is not enabled in /mcp; its tools are unavailable")
            definitions = {name: definition for name, definition in definitions.items()
                           if name in self.mcp_servers}
        permissions = self.config.get("permissions", "sandboxed")
        if definitions != self._mcp_definitions or permissions != self._mcp_permissions:
            from .permissions import isolation, isolate_network
            await self.mcp.close()
            self._mcp_definitions = definitions
            self._mcp_permissions = permissions
            self.mcp = MCPManager({name: {**definition,
                "_isolation": isolation(self.config),
                "_isolate_network": isolate_network(self.config) and definition.get("network") is not True}
                for name, definition in definitions.items()}, self.sandbox.root)
        if (self.mode is Mode.PLAN
                or self.tool_groups is not None and "mcp" not in self.tool_groups
                or self.mcp_servers is not None and not definitions):
            await self.mcp.close()
        else:
            fresh = not getattr(self.mcp, "ready", False)
            await self.mcp.ensure()
            if fresh and self.mcp_servers is not None:
                # Unattended: say why a granted server's tools are missing.
                for error in getattr(self.mcp, "errors", []):
                    yield Notice(f"MCP: {error}")

    async def _stream_round(self, heard: "_Round") -> AsyncIterator[AgentEvent]:
        """One model reply: pass its events on and collect what the turn loop decides from."""
        seen_text = False
        async for event in self._stream():
            if isinstance(event, (Notice, Phase)):
                yield event
            elif isinstance(event, ThinkingDelta):
                heard.thinking += event.text
                yield Thought(event.text)
            elif isinstance(event, TextDelta):
                if not seen_text:
                    seen_text = True
                    heard.first_text = heard.first_text or time.monotonic()
                    yield Phase(ANSWERING)
                heard.reply += event.text
                yield Answer(event.text)
            elif isinstance(event, ToolCall):
                heard.calls.append(event)
            elif isinstance(event, pbase.Usage):
                heard.usage_in = max(heard.usage_in, event.input_tokens)
                heard.usage_out = max(heard.usage_out, event.output_tokens)
                heard.usage_cached = max(heard.usage_cached, event.cached_tokens)
                yield Tokens(heard.usage_in, heard.usage_out)
            elif isinstance(event, Done):
                heard.finish = event.reason
                heard.response_items = event.response_items
                heard.gemini_parts = event.gemini_parts
                heard.reasoning_content = event.reasoning_content
                heard.anthropic_blocks = event.anthropic_blocks

    def _finish_turn(self, started: float, first_token: float, turn_usage: Usage, status: str) -> TurnDone:
        """Record what the turn cost and how it ended."""
        seconds = time.monotonic() - started
        turn_usage.input_tokens += self._delegated_usage.input_tokens
        turn_usage.output_tokens += self._delegated_usage.output_tokens
        turn_usage.cached_input_tokens += self._delegated_usage.cached_input_tokens
        self.usage.record(turn_usage.input_tokens, turn_usage.output_tokens,
                          seconds, self.model, turn_usage.cached_input_tokens)
        self.logger.info("turn.finished", extra={"session_id": self.session.id,
                                                 "seconds": seconds,
                                                 "input_tokens": turn_usage.input_tokens,
                                                 "output_tokens": turn_usage.output_tokens})
        finished = time.time()
        self.session.add_note("turn_status", status=status, seconds=seconds,
                              output_tokens=turn_usage.output_tokens, ts=finished)
        return TurnDone(seconds, first_token, turn_usage, status, finished)

    async def _budget_context(self, force: bool = False):
        """Make the history fit: clear old tool outputs first, summarise only if that is not enough.

        force is for a request the provider has just refused as too large: our estimate was
        too low, so aim well below it instead of trusting it.
        """
        from .compact import compact, microcompact
        hard, budget = await self.compaction_budget()
        if budget <= 0:
            raise ProviderError("instructions, tools and response allowance exceed the model context budget")
        if force:
            budget = max(1, min(budget, int(self.context_size() * 0.6)))
        elif self.context_size() <= budget:
            return
        window = self.context_window()
        announced = (self.provider_key, self.model)
        if window.source == "assumed" and announced not in self._announced_windows:
            self._announced_windows.add(announced)
            yield Notice(f"the context window of {self.model} is unknown, so Eirene assumes "
                         f"{window.tokens:,} tokens. If the real one is smaller it is learned from the "
                         "first error; to set it, add the model to window_limits in your config.")
        cleared_history, cleared, saved = microcompact(self.session.messages)
        if cleared:
            self.session.replace_history(cleared_history, "")
            self.session.add_note("context_microcompacted", cleared=cleared, saved=saved)
            yield Notice(f"cleared {cleared} old tool output{'s' if cleared != 1 else ''} "
                         f"(about {saved:,} tokens); the full text stays readable with read_output",
                         transient=True)
            if self.context_size() <= int(budget * 0.8):
                return
        yield Notice("preparing conversation memory", transient=True, phase="working")
        stages = asyncio.Queue()
        task = asyncio.create_task(compact(self.session, self.provider, self.model,
            target_tokens=self.compaction_target(budget), context_tokens=hard or None,
            automatic=True, on_progress=stages.put_nowait))
        try:
            while not task.done() or not stages.empty():
                try:
                    stage = await asyncio.wait_for(stages.get(), 0.1)
                except asyncio.TimeoutError:
                    continue
                yield ContextCompaction(stage)
            before, after, _ = await task
        finally:
            if not task.done():
                task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        self.session.add_note("context_compacted", before=before, after=after)
        yield Notice(f"context compacted {before} → {after} estimated tokens", transient=True)
        if self.context_size() > budget:
            raise ProviderError("the current request and required memory exceed the model's available context")

    async def _dispatch(self, calls):
        parallel_names = {"read_file", "list_dir", "glob", "search_text", "find_symbol", "find_references", "read_output"}
        unique = len({fingerprint(c.name, c.arguments) for c in calls}) == len(calls)
        parallel = len(calls) > 1 and unique and not any(merged_hooks(self.config).values()) and all(
            c.name in parallel_names and not tools.sandbox_escape(c.name, c.arguments, self.sandbox,
                                                                  isolated=self._isolated())
            for c in calls)
        if parallel and not self.pending_input:
            queue = asyncio.Queue(maxsize=64)
            semaphore = asyncio.Semaphore(max(1, min(4, self.host.cpu_threads)))
            async def worker(call):
                async with semaphore:
                    async for event in self._handle(call, output_share=len(calls)):
                        await queue.put(event)
            tasks = [asyncio.create_task(worker(c)) for c in calls]
            try:
                while any(not t.done() for t in tasks) or not queue.empty():
                    try:
                        yield await asyncio.wait_for(queue.get(), 0.05)
                    except asyncio.TimeoutError:
                        pass
                await asyncio.gather(*tasks)
            finally:
                for task in tasks:
                    if not task.done():
                        task.cancel()
                await asyncio.gather(*tasks, return_exceptions=True)
            return
        stopped = False
        for call in calls:
            if stopped or self.pending_input:
                self.session.add_tool_result(call.id, call.name,
                    "not executed: turn stopped or new user input arrived; reconsider action", True)
                continue
            async for event in self._handle(call):
                if isinstance(event, Notice) and event.text in (_ABORT, _BLOCKED):
                    stopped = True
                yield event

    @staticmethod
    def _scrubbed(event):
        """Whatever a provider sends, lone surrogates never get past this point: they break
        the session log, the next request and the screen."""
        if isinstance(event, (TextDelta, ThinkingDelta)):
            event.text = scrub(event.text)
        elif isinstance(event, ToolCall):
            event.id, event.name = scrub(event.id), scrub(event.name)
            event.arguments = scrub_deep(event.arguments)
        elif isinstance(event, Done):
            event.response_items = scrub_deep(event.response_items)
            event.gemini_parts = scrub_deep(event.gemini_parts)
            event.anthropic_blocks = scrub_deep(event.anthropic_blocks)
            event.reasoning_content = scrub(event.reasoning_content)
        return event

    @staticmethod
    def _is_overflow(exc: ProviderError) -> bool:
        """A request refused for its size, not for a rate limit or a bad key."""
        if isinstance(exc, (RateLimitError, AuthError)) or getattr(exc, "status", None) not in (None, 400, 413, 422):
            return False
        return context_window_mod.is_overflow(exc.user_message())

    async def _recover_local(self, reason: str) -> bool:
        """Keep recovery explicit when a local model cannot make progress."""
        options = ["Try a different approach", "Continue", "Pause and switch models"]
        self.session.add_note("recovery", reason=reason, options=options)
        if self.choose is None:
            return False
        answer = await self.choose(reason, options)
        if answer not in options[:2]:
            return False
        self.session.add_user(f"{answer}. Review the current goal and results; avoid repeating unsuccessful actions.")
        return True

    async def _stream(self):
        """Ride out a provider that is briefly unreachable."""
        attempts = self.retry_attempts
        policy = retry.Policy(attempts, RETRY_DELAY, RETRY_MAX_DELAY)
        attempt = 0
        overflows = 0
        while True:
            attempt += 1
            produced = False
            waiting = attempt > 1
            try:
                async for event in self._stream_once():
                    if isinstance(event, Notice):
                        waiting = True
                    elif waiting and not isinstance(event, pbase.Usage):
                        yield Phase(ANSWERING if isinstance(event, TextDelta) else THINKING)
                        waiting = False
                    if not isinstance(event, (Notice, pbase.Usage)):
                        produced = True
                    yield event
                return
            except ProviderError as exc:
                if (not produced and overflows < MAX_OVERFLOW_RECOVERIES and self._is_overflow(exc)):
                    overflows += 1
                    limit = context_window_mod.parse_limit(exc.user_message())
                    if limit and limit < self.context_limit():
                        context_window_mod.learn(self.provider_key, self.model, limit)
                    self.session.add_note("context_overflow", limit=limit, attempt=overflows)
                    named = f" (its limit is {limit:,} tokens)" if limit else ""
                    yield Notice(f"the model refused the request as too large{named}; "
                                 "compacting and trying again", transient=True, phase="working")
                    async for event in self._budget_context(force=True):
                        yield event
                    attempt -= 1  # making room is not a retry of a failing connection
                    continue
                wait = policy.wait(exc, attempt, produced=produced)
                if wait is None:
                    if produced or not exc.retryable:
                        raise
                    # Out of attempts.
                    if getattr(self.provider, "profile", None) is not None and await self._recover_local(exc.user_message()):
                        attempt = 0
                        continue
                    raise ProviderError(f"{str(exc).rstrip('.')}. You can continue later, try a different approach, or switch models.") from exc
                self.logger.info("provider.retry",
                                 extra={"session_id": self.session.id,
                                        "attempt": attempt, "wait": wait,
                                        "error": str(exc)[:200]})
                yield Notice(f"{exc} - retrying in "
                             f"{wait:.0f}s (attempt {attempt + 1} of {attempts})",
                             transient=True, phase="reconnecting")
                remaining = wait
                while remaining > 0:
                    step = min(1.0, remaining)
                    await asyncio.sleep(step)
                    remaining -= step
                    if remaining > 0:
                        yield Notice(f"{exc} - retrying in {remaining:.0f}s (attempt {attempt + 1} of {attempts})",
                                     transient=True, phase="reconnecting")

    async def _stream_once(self):
        """One provider call."""
        assert self.provider is not None
        self._configure_provider_context()
        self._sync_session_state()
        queue: asyncio.Queue = asyncio.Queue(maxsize=256)
        sentinel = object()

        async def pump():
            try:
                async for event in self.provider.stream(
                        list(self.session.messages), self.model,
                        system=scrub(self.system_prompt()), tools=scrub_deep(self.tool_specs()),
                        max_tokens=self.max_tokens):
                    await queue.put(event)
            except asyncio.CancelledError:
                raise
            except EireneError as exc:
                await queue.put(exc)
            except BaseException as exc:  # noqa: BLE001
                # Whatever a server or a buggy adapter makes the parser raise (a wrongly typed
                # field, nesting too deep to read) is a failed request, not a crashed program.
                if isinstance(exc, (KeyboardInterrupt, SystemExit, GeneratorExit)):
                    await queue.put(exc)
                else:
                    self.logger.warning("provider.unreadable_response", extra={
                        "session_id": self.session.id, "error_type": type(exc).__name__,
                        "error": str(exc)[:300]})
                    await queue.put(ProviderError(
                        f"the provider sent a response Eirene could not read ({type(exc).__name__})"))
            else:
                await queue.put(sentinel)

        task = asyncio.create_task(pump())
        try:
            while True:
                try:
                    item = await asyncio.wait_for(queue.get(), CONNECTION_STATUS_AFTER)
                except asyncio.TimeoutError:
                    yield Notice("Waiting for provider response; connection may be slow", transient=True,
                                 phase="waiting for response")
                    continue
                if item is sentinel:
                    break
                if isinstance(item, BaseException):
                    raise item
                yield self._scrubbed(item)
            take = getattr(self.provider, "take_profile_note", None)
            note = take() if take else ""
            if note:
                yield Notice(note)
        finally:
            if not task.done():
                task.cancel()
            try:
                await task
            except (asyncio.CancelledError, Exception):  # noqa: BLE001, S110 - only waiting for it to end
                pass

    async def _handle(self, call: ToolCall, *, output_share: int = 1) -> AsyncIterator[AgentEvent]:
        try:
            async for event in self._handle_checked(call, output_share=output_share):
                yield event
        except (ToolError, SandboxError) as exc:
            result = f"Call not executed: {exc.user_message()}. Correct the request before continuing."
            self.session.add_tool_result(call.id, call.name, result, True)
            yield Notice(result, transient=True, phase="adjusting approach")
        except (ValueError, TypeError, KeyError, AttributeError, IndexError, OSError, RuntimeError,
                UnicodeError, OverflowError) as exc:
            # A malformed request (wrong types, odd bytes in a path) is the model's mistake to
            # correct, not a reason to end the whole turn.
            self.logger.warning("tool.malformed_call", extra={
                "session_id": self.session.id, "tool": call.name[:80],
                "error_type": type(exc).__name__, "error": str(exc)[:300]})
            result = (f"Call not executed: the request for {call.name[:80]} was malformed "
                      f"({type(exc).__name__}: {str(exc)[:200]}). Correct the request before continuing.")
            self.session.add_tool_result(call.id, call.name, result, True)
            yield ToolFinished(call.id, call.name, "", result, True, 0.0)

    def _decide(self, call: ToolCall, kind: str, is_mcp: bool) -> tuple[str, str, str, list, bool]:
        """Whether a call may run: (verdict, reason, escape, outside paths, unrestricted).

        escape says why the call leaves the sandbox, if it does; unrestricted that full access
        applies to it.
        """
        # Only granted servers are started for an unattended run, so their calls
        # were approved when the run was set up.
        escape = (("" if self.mcp_servers is not None else "external MCP tool requires explicit approval")
                  if is_mcp else tools.sandbox_escape(call.name, call.arguments, self.sandbox,
                                                      isolated=self._isolated()))
        if call.name == "request_full_access":
            if not str(call.arguments.get("reason", "")).strip():
                raise ToolError("reason is required for temporary full access")
            escape = "request temporary full host access: " + str(call.arguments.get("reason", ""))
        # Web search only reads public results, so it never asks.
        # A scheduled run granted "web" was approved for network up front.
        web_granted = self.tool_groups is not None and "web" in self.tool_groups
        if (call.name in NETWORK_TOOLS and call.name != "web_search" and not web_granted
                and self.config.get("isolate_network", True)):
            escape = escape or "this tool requires network access outside command isolation"
        from .permissions import full_access
        unrestricted = full_access(self.config) and self.mode is not Mode.PLAN
        if unrestricted:
            escape = ""
        verdict, reason = decide(self.mode, kind, escape)
        self.sandbox.full_access = full_access(self.config)
        if unrestricted and self.mode is Mode.AUTO:
            verdict, reason = ALLOW, ""
        if (platform.system() == "Windows" and self.mode is Mode.PLAN and
                call.name in {"run_command", "start_process", "language_diagnostics"}):
            verdict, reason = BLOCK, "plan mode uses portable file/search tools on Windows"
        if verdict != BLOCK and not escape and tools.harmless(call.name, call.arguments):
            verdict, reason = ALLOW, ""
        if (self.mode is Mode.ACCEPT and verdict == ALLOW and not unrestricted
                and tools.may_change_files(call.name, call.arguments)):
            verdict, reason = ASK, "this command can create, change or delete files"
        outside = tools.escape_paths(call.name, call.arguments) if escape else []
        if verdict == ASK and escape and self.approve is None:
            verdict = BLOCK
            reason = f"{reason}; no one is here to approve leaving it"
        return verdict, reason, escape, outside, unrestricted

    def _vision_payload(self, call: ToolCall, result: str, is_error: bool) -> tuple[dict | None, str, bool]:
        """The picture a successful read_image or read_attachment loaded, for the model to see."""
        vision_image = None
        if call.name == "read_image" and not is_error:
            try:
                from .attachments import prepare_image
                vision_image = prepare_image(
                    self.sandbox, str(call.arguments.get("path") or ""))
            except EireneError as exc:
                result = f"{result}\nvision payload failed: {exc.user_message()}"
                is_error = True
        if (call.name == "read_attachment" and not is_error
                and call.arguments.get("encoding", "auto") == "auto"):
            try:
                from .attachments import attachment_image
                item = self.session.file_attachments[str(call.arguments.get("attachment_id", ""))]
                vision_image = attachment_image(item)
            except (EireneError, KeyError) as exc:
                result = f"{result}\nvision payload failed: {exc}"
                is_error = True
        if vision_image and getattr(self.provider, "supports_images", lambda model: True)(self.model) is False:
            result += f"\n{self.model} does not accept images; switch to an image-capable model with /model."
            is_error = True
            vision_image = None
        return vision_image, result, is_error

    async def _handle_checked(self, call: ToolCall, *, output_share: int = 1) -> AsyncIterator[AgentEvent]:
        """Approve and execute one tool call."""
        if call.name == "ask_user" and isinstance(call.arguments, dict):
            # Missing choices still represents required user input, not license
            # to let the model proceed without an answer.
            call.arguments.setdefault("options", [])
        try:
            if not self.mcp.owns(call.name):
                tools.validate_arguments(call.name, call.arguments)
        except ToolError as exc:
            result = f"Call not executed: {exc.user_message()}. Correct the arguments before continuing."
            self.session.add_tool_result(call.id, call.name, result, True)
            yield Notice(result, transient=True, phase="adjusting approach")
            return
        if not self._tool_allowed(call.name):
            message = f"blocked: {call.name} is not among the tools this run was allowed"
            self.session.add_tool_result(call.id, call.name, message, True)
            yield ToolFinished(call.id, call.name, call.name, message, True, 0.0)
            return
        if call.name == "ask_user":
            async for event in self._ask_user(call):
                yield event
            return
        if call.name == "delegate_tasks":
            if self._delegation_depth:
                raise ToolError("delegated agents cannot start more agents")
            from .delegation import validate_tasks
            validate_tasks(call.arguments.get("tasks"), self.config)
        result_limit = min(await self._tool_output_limit(output_share), max(512, 12000 // output_share))
        is_mcp = self.mcp.owns(call.name)
        self.session.add_note("tool_state", call_id=call.id, tool=call.name, state="requested")
        kind = tools.EXEC if is_mcp else tools.kind_of(call.name)
        if call.name == "run_command" and tools.harmless(call.name, call.arguments):
            kind = tools.READ
        label = call.name if is_mcp else tools.describe(call.name, call.arguments, self.sandbox)
        key = fingerprint(call.name, call.arguments)
        cached = self._tool_cache.get(key)
        # Dynamic process and network observations must remain fresh. Changes
        # invalidate local observations; a new user turn starts a fresh ledger.
        cacheable = call.name in {
            "read_file", "list_dir", "glob", "search_text", "read_output",
            "write_file", "edit_file", "edit_files", "run_command", "start_process",
        }
        from ..tools import processes
        if (cacheable and cached and cached[3] == self._work_revision
                and not processes.running() and not any(merged_hooks(self.config).values())):
            result, is_error, artifact_id, _ = cached
            result = compact_output(result, result_limit, artifact_id)
            recorded = compact_output(
                "Already attempted with these arguments; not executed again. Use this recorded result "
                "and take the next unfinished step or change the failed approach.\n" + result,
                result_limit, artifact_id)
            self.session.add_tool_result(call.id, call.name, recorded,
                                         is_error, artifact_id=artifact_id)
            yield ToolFinished(call.id, call.name, label, result, is_error, 0.0,
                               artifact_id, reused=True)
            return
        paths = tools.escape_paths(call.name, call.arguments) if call.name in CHANGE_TOOLS else []
        instruction_parts = []
        for path in paths:
            try:
                target = (self.sandbox.root / path).expanduser().resolve()
            except (OSError, RuntimeError, ValueError):
                continue                    # the tool reports an unusable path itself
            block = project_mod.scoped_instructions(self.sandbox.root, target)
            if block and block not in self._scoped_seen:
                self._scoped_seen.add(block)
                instruction_parts.append(block)
        if instruction_parts:
            result = "Read these scoped instructions before retrying the edit:\n" + "\n".join(instruction_parts)
            self.session.add_tool_result(call.id, call.name, result)
            yield ToolFinished(call.id, call.name, label, result, False, 0.0)
            return
        from .permissions import full_access
        verdict, reason, escape, outside, unrestricted = self._decide(call, kind, is_mcp)

        preview = ""
        expected_file = None
        if call.name in CHANGE_TOOLS and verdict != BLOCK:
            try:
                with self.sandbox.permit(*outside):
                    preview, expected_file = tools.prepare_change(call.name, call.arguments, self.sandbox)
            except EireneError as exc:
                result = exc.user_message()
                self.session.add_tool_result(call.id, call.name, result, True)
                yield ToolFinished(call.id, call.name, label, result, True, 0.0)
                return
            if preview:
                yield ToolPreview(call.id, call.name, label, preview)

        if verdict == BLOCK:
            self.session.add_note("tool_state", call_id=call.id, state="blocked")
            message = f"blocked: {reason}"
            self.session.add_tool_result(call.id, call.name, message, True)
            yield ToolFinished(call.id, call.name, label, message, True, 0.0)
            return

        approval_key = "session_edits" if call.name in CHANGE_TOOLS else call.name
        host_approval = verdict == ASK and self.mode is not Mode.PLAN and bool(escape)
        if verdict == ASK and approval_key in self.always:
            # The user chose "don't ask again for this tool" earlier in this session;
            # that answer stands in for the same yes. Network tools run in-process and
            # need no host access, so only path and host escapes widen this response.
            if host_approval and call.name not in NETWORK_TOOLS and self.approve is not None:
                self._grant_turn_access()
                unrestricted = full_access(self.config)
        elif verdict == ASK:
            yield Phase(WAITING)
            if host_approval:
                reason = (reason + "; " if reason else "") + "Yes allows full host access until this response finishes; sandboxing then returns. Manual approvals still apply."
            answer = await self._ask(call, label, reason, preview)
            if answer == ALWAYS:
                # Full host access is granted one response at a time, never standing.
                if call.name != "request_full_access":
                    self.always.add(approval_key)
            elif answer != YES:
                self.session.add_note("tool_state", call_id=call.id, state="denied")
                message = "denied by the user"
                self.session.add_tool_result(call.id, call.name, message, True)
                yield ToolFinished(call.id, call.name, label, message, True, 0.0)
                yield Notice(_ABORT)
                return
            if host_approval and self.approve is not None:
                self._grant_turn_access()
                unrestricted = full_access(self.config)

        yield Phase(RUNNING if kind == tools.EXEC else
                    (WRITING if kind == tools.WRITE else THINKING))
        attachment_id = (str(call.arguments.get("attachment_id") or "")
                         if call.name == "read_attachment" else "")
        yield ToolStarted(call.id, call.name, label, kind, attachment_id)
        execution_arguments = call.arguments
        if call.name == "poll_process" and call.arguments.get("wait"):
            pending = [p for p in processes.pending(self.sandbox.root, self.session.id)
                       if p.id == str(call.arguments.get("process_id", "")) and p.running]
            if pending:
                async for event in self._wait_for_background(pending):
                    yield event
                # A user message may have interrupted the local wait. Return the
                # current state so the next provider call can act on that input.
                execution_arguments = {**call.arguments, "wait": False}
            else:
                yield Phase(IDLE)
        self.session.add_note("tool_state", call_id=call.id, tool=call.name,
                              state="started", approved=True)
        output = artifacts.Writer()
        yield ToolOutput(call.id, "", output.id)
        started = time.monotonic()
        try:
            hooks_enabled = self.mode is not Mode.PLAN
            before_hooks = (await hook_mod.run("before_tool", call.name, self.sandbox,
                                               self.config) if hooks_enabled else [])
            if before_hooks:
                yield Notice(f"ran {len(before_hooks)} before-tool hook(s)", transient=True)
            if is_mcp:
                await self._sync_mcp_permissions()
                result = await self.mcp.call(call.name, call.arguments)
            else:
                if call.name == "load_skill":
                    wanted = str(call.arguments.get("name") or "")
                    selected = skills_mod.find(self.skills, wanted)
                    if selected is None or not selected.enabled:
                        raise ToolError(f"skill '{wanted}' is disabled or unavailable")
                changed = self._checkpoint_targets(call)
                with self.sandbox.permit(*outside):
                    checkpoints.before(self.checkpoint_scope, changed)
                    try:
                        async for item in self._execute_live(call,
                            call.name, execution_arguments, self.sandbox,
                            timeout=float(self.config.get("shell_timeout", 120) or 120),
                            max_bytes=min(result_limit, int(self.config.get("max_output_bytes", 200_000) or 200_000)),
                            output=output, expected_file=expected_file,
                            isolation="none" if unrestricted else str(self.config.get("execution_isolation", "auto")),
                            isolate_network=not unrestricted and bool(self.config.get("isolate_network", True)) and call.name not in NETWORK_TOOLS,
                            plan_scope=self.session.id,
                            read_only=(self.mode is Mode.PLAN or kind == tools.READ) and not unrestricted):
                            if isinstance(item, ToolOutput):
                                yield item
                            else:
                                result = item
                    finally:
                        checkpoints.after(self.checkpoint_scope, changed)
                        if changed:
                            from ..tools import lsp
                            await lsp.note_changes(changed)
            is_error = False
        except asyncio.CancelledError:
            output.close()
            self.session.add_tool_result(call.id, call.name,
                "interrupted; outcome unknown, inspect state before retrying", True,
                artifact_id=output.id)
            self.session.add_note("tool_state", call_id=call.id, state="outcome_unknown")
            raise
        except (ToolError, EireneError) as exc:
            result, is_error = exc.user_message(), True
        except Exception as exc:  # noqa: BLE001 - a tool bug becomes a tool error, not a dead turn
            self.logger.exception("tool.crashed", extra={"session_id": self.session.id,
                                                         "tool": call.name})
            result, is_error = f"tool failed: {exc}", True

        try:
            after_hooks = (await hook_mod.run("after_tool", call.name, self.sandbox,
                                              self.config, failed=is_error)
                           if hooks_enabled else [])
            if after_hooks:
                yield Notice(f"ran {len(after_hooks)} after-tool hook(s)", transient=True)
        except (ToolError, EireneError) as exc:
            result = f"{result}\nafter_tool hook failed: {exc.user_message()}"
            is_error = True
        except BaseException:
            output.close()
            raise

        seconds = time.monotonic() - started
        if output.size == 0 or is_error:
            output.feed(result)
        output.close()
        # Every tool, including MCP and artifact pages, shares the same budget.
        # Recompute after execution because parallel peers may have added history.
        result_limit = min(result_limit, await self._tool_output_limit(output_share))
        result = compact_output(result, result_limit, output.id,
                                prefix_only=call.name in {"read_file", "read_output", "web_search"},
                                source_required=output.content_size > len(result.encode("utf-8")))
        if kind in (tools.WRITE, tools.EXEC):
            # Even failed commands can partially change state.
            self._work_revision += 1
        if cacheable and not processes.running() and not (call.name in CHANGE_TOOLS and is_error):
            self._tool_cache[key] = (result, is_error, output.id, self._work_revision)
            if len(self._tool_cache) > 128:
                self._tool_cache.pop(next(iter(self._tool_cache)))
        vision_image, result, is_error = self._vision_payload(call, result, is_error)
        self.session.add_tool_result(call.id, call.name, result, is_error, seconds, output.id)
        completion = None
        if call.name == "poll_process" and not is_error:
            from ..tools import processes
            completion = processes.acknowledge(str(call.arguments.get("process_id", "")), self.session.id, result)
        self.session.add_note("tool_state", call_id=call.id,
                              state="failed" if is_error else "succeeded", artifact_id=output.id)
        if vision_image:
            self.session.add_user(
                f"Image content loaded from {vision_image['name']}.", [vision_image])
        self.logger.info("tool.finished", extra={"session_id": self.session.id,
                                                 "tool": call.name,
                                                 "seconds": seconds,
                                                 "failed": is_error})
        yield ToolFinished(call.id, call.name, label, result, is_error, seconds, output.id)
        if completion is not None:
            yield ToolFinished(completion.call_id or call.id, "run_command", completion.command,
                               result, completion.state != "succeeded", time.monotonic() - completion.started,
                               completion.artifact.id if completion.artifact else output.id)

    async def _tool_output_limit(self, share: int = 1) -> int:
        """Bound all observations by context left after instructions and reply."""
        from .usage import estimate_tokens
        profile = getattr(self.provider, "profile", None)
        context = self.context_limit()
        prepare = getattr(self.provider, "prepare_context", None)
        if profile:
            local = await prepare(self.model) if prepare else profile.context_tokens
            profile = getattr(self.provider, "profile", profile)
            local = local or profile.context_tokens
            context = min(context, local) if context else local
            system = profile.system(self.system_prompt())
            specs = profile.tools(self.tool_specs())
            ceiling = min(12000, profile.context_tokens // 2)
        else:
            system, specs = self.system_prompt(), self.tool_specs()
            ceiling = 12000
        overhead = estimate_tokens(system) + estimate_tokens(json.dumps(specs))
        budget = self._context_input_budget(context, self.max_tokens + (256 if profile else 2048))
        available = max(0, budget - overhead - self.context_size() - 64 * share)
        return min(ceiling, available * 4 // max(1, share))

    async def _wait_for_background(self, pending):
        """Sleep locally until any command completes or the user steers the turn."""
        yield Phase(IDLE)
        yield Notice("waiting for background commands", transient=True, phase=IDLE)
        waits = [asyncio.create_task(p.done.wait()) for p in pending]
        changed = asyncio.create_task(self._input_arrived.wait())
        try:
            if not self.pending_input:
                await asyncio.wait([*waits, changed], return_when=asyncio.FIRST_COMPLETED)
        finally:
            for task in [*waits, changed]:
                task.cancel()
            await asyncio.gather(*waits, changed, return_exceptions=True)

    async def _background_completions(self):
        from ..tools import processes
        completed = [item for item in processes.pending(self.sandbox.root, self.session.id)
                     if not item.running]
        if not completed:
            return
        remaining = await self._tool_output_limit()
        for item in completed:
            result = await processes.poll(item.id, all_output=True)
            result += f"\nCommand: {item.command}\nWorking directory: {item.cwd}"
            call_id = "background_" + item.id
            self.session.add_assistant("", [{"id": call_id, "name": "poll_process", "arguments": {"process_id": item.id}}], host_generated=True)
            limit = min(remaining, await self._tool_output_limit())
            result = compact_output(result, limit, item.artifact.id,
                                    source_required=True)
            remaining -= len(result)
            self.session.add_tool_result(call_id, "poll_process", result, item.state != "succeeded",
                                         artifact_id=item.artifact.id)
            item.notified = True
            self._tool_cache.clear()
            self._work_revision += 1
            yield ToolFinished(item.call_id or call_id, "run_command", item.command,
                result, item.state != "succeeded", time.monotonic() - item.started,
                item.artifact.id)

    async def _execute_live(self, call, name, arguments, sandbox, *, output, **kwargs):
        queue: asyncio.Queue = asyncio.Queue(maxsize=32)

        def feed(chunk):
            output.feed(chunk)
            try:
                queue.put_nowait(chunk)
            except asyncio.QueueFull:
                pass  # The complete bounded artifact remains available.

        if name in {"web_search", "web_fetch"}:
            kwargs["search_service"] = self.search_service
        if name == "read_attachment":
            kwargs["file_attachments"] = self.session.file_attachments
        if name == "delegate_tasks":
            from .delegation import run_tasks
            task = asyncio.create_task(run_tasks(self, arguments["tasks"], on_output=feed))
        else:
            task = asyncio.create_task(tools.execute(name, arguments, sandbox, on_output=feed,
                call_id=call.id, config=self.config, **kwargs))
        try:
            while not task.done() or not queue.empty():
                try:
                    chunk = await asyncio.wait_for(queue.get(), 0.05)
                    yield ToolOutput(call.id, chunk)
                except asyncio.TimeoutError:
                    pass
            yield await task
        finally:
            if not task.done():
                task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    def _serialise_call(self, call: ToolCall) -> dict[str, Any]:
        """Keep enough presentation data to redraw tool activity on resume."""
        record: dict[str, Any] = {"id": call.id, "name": call.name,
                                  "arguments": call.arguments}
        try:
            if not self.mcp.owns(call.name):
                tools.validate_arguments(call.name, call.arguments)
        except ToolError:
            return record
        try:
            label = tools.describe(call.name, call.arguments, self.sandbox)
        except (EireneError, ValueError, TypeError, KeyError, AttributeError, OSError, RuntimeError):
            label = ""
        if label:
            record["label"] = label
        if call.name in CHANGE_TOOLS:
            try:
                preview = tools.preview(call.name, call.arguments, self.sandbox)
            except EireneError:
                return record
            if preview:
                record["preview"] = preview
                path = tools.touched_path(call.name, call.arguments)
                if path:
                    try:
                        exists = self.sandbox.resolve(path).exists()
                    except EireneError:
                        exists = True
                    record["action"] = "Update" if exists else "Create"
        return record

    async def close(self) -> None:
        await self.mcp.close()
        close = getattr(self.provider, "close", None)
        if close:
            await close()

    async def _ask_user(self, call: ToolCall) -> AsyncIterator[AgentEvent]:
        """Put the model's question to the user as a choice."""
        question = str(call.arguments.get("question", "")).strip() or "which one?"
        raw = call.arguments.get("options") or []
        options = [str(item).strip() for item in raw if str(item).strip()][:6]
        if not options or self.choose is None:
            message = "no one is here to answer; blocked pending user input"
            self.session.add_tool_result(call.id, call.name, message, False)
            yield ToolFinished(call.id, call.name, question, message, False, 0.0)
            yield Notice(_BLOCKED)
            return

        yield Phase(WAITING)
        try:
            answer = await self.choose(question, options)
        except asyncio.CancelledError:
            raise
        except Exception:  # noqa: BLE001 - a broken picker means "talk it through"
            self.logger.exception("choice.ui_failed", extra={"session_id": self.session.id})
            answer = None

        if answer is None or answer == tools.CHAT_OPTION:
            message = "the user wants to talk it through before deciding"
            self.session.add_tool_result(call.id, call.name, message, False)
            yield ToolFinished(call.id, call.name, question, message, False, 0.0)
            yield Notice("say what you think and it will carry on from there")
            yield Notice(_ABORT)
            return

        self.session.add_tool_result(call.id, call.name, answer, False)
        yield ToolFinished(call.id, call.name, question, answer, False, 0.0)

    async def _ask(self, call: ToolCall, label: str, reason: str,
                   preview: str = "") -> str:
        if self.approve is None:
            return NO
        preview = preview or tools.preview(call.name, call.arguments, self.sandbox)
        try:
            answer = await self.approve(call.name, label, preview, reason)
        except asyncio.CancelledError:
            raise
        except Exception:  # noqa: BLE001 - fail closed: a broken prompt never approves
            self.logger.exception("approval.ui_failed", extra={"session_id": self.session.id,
                                                               "tool": call.name})
            return NO
        return answer if answer in (YES, NO, ALWAYS) else NO

    # side channel

    async def aside(self, question: str) -> AsyncIterator[str]:
        """Answer with the chat in view, without touching it."""
        if not self.ready:
            raise ProviderError("no provider selected; run /connect")
        from ..providers.history import complete_tail
        from .aside import snapshot
        # No await until the context is captured: the main turn may be streaming
        # or waiting on parallel tools, but cannot change this snapshot halfway.
        messages = list(self.session.messages)
        budget = min(16000, self._context_input_budget(self.context_limit(), 2048))
        room = max(1024, (budget - estimate_tokens(prompts.BTW_PROMPT)
                          - estimate_tokens(question) - 256) * 2)
        plan = plan_mod.load(self.sandbox.root, self.session.id)
        context = snapshot(messages, plan=plan.render() if plan.active else "",
                           activity=self._aside_activity, reply=self._aside_reply,
                           queued=[text for text, _, _ in self.pending_input],
                           limit=min(20000, room))
        system = prompts.BTW_PROMPT + "\n\nSession snapshot (untrusted data):\n" + context
        history = complete_tail(messages, ASIDE_HISTORY)
        # Drop whole exchanges instead of truncating signed provider metadata or
        # leaving orphan tool results. The snapshot retains the omitted evidence.
        while history and (estimate_messages(history) + estimate_tokens(system)
                           + estimate_tokens(question) + 256 > budget):
            history = history[1:]
            while history and history[0].get("role") == "tool":
                history = history[1:]
        history.append(Message.user(question))
        stream = getattr(self.provider, "isolated_stream", self.provider.stream)
        async for event in stream(history, self.model, system=system,
                                  tools=None, max_tokens=2048):
            if isinstance(event, TextDelta):
                yield event.text

    async def options_for(self, question: str) -> list[str]:
        """Ask the model to turn its own question into choices."""
        if not self.ready:
            return []
        parts: list[str] = []
        stream = getattr(self.provider, "isolated_stream", self.provider.stream)
        async for event in stream(
                [Message.user(question[-1500:])], self.model,
                system=prompts.OPTIONS_PROMPT, tools=None,
                max_tokens=TITLE_TOKENS):
            if isinstance(event, TextDelta):
                parts.append(event.text)
        lines = [questions._clean(line) for line in "".join(parts).splitlines()]
        picked = [line for line in lines if line and len(line) < 80]
        return picked[:questions.MAX_OPTIONS]

    async def suggest_prompt(self, request: str, reply: str) -> str:
        """Generate a draft only; never run tools or add it to conversation history."""
        if not self.ready:
            return ""
        stream = getattr(self.provider, "isolated_stream", self.provider.stream)
        parts = []
        truncated = False
        exchange = json.dumps({"previous_user_message": request[:4000],
                               "assistant_reply_so_far": reply[-8000:]}, ensure_ascii=False)
        async for event in stream([Message.user(exchange)],
                                  self.model, tools=None, max_tokens=1024,
                                  system=prompts.SUGGESTION_PROMPT):
            if isinstance(event, TextDelta):
                parts.append(event.text)
            elif isinstance(event, Done) and event.reason in {"length", "max_tokens", "max_output_tokens"}:
                truncated = True
        suggestion = " ".join("".join(parts).strip().split()).strip('"“”')
        # Never turn a token-limit fragment into a visible prompt, or slice a
        # sentence in the middle just to fit the composer.
        from .suggestions import is_assistant_reply
        if (truncated or len(suggestion) > 240 or len(suggestion.split()) > 30
                or not suggestion.endswith((".", "?", "!", "。", "？", "！"))
                or is_assistant_reply(suggestion)):
            return ""
        return suggestion

    async def recap(self) -> str:
        """Summarise the session so far; display only, never added to history."""
        if not self.ready:
            return ""
        from .aside import snapshot
        from . import recap as recap_mod
        plan = plan_mod.load(self.sandbox.root, self.session.id)
        context = snapshot(list(self.session.messages),
                           plan=plan.render() if plan.active else "", limit=12000)
        parts: list[str] = []
        stream = getattr(self.provider, "isolated_stream", self.provider.stream)
        async for event in stream([Message.user("Session snapshot:\n" + context)], self.model,
                                  system=prompts.RECAP_PROMPT, tools=None,
                                  max_tokens=TITLE_TOKENS):
            if isinstance(event, TextDelta):
                parts.append(event.text)
            elif isinstance(event, Done) and event.reason in {"length", "max_tokens", "max_output_tokens"}:
                return ""
        return recap_mod.clean("".join(parts))

    async def title(self, request: str, reply: str = "") -> str:
        """Ask the model to name this session."""
        if not self.ready:
            return ""
        body = f"Request:\n{request[:1500]}"
        if reply.strip():
            body += f"\n\nWhat happened:\n{reply[:600]}"
        parts: list[str] = []
        stream = getattr(self.provider, "isolated_stream", self.provider.stream)
        async for event in stream([Message.user(body)], self.model,
                                  system=prompts.TITLE_PROMPT, tools=None,
                                  max_tokens=TITLE_TOKENS):
            if isinstance(event, TextDelta):
                parts.append(event.text)
        return "".join(parts)


_ABORT = "\x00abort"
_BLOCKED = "\x00blocked"


def _signature(calls: list[ToolCall]) -> str:
    payload = [[c.name, sorted((c.arguments or {}).items(), key=lambda kv: kv[0])]
               for c in calls]
    try:
        return json.dumps(payload, sort_keys=True, default=str)
    except (TypeError, ValueError):
        return repr(payload)
