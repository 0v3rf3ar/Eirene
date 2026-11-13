"""Adaptive budgets for local Ollama models."""

from __future__ import annotations

import os
import re
import sys
import dataclasses
from dataclasses import dataclass
from pathlib import Path

from ..core.prompt import TOOL_APPROVAL_GUIDANCE
from . import local_speed
from .local_speed import Speed

TIERS = ("compact", "balanced", "full")
# Tokens of instructions and tool definitions each tier sends with every request,
# measured from the current prompts. The first request pays to read them once; the
# server then keeps them cached while the prompt stays the same.
TIER_PROMPT_TOKENS = {"compact": 2000, "balanced": 3400, "full": 7000}
# The longest an unavoidable first read of that prompt may take.
PREFILL_BUDGET_SECONDS = 20.0
# Slowest writing speed, in tokens per second, that still suits each tier's replies.
MIN_DECODE_TPS = {"balanced": 3.0, "full": 8.0}


COMPACT_TOOLS = {
    "request_full_access",
    "ask_user", "read_file", "list_dir", "glob", "search_text",
    "write_file", "edit_file", "run_command", "web_search", "web_fetch",
    "read_output", "read_attachment", "start_process", "poll_process", "stop_process", "list_processes",
}
PLUGIN_TOOLS = {"load_skill", "load_plugin_resource", "delegate_tasks", "plan_show", "plan_update", "plan_set_status"}
BALANCED_TOOLS = COMPACT_TOOLS | {
    "read_image", "edit_files", "project_info",
    "language_diagnostics", "find_symbol", "find_references",
}


def capability_tier(params: float | None) -> str:
    """The richest prompt a model of this size can follow, whatever the machine."""
    if params is not None and params <= 4.5:
        return "compact"
    if params is not None and params <= 10:
        return "balanced"
    return "full"


def hardware_tier(ram: float, threads: int, vram: float, params_known: bool) -> str:
    """A first guess at what the machine affords, until its speed has been measured."""
    if ram < 12 or threads <= 2 or (not params_known and not vram):
        return "compact"
    if vram < 8 or ram < 24:
        return "balanced"
    return "full"


def speed_tier(speed: Speed, fallback: str) -> str:
    """What the measured speed affords: the richest tier whose prompt reads in time and
    whose replies come fast enough. A speed that was not measured leaves the guess alone."""
    tier = fallback
    if speed.prefill_tps > 0:
        tier = "compact"
        for candidate in ("balanced", "full"):
            if TIER_PROMPT_TOKENS[candidate] / speed.prefill_tps <= PREFILL_BUDGET_SECONDS:
                tier = candidate
    if speed.decode_tps > 0:
        for candidate in ("full", "balanced"):
            if speed.decode_tps < MIN_DECODE_TPS[candidate] and TIERS.index(tier) >= TIERS.index(candidate):
                tier = TIERS[TIERS.index(candidate) - 1]
    return tier


@dataclass
class LocalProfile:
    """What an agent turn may cost on this model and machine.

    The tier is the smallest of three things: what the model can follow (its size),
    what the machine affords (its measured speed, or a hardware guess before there is
    one), and what the user forced with the ``local_profile`` setting (``local_tier`` inside Eirene), which wins over both.
    """

    tier: str
    parameters_b: float | None
    ram_gb: float
    cpu_threads: int
    gpu_vram_gb: float
    prefill_tps: float = 0.0
    decode_tps: float = 0.0
    forced: str = ""

    @classmethod
    def detect(cls, model: str = "") -> "LocalProfile":
        params = parameter_billions(model)
        ram = _ram_gb()
        threads = os.cpu_count() or 1
        vram = _gpu_vram_gb()
        tier = min(capability_tier(params), hardware_tier(ram, threads, vram, params is not None),
                   key=TIERS.index)
        return cls(tier, params, ram, threads, vram)

    def with_model(self, model: str, details: dict | None = None,
                   speed: Speed | None = None) -> "LocalProfile":
        params = _details_parameters(details or {}) or parameter_billions(model)
        label = f"{params:g}b" if params is not None else model
        speed = speed or Speed(self.prefill_tps, self.decode_tps)
        return self.detect(label).tuned(speed, self.forced)

    def tuned(self, speed: Speed | None = None, forced: str | None = None) -> "LocalProfile":
        """The same machine and model with a measured speed and the user's override applied."""
        speed = speed if speed is not None else Speed(self.prefill_tps, self.decode_tps)
        forced = self.forced if forced is None else (forced if forced in TIERS else "")
        guess = min(capability_tier(self.parameters_b),
                    hardware_tier(self.ram_gb, self.cpu_threads, self.gpu_vram_gb,
                                  self.parameters_b is not None), key=TIERS.index)
        tier = guess
        if speed.measured:
            tier = min(capability_tier(self.parameters_b),
                       speed_tier(speed, hardware_tier(self.ram_gb, self.cpu_threads,
                                                       self.gpu_vram_gb, self.parameters_b is not None)),
                       key=TIERS.index)
        return dataclasses.replace(self, tier=forced or tier, prefill_tps=speed.prefill_tps,
                                   decode_tps=speed.decode_tps, forced=forced)

    @property
    def source(self) -> str:
        return "set in config" if self.forced else (
            "measured on this machine" if self.prefill_tps or self.decode_tps else "estimated from hardware")

    def summary(self) -> str:
        speed = ""
        if self.prefill_tps:
            speed += f"reads {self.prefill_tps:.0f} tok/s"
        if self.decode_tps:
            speed += (", " if speed else "") + f"writes {self.decode_tps:.0f} tok/s"
        return f"{self.tier} ({self.source}{'; ' + speed if speed else ''})"

    @property
    def max_tokens(self) -> int:
        return {"compact": 1024, "balanced": 4096, "full": 16384}[self.tier]

    @property
    def max_iterations(self) -> int:
        return {"compact": 5, "balanced": 12, "full": 40}[self.tier]

    @property
    def context_tokens(self) -> int:
        """Window to ask for. A large model pool earns a larger one than the small default."""
        if self.tier != "full":
            return {"compact": 4096, "balanced": 8192}[self.tier]
        pool = self.gpu_vram_gb or self.ram_gb
        return 131_072 if pool >= 128 else 65_536 if pool >= 48 else 32_768

    def tools(self, specs: list[dict] | None) -> list[dict] | None:
        if not specs or self.tier == "full":
            return specs
        allowed = set(COMPACT_TOOLS if self.tier == "compact" else BALANCED_TOOLS)
        # load_plugin_resource is sent only while a plugin is enabled.
        if any(spec.get("name") == "load_plugin_resource" for spec in specs):
            allowed |= PLUGIN_TOOLS
        else:
            # The host only sends load_skill when an enabled skill exists.
            allowed.add("load_skill")
        selected = [spec for spec in specs if spec.get("name") in allowed
                    or str(spec.get("name", "")).startswith("mcp__")]
        if self.tier == "compact":
            # Keep the complete argument contract, but omit repetitive field prose.
            # Do not rewrite external tool schemas or mutate the shared registry.
            def compact_schema(value, property_map=False):
                if isinstance(value, dict):
                    if property_map:
                        return {name: compact_schema(schema) for name, schema in value.items()}
                    maps = {"properties", "patternProperties", "$defs", "definitions"}
                    literals = {"enum", "const", "default", "examples"}
                    return {key: item if key in literals else compact_schema(item, key in maps)
                            for key, item in value.items() if key != "description"}
                if isinstance(value, list):
                    return [compact_schema(item) for item in value]
                return value
            selected = [dict(spec, parameters=compact_schema(spec["parameters"]))
                        if "parameters" in spec and not str(spec.get("name", "")).startswith("mcp__")
                        else spec for spec in selected]
        return selected or None

    def system(self, original: str) -> str:
        if self.tier == "full":
            return original
        sandbox = _field(original, "Sandbox")
        mode_match = re.search(r"^Mode is\s+(.+)$", original, re.MULTILINE)
        mode = mode_match.group(1).strip().rstrip(".") if mode_match else "unknown"
        host = _field(original, "OS")
        commands = (
            "powershell=true: Get-Content -LiteralPath 'file' -TotalCount 40 or -Tail 40; "
            "Select-String | Select-Object -First 20 Path,LineNumber,Line."
            if "windows" in host.lower() else
            "POSIX: sed -n '10,50p' 'file'; tail -n 40 'log'; "
            "rg -n -I -m 20 --max-columns 200 'pattern' 'src/file'. -m is per file."
        )
        selected = _field(original, "Bounded read commands")
        if selected != "unknown":
            commands = selected
        facts = ""
        for label in ("Environment preflight", "Hardware", "Host tools"):
            value = _field(original, label)
            if value != "unknown":
                facts += f"{label}: {value[:240] if label == 'Environment preflight' else value[:160]}\n"
        access = _field(original, "Permissions")
        policy = ("Full access: host files/network/commands allowed; OS privileges apply; manual still asks before changes and commands."
                  if access.startswith("full-access") and mode != "plan" else
                  "Sandboxed: host approval or request_full_access grants access for this response; plan: reads only.")
        base = f"""You are Eirene. Use tools; be concise.
Sandbox: {sandbox}
OS: {host}
Mode: {mode}
{facts}{policy}
{TOOL_APPROVAL_GUIDANCE}
Use preflight; probe unknown tools read-only. Never guess package managers.
Focus tools; don't repeat calls.
Edits: any size; exact unique text, no line numbers. write_file for rewrites.
Reads: pattern/context, tail, offset/limit, byte_offset.
Quote paths; keep errors/exit status.
Set timeout: 30 reads, 300 tests, 600 builds; no interactive commands.
{commands}
Partial output: read_output limit=1024; next_offset as offset.
Search literals/filenames; batch reads.
poll_process wait=true when idle; never restart running work.
Research: web_search; use passages; cite URLs.
"""
        if self.tier == "balanced":
            base += ("Prefer targeted reads and searches. Batch independent work. "
                     "After edits, run the narrowest useful verification. Ask through "
                     "ask_user only when a decision is essential.\n")
        # Shorten generic host prose, never discard the user's active command,
        # enabled skill routes, agent profiles or MCP instructions.
        markers = ("Available skills (", "Current command instructions:",
                   "Plugin lifecycle instructions (", "Plugin host tools:", "MCP server instructions:")
        matches = [original.find(marker) for marker in markers if marker in original]
        if matches:
            base += "\n" + original[min(matches):].strip()
        return base

    @property
    def description(self) -> str:
        size = f", {self.parameters_b:g}B" if self.parameters_b is not None else ""
        gpu = f", {self.gpu_vram_gb:.0f}GB VRAM" if self.gpu_vram_gb else ", CPU"
        return f"{self.tier}{size}{gpu}, {self.ram_gb:.0f}GB RAM"


class Measured:
    """For a local provider: learn the machine's speed from its replies and report tier changes."""

    _profile_note = ""

    def observe_speed(self, model: str, *, prefill_tokens: int = 0, prefill_seconds: float = 0.0,
                      decode_tokens: int = 0, decode_seconds: float = 0.0) -> None:
        profile = getattr(self, "profile", None)
        if profile is None or not model:
            return
        before = local_speed.load(self.name, model)
        speed = local_speed.record(self.name, model, prefill_tokens=prefill_tokens,
                                   prefill_seconds=prefill_seconds, decode_tokens=decode_tokens,
                                   decode_seconds=decode_seconds)
        if speed == before:
            return
        after = profile.tuned(speed)
        self.profile = after
        if after.tier != profile.tier and not after.forced:
            self._profile_note = (f"local model profile: {profile.tier} -> {after.summary()}. "
                                  "Set local_profile in the config (context section) to choose one yourself.")

    def take_profile_note(self) -> str:
        """The one-time notice for a tier change, or an empty string."""
        note, self._profile_note = self._profile_note, ""
        return note


def parameter_billions(model: str) -> float | None:
    matches = re.findall(r"(?:^|[:_-])(\d+(?:\.\d+)?)b(?:$|[:_-])", model.lower())
    return float(matches[-1]) if matches else None


def _details_parameters(details: dict) -> float | None:
    value = str(details.get("parameter_size") or "")
    match = re.search(r"(\d+(?:\.\d+)?)\s*[bB]", value)
    return float(match.group(1)) if match else None


def _ram_gb() -> float:
    # Linux exposes the clearest value here and containers may deliberately
    # present a constrained total, so prefer it when available.
    try:
        text = Path("/proc/meminfo").read_text(encoding="utf-8")
        match = re.search(r"^MemTotal:\s+(\d+)\s+kB", text, re.MULTILINE)
        if match:
            return int(match.group(1)) / 1024 / 1024
    except OSError:
        pass
    # macOS and other POSIX systems expose physical pages through sysconf.
    try:
        pages = int(os.sysconf("SC_PHYS_PAGES"))
        page_size = int(os.sysconf("SC_PAGE_SIZE"))
        if pages > 0 and page_size > 0:
            return pages * page_size / 1024 ** 3
    except (AttributeError, OSError, TypeError, ValueError):
        pass
    # Windows has no os.sysconf; GlobalMemoryStatusEx is available from XP on.
    if os.name == "nt":
        try:
            import ctypes

            class MemoryStatus(ctypes.Structure):
                _fields_ = [("length", ctypes.c_ulong), ("load", ctypes.c_ulong),
                            ("total_physical", ctypes.c_ulonglong),
                            ("available_physical", ctypes.c_ulonglong),
                            ("total_page_file", ctypes.c_ulonglong),
                            ("available_page_file", ctypes.c_ulonglong),
                            ("total_virtual", ctypes.c_ulonglong),
                            ("available_virtual", ctypes.c_ulonglong),
                            ("available_extended_virtual", ctypes.c_ulonglong)]

            status = MemoryStatus()
            status.length = ctypes.sizeof(status)
            if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
                return status.total_physical / 1024 ** 3
        except (AttributeError, OSError, ValueError):
            pass
    return 8.0


def _gpu_vram_gb() -> float:
    totals = []
    for path in Path("/sys/class/drm").glob("card*/device/mem_info_vram_total"):
        try:
            totals.append(int(path.read_text().strip()))
        except (OSError, ValueError):
            pass
    if totals:
        return max(totals) / 1024 ** 3
    # NVIDIA does not expose VRAM through a stable text file. Presence is enough
    # to avoid calling an external probe; use a conservative mid-range estimate.
    if Path("/proc/driver/nvidia/gpus").exists():
        return 8.0
    # Apple Silicon uses unified memory rather than dedicated VRAM. Treat half
    # of physical RAM as the conservative usable graphics/model budget.
    if sys.platform == "darwin" and platform_machine() == "arm64":
        return _ram_gb() / 2
    return 0.0


def platform_machine() -> str:
    """Small seam for platform tests without importing a heavyweight probe."""
    import platform
    return platform.machine().lower()


def _field(text: str, name: str) -> str:
    match = re.search(rf"^{re.escape(name)}:\s*(.+)$", text, re.MULTILINE)
    return match.group(1).strip() if match else "unknown"
