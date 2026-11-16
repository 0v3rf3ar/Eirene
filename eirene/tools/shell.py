"""Cross-platform command execution that always terminates."""

from __future__ import annotations

import asyncio
import math
import os
import re
import shlex
import shutil
import signal
import subprocess
import uuid
from dataclasses import dataclass
from pathlib import Path
from typing import Callable

from ..core.errors import ToolError
from ..core.subprocesses import external_environment
from . import activity

IS_WINDOWS = os.name == "nt"
DEFAULT_TIMEOUT = 120
MAX_TIMEOUT = 86_400
DEFAULT_MAX_BYTES = 200_000
DEFAULT_STALL = 0

# Commands that never exit on their own.
BLOCKED: dict[str, str] = {
    "top": "runs forever; use 'ps aux' or 'top -b -n 1'",
    "htop": "interactive; use 'ps aux'",
    "btop": "interactive; use 'ps aux'",
    "less": "pager waits for input; pipe to 'cat' or use 'head'",
    "more": "pager waits for input; use 'head'",
    "vi": "interactive editor; edit files with the file tools",
    "vim": "interactive editor; edit files with the file tools",
    "nvim": "interactive editor; edit files with the file tools",
    "nano": "interactive editor; edit files with the file tools",
    "emacs": "interactive editor; edit files with the file tools",
    "watch": "repeats forever; run the inner command once",
    "tmux": "starts a persistent session",
    "screen": "starts a persistent session",
    "man": "pager waits for input; use '--help'",
    "telnet": "interactive session",
    "ftp": "interactive session",
    "mysql": "interactive shell; pass -e 'QUERY'",
    "psql": "interactive shell; pass -c 'QUERY'",
    "sqlite3": "interactive shell; pass the SQL as an argument",
    "irb": "interactive shell",
    "node": "bare 'node' opens a REPL; pass a script",
    "python": "bare 'python' opens a REPL; pass a script or -c",
    "python3": "bare 'python3' opens a REPL; pass a script or -c",
    "ipython": "interactive shell",
    "bash": "bare 'bash' opens a shell; pass -c 'command'",
    "sh": "bare 'sh' opens a shell; pass -c 'command'",
    "zsh": "bare 'zsh' opens a shell; pass -c 'command'",
    "fish": "bare 'fish' opens a shell; pass -c 'command'",
    "pwsh": "bare 'pwsh' opens a shell; pass -Command",
    "powershell": "bare 'powershell' opens a shell; pass -Command",
    "gdb": "interactive debugger; pass -batch",
    "pdb": "interactive debugger",
}

# Commands needing a flag to be non-interactive.
CONDITIONAL: dict[str, tuple[Callable[[list[str]], bool], str]] = {
    "ping": (lambda a: any(x == "-c" or x.startswith("-n") for x in a),
             "add '-c 4' (or '-n 4' on Windows) so it stops"),
    "sudo": (lambda a: "-n" in a, "add '-n'; it cannot prompt for a password here"),
    "ssh": (lambda a: any("BatchMode=yes" in x for x in a),
            "add '-o BatchMode=yes'; it cannot answer prompts"),
    "tail": (lambda a: not any(x == "-f" or x == "-F" or x.startswith("--follow") for x in a),
             "'-f' follows forever; drop it"),
    "journalctl": (lambda a: not any(x in ("-f", "--follow") for x in a),
                   "'-f' follows forever; use '-n 200' instead"),
    "docker": (lambda a: not (a[:1] == ["attach"] or (a[:1] == ["logs"] and "-f" in a)),
               "that form follows forever; drop '-f' or use 'logs --tail'"),
    "kubectl": (lambda a: not (a[:1] == ["logs"] and ("-f" in a or "--follow" in a)),
                "'-f' follows forever; use '--tail'"),
}

SPLIT_OPS = re.compile(r"\|\||&&|[|;&]")

# Read-only commands that change nothing, so they need no approval.
SAFE: dict[str, Callable[[list[str]], bool] | None] = {
    # posix
    "ls": None, "cat": None, "pwd": None, "cd": None, "echo": None,
    "head": None, "wc": None, "stat": None, "file": None, "du": None,
    "df": None, "date": None, "whoami": None, "id": None, "uname": None,
    "hostname": None, "which": None, "whereis": None, "type": None,
    "tree": None, "basename": None, "dirname": None, "realpath": None,
    "readlink": None, "diff": None, "cmp": None, "sort": None, "uniq": None,
    "cut": None, "column": None, "nl": None, "rev": None, "seq": None,
    "printf": None, "env": None, "printenv": None, "locale": None,
    "ps": None, "free": None, "uptime": None, "lscpu": None, "lsblk": None,
    "groups": None, "users": None, "w": None, "who": None, "arch": None,
    "grep": None, "egrep": None, "fgrep": None, "rg": None, "ag": None,
    "ack": None,
    "tail": lambda args: not any(a in ("-f", "-F") or a.startswith("--follow")
                                 for a in args),
    "find": lambda args: not any(a in ("-delete", "-exec", "-execdir", "-ok",
                                       "-okdir", "-fprint", "-fls") for a in args),
    "ping": lambda args: any(a == "-c" or a.startswith("-n") for a in args),
    "git": lambda args: bool(args) and args[0] in (
        "status", "log", "diff", "show", "branch", "remote", "describe",
        "rev-parse", "ls-files", "blame", "shortlog", "tag", "config"),
    "docker": lambda args: bool(args) and args[0] in ("ps", "images", "version"),
    "kubectl": lambda args: bool(args) and args[0] in ("get", "describe", "version"),
    "systemctl": lambda args: bool(args) and args[0] in (
        "status", "list-units", "list-timers", "is-active", "is-enabled", "cat"),
    "journalctl": lambda args: not any(a in ("-f", "--follow") for a in args),
    # windows
    "dir": None, "where": None, "ver": None, "vol": None, "tasklist": None,
    "systeminfo": None, "findstr": None, "chcp": None, "getmac": None,
    "driverquery": None, "netstat": None,
    "ipconfig": lambda args: not any(a.lower() in ("/release", "/renew",
                                                   "/flushdns") for a in args),
}

# Read-only PowerShell cmdlets and their default aliases, lower case. Cmdlets that
# write files, run code or change state (Out-File, Set-*, Invoke-*, Start-*, Import-*)
# are absent; so is Out-Host, whose -Paging waits for a key.
POWERSHELL_SAFE = frozenset({
    "get-childitem", "gci", "get-content", "gc", "type", "get-item", "gi",
    "get-itemproperty", "gp", "get-itempropertyvalue", "gpv", "get-location", "gl",
    "test-path", "resolve-path", "rvpa", "split-path", "join-path", "convert-path", "cvpa",
    "select-string", "sls", "select-object", "select", "where-object", "where", "?",
    "foreach-object", "foreach", "%", "sort-object", "group-object", "group",
    "measure-object", "measure", "compare-object", "compare", "get-unique", "gu",
    "format-table", "ft", "format-list", "fl", "format-wide", "fw", "out-string", "out-null",
    "write-output", "write", "write-host", "get-command", "gcm", "get-alias", "gal",
    "get-variable", "gv", "get-member", "gm", "get-module", "gmo", "get-psdrive", "gdr",
    "get-psprovider", "get-host", "get-culture", "get-uiculture", "get-timezone",
    "get-date", "get-random", "get-filehash", "get-acl", "get-process", "gps",
    "get-service", "gsv", "get-computerinfo", "get-ciminstance", "gcim", "get-wmiobject",
    "gwmi", "get-netipaddress", "get-netadapter", "get-volume", "get-disk",
    "get-physicaldisk", "get-hotfix", "get-winevent", "get-executionpolicy", "get-uptime",
    "convertfrom-json", "convertto-json", "convertfrom-csv", "convertto-csv",
    "convertfrom-stringdata",
})
# Cmdlets that take a script block; ForEach-Object may take only a block, since
# "ForEach-Object Delete" calls that method on every file.
POWERSHELL_BLOCKS = frozenset({"where-object", "where", "?", "foreach-object", "foreach", "%",
                               "sort-object", "group-object", "group", "measure-object", "measure"})
_POWERSHELL_EACH = frozenset({"foreach-object", "foreach", "%"})
_POWERSHELL_STRING = re.compile(r"'(?:[^']|'')*'|\"(?:[^\"`$]|\"\")*\"|\"(?:[^\"`]|\"\")*\"")
# What a read-only script block may hold: variables and properties, operators,
# numbers and strings. A bare word there would be a command.
_POWERSHELL_VALUE = re.compile(r"!?\$[\w:.?]*|-\w+|!|\d[\w.]*|\x00")
# Output discarded or merged, which writes no file.
_NULL_REDIRECT = re.compile(r"(?:(?<=\s)|^)(?:[1-6*]?>\s*(?:\$null|/dev/null|nul)|[2-6*]>&[12])(?=\s|$|[|;])",
                            re.IGNORECASE)

# Shell syntax that could write or run something else.
UNSAFE_SYNTAX = (">", "$(", "`", "${", "\n")


def is_safe(command: str) -> bool:
    """True when a command only reads."""
    text = (command or "").strip()
    if not text or len(text) > 2000:
        return False
    text = _NULL_REDIRECT.sub(" ", text)
    if "<<" not in text:
        # Separate statements, as in a PowerShell script; heredoc bodies are data.
        text = re.sub(r"\r?\n", ";", text)
    if any(token in text for token in UNSAFE_SYNTAX):
        return False
    if screen(text):
        return False
    segments = SPLIT_OPS.split(text)
    return bool(segments) and all(_safe_segment(part) for part in segments)


def _safe_segment(segment: str) -> bool:
    if not segment.strip():
        return True  # An empty statement, such as a script's blank line.
    tokens = _tokenize(segment)
    if not tokens:
        return False
    first = segment.split()[0].lower()
    # PowerShell names collide with POSIX ones (write, select, group), and "$x args" is a
    # command in POSIX shells: this reading applies only where PowerShell is the shell.
    if IS_WINDOWS and first not in SAFE and (first in POWERSHELL_SAFE or first.startswith("$")):
        return _powershell_safe(segment)
    name = Path(tokens[0].strip("'\"")).name.lower()
    if name.endswith(".exe"):
        name = name[:-4]
    if name not in SAFE:
        return False
    # Never classify a caller-supplied executable by basename alone.
    if tokens[0] != name or name in {"env", "uniq", "date", "hostname", "chcp"}:
        return False
    if name == "sort":
        return not any(a.startswith(("-o", "--output", "--compress-program"))
                       or (a.startswith("-") and not a.startswith("--") and "o" in a)
                       for a in tokens[1:])
    if name == "git":
        args = tokens[1:]
        return bool(args) and args[0] in {"status", "log", "diff", "show", "describe",
                                         "rev-parse", "ls-files", "blame", "shortlog"} and not any(
            a.startswith(("--output", "--ext-diff", "--textconv")) for a in args)
    if name == "find" and any(a.startswith(("-fprint", "-fprintf", "-fls")) for a in tokens[1:]):
        return False
    check = SAFE[name]
    if check is None:
        return True
    try:
        return bool(check(tokens[1:]))
    except (IndexError, TypeError):
        return False

def _powershell_safe(segment: str) -> bool:
    """A read-only cmdlet or expression whose arguments cannot run anything."""
    text = _POWERSHELL_STRING.sub(" \x00 ", segment)
    # Strings are literal or only expand variables ("$(" was refused already).
    # Outside them, parentheses, [Type]::Method, @() and assignments could run code.
    if any(char in text for char in "'\"()[]@="):
        return False
    blocks = re.findall(r"\{([^{}]*)\}", text)
    outside = re.sub(r"\{[^{}]*\}", " \x01 ", text)
    if "{" in outside or "}" in outside:
        return False
    words = outside.split()
    name = words[0].lower()
    if name.startswith("$"):
        return not blocks and all(_POWERSHELL_VALUE.fullmatch(word) or word == "," for word in words)
    if blocks and name not in POWERSHELL_BLOCKS:
        return False
    if any(not _POWERSHELL_VALUE.fullmatch(word) for block in blocks for word in block.replace(",", " ").split()):
        return False
    if name in _POWERSHELL_EACH:
        return all(word == "\x01" or word.startswith("-") for word in words[1:])
    return True


NONINTERACTIVE_ENV = {
    "GIT_TERMINAL_PROMPT": "0",
    "GIT_PAGER": "cat",
    "PAGER": "cat",
    "LESS": "-FRX",
    "PIP_NO_INPUT": "1",
    "PYTHONUNBUFFERED": "1",
    "DEBIAN_FRONTEND": "noninteractive",
    "CI": "1",
    "TERM": "dumb",
    "NPM_CONFIG_YES": "true",
    "COMPOSER_NO_INTERACTION": "1",
}


@dataclass
class ShellResult:
    """Outcome of one command."""

    command: str
    exit_code: int | None
    output: str
    duration: float
    timed_out: bool = False
    truncated: bool = False
    refused: str = ""
    stalled: bool = False
    process_id: str = ""
    artifact_id: str = ""
    state: str = ""

    @property
    def ok(self) -> bool:
        return self.exit_code == 0 and not self.process_id and not self.timed_out and not self.refused and self.state not in {"cancelled", "failed"}

    def summary(self) -> str:
        if self.process_id:
            return (f"Still running as managed process {self.process_id}. It has not finished. "
                    "Continue independent work if any remains. Otherwise use poll_process wait=true or end your response to idle locally. Completion, output and exit code will be delivered automatically; do not poll repeatedly or restart this command.\n"
                    + self.output).rstrip()
        if self.refused:
            return f"refused: {self.refused}"
        if self.stalled:
            return (f"stuck: no output for {self.duration:.0f}s, so it was killed\n"
                    f"{self.output}".rstrip())
        if self.timed_out:
            return (f"timed out after {self.duration:.0f}s and was killed\n"
                    f"{self.output}".rstrip())
        head = self.output.rstrip()
        if self.exit_code == 0:
            return head or "(no output)"
        return f"exit {self.exit_code}\n{head}".rstrip()


@dataclass
class ActiveCommand:
    """A foreground command that has not finished yet."""

    id: str
    command: str
    cwd: Path
    task: asyncio.Task | None
    process: asyncio.subprocess.Process | None = None


_active: dict[str, ActiveCommand] = {}


def active() -> list[tuple[str, str]]:
    """Return stable labels and IDs for foreground commands."""
    return [(f"{item.id}  {item.command}", item.id) for item in _active.values()]


async def stop_active(command_id: str) -> str:
    """Stop a currently executing foreground command."""
    item = _active.get(command_id.strip())
    if item is None:
        raise ToolError(f"no running command '{command_id}'")
    for _ in range(100):
        if item.process is not None or command_id not in _active:
            break
        await asyncio.sleep(0)
    if item.process is not None and item.process.returncode is None:
        await _kill_tree(item.process)
    elif item.task is not None and not item.task.done():
        item.task.cancel()
    return f"stopped {item.id}"


def screen(command: str, *, persistent: bool = False) -> str:
    """Return a refusal reason, or empty."""
    text = command.strip()
    if not text:
        return "empty command"
    for segment in SPLIT_OPS.split(text):
        reason = _screen_segment(segment, persistent=persistent)
        if reason:
            return reason
    return ""


def _screen_segment(segment: str, *, persistent: bool = False) -> str:
    tokens = _tokenize(segment)
    while tokens and ("=" in tokens[0] and not tokens[0].startswith("-")):
        tokens = tokens[1:]
    while tokens and tokens[0] in ("env", "command", "exec", "nohup", "time", "nice"):
        tokens = tokens[1:]
    if not tokens:
        return ""
    name = Path(tokens[0].strip("'\"")).name.lower()
    if IS_WINDOWS and name.endswith(".exe"):
        name = name[:-4]
    args = tokens[1:]
    if name in BLOCKED:
        if persistent and name in ("watch", "tail", "top", "htop", "btop"):
            return ""
        if name in ("python", "python3", "node", "sh", "bash", "zsh",
                    "fish", "pwsh", "powershell") and args:
            return ""
        return f"'{name}' {BLOCKED[name]}"
    if name in CONDITIONAL:
        if persistent and name in ("tail", "journalctl"):
            return ""
        predicate, hint = CONDITIONAL[name]
        try:
            if not predicate(args):
                return f"'{name}' {hint}"
        except (IndexError, TypeError):
            return ""
    return ""


def _tokenize(segment: str) -> list[str]:
    try:
        return shlex.split(segment, posix=not IS_WINDOWS)
    except ValueError:
        return segment.split()


def _child_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = external_environment()
    env.update(NONINTERACTIVE_ENV)
    env.pop("EIRENE_HOME", None)
    if extra:
        env.update({str(k): str(v) for k, v in extra.items()})
    return env


def _spawn_kwargs() -> dict:
    if IS_WINDOWS:
        return {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP | 0x00000004}
    return {"start_new_session": True}


async def _kill_tree(process: asyncio.subprocess.Process) -> None:
    await _terminate_tree(process)

async def _terminate_tree(process: asyncio.subprocess.Process) -> None:
    """Kill the process and its children."""
    if IS_WINDOWS:
        job = getattr(process, "_eirene_job", None)
        if job is not None:
            job.terminate()
        elif process.returncode is None:
            process.kill()
    else:
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        # Always escalate the group, even if its shell exited before its children.
        try:
            await asyncio.wait_for(process.wait(), timeout=1)
        except asyncio.TimeoutError:
            pass
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    try:
        await asyncio.wait_for(process.wait(), timeout=2)
    except asyncio.TimeoutError:
        pass


def _clamp_timeout(value: float | None) -> float:
    if not value or not math.isfinite(value) or value <= 0:
        return DEFAULT_TIMEOUT
    return min(float(value), MAX_TIMEOUT)


def command_timeout(command: str, fallback: float | None = None) -> float:
    """Conservative defaults; explicit tool timeouts always take precedence."""
    words = _tokenize(command)
    names = {Path(word).name for word in words}
    if names & {"pytest", "cargo", "make", "cmake", "ninja", "npm", "pnpm", "yarn", "pip", "pip3", "go"}:
        return max(_clamp_timeout(fallback), 600 if names & {"make", "cmake", "ninja", "build"} else 300)
    if is_safe(command):
        return min(_clamp_timeout(fallback), 30)
    return _clamp_timeout(fallback)


class _Capture:
    """Bounded output buffer keeping head and tail."""

    def __init__(self, limit: int):
        self.limit = max(128, min(int(limit), DEFAULT_MAX_BYTES))
        self.head = bytearray()
        self.tail = bytearray()
        self.total = 0

    def feed(self, chunk: bytes) -> None:
        self.total += len(chunk)
        room = self.limit // 2 - len(self.head)
        if room > 0:
            take = chunk[:room]
            self.head += take
            chunk = chunk[len(take):]
        if not chunk:
            return
        self.tail += chunk
        excess = len(self.tail) - self.limit // 2
        if excess > 0:
            del self.tail[:excess]

    @property
    def truncated(self) -> bool:
        return self.total > len(self.head) + len(self.tail)

    def text(self) -> str:
        head = self.head.decode("utf-8", "replace")
        tail = self.tail.decode("utf-8", "replace")
        if not self.truncated:
            return plain_clixml(head + tail)
        skipped = self.total - len(self.head) - len(self.tail)
        return plain_clixml(f"{head}\n… {skipped} bytes omitted …\n{tail}")


_CLIXML = re.compile(r"#< CLIXML\s*<Objs\b.*?(?:</Objs>|\Z)", re.DOTALL)
_CLIXML_TEXT = re.compile(r'<S S="(?:Error|Warning|warning|error)">(.*?)</S>', re.DOTALL)


def plain_clixml(text: str) -> str:
    """PowerShell's serialized error stream as the plain message it wraps.

    A script PowerShell cannot even parse fails before any of our own error handling runs,
    and Windows PowerShell then writes the error as CLIXML. Nobody should have to read that.
    """
    if "#< CLIXML" not in text:
        return text

    def unwrap(match: re.Match) -> str:
        import html
        parts = _CLIXML_TEXT.findall(match.group(0))
        message = html.unescape("".join(parts))
        message = re.sub(r"_x([0-9A-Fa-f]{4})_", lambda m: chr(int(m.group(1), 16)), message)
        return message.replace("\r\n", "\n").strip() + "\n"
    return _CLIXML.sub(unwrap, text)


async def run(command: str, cwd: Path, *, timeout: float | None = None,
              max_bytes: int = DEFAULT_MAX_BYTES,
              on_output: Callable[[str], None] | None = None,
              env: dict[str, str] | None = None, powershell: bool = False,
              allow_blocked: bool = False, stall: float = DEFAULT_STALL,
              pty: bool = False, isolation: str = "none", isolate_network: bool = False,
              read_paths=(), write_paths=(), read_only: bool = False,
              input_text: str | None = None, yield_after: float | None = None,
              wait_when_new: bool = False,
              shell_name: str = "auto", execution: str = "auto", argv=None, owner="", call_id="", sandbox_root=None, default_timeout=None) -> ShellResult:
    """Run once; presentation handoff never changes process or output ownership."""
    from . import processes
    if not allow_blocked:
        reason = screen(command)
        if reason:
            return ShellResult(command, None, "", 0, refused=reason, state="refused")
    limit = _clamp_timeout(timeout) if timeout is not None else command_timeout(command, default_timeout)
    sample = processes.estimate(command, cwd, shell_name)
    if timeout is None and sample is not None:
        limit = min(MAX_TIMEOUT, max(limit, sample * 3))
    immediate = execution == "background" or (yield_after is not None and
                (sample > yield_after if sample is not None else not (wait_when_new or is_safe(command))))
    command_id = uuid.uuid4().hex[:10]
    active_item = ActiveCommand(command_id, command, cwd, asyncio.current_task())
    _active[command_id] = active_item
    activity.changed()
    item = None
    try:
        item = await processes.launch(command, cwd, timeout=limit,
            background=immediate, max_bytes=max_bytes, on_output=on_output,
            input_text=input_text, pty=pty, powershell=powershell,
            shell_name=shell_name, isolation=isolation, isolate_network=isolate_network,
            read_paths=read_paths, write_paths=write_paths, read_only=read_only,
            env=env, stall=stall, argv=argv, owner=owner, call_id=call_id, sandbox_root=sandbox_root)
        active_item.process = item.process
        if not immediate:
            if yield_after is None:
                await item.done.wait()
            else:
                try:
                    await asyncio.wait_for(item.done.wait(), min(yield_after, limit))
                except asyncio.TimeoutError:
                    processes.background(item)
        if item.running:
            processes.background(item)
        elapsed = asyncio.get_running_loop().time() - item.started
        return ShellResult(command, item.exit_code, item.capture.text(), elapsed,
            timed_out=item.state == "timed_out", truncated=item.capture.truncated,
            stalled=bool(stall and item.state == "timed_out" and elapsed < limit),
            process_id=item.id if item.running else "", artifact_id=item.artifact.id,
            state=item.state)
    except asyncio.CancelledError:
        if item:
            await processes.stop(item.id)
        raise
    except asyncio.TimeoutError:
        return ShellResult(command, None, "process startup exceeded its deadline", limit,
                           timed_out=True, state="timed_out")
    except (OSError, ValueError) as exc:
        raise ToolError(f"cannot start command: {exc}") from exc
    finally:
        _active.pop(command_id, None)
        activity.changed()


async def _start(command: str, cwd: Path, env: dict[str, str] | None,
                 powershell: bool, *, stdin=subprocess.DEVNULL,
                 isolation: str = "none",
                 isolate_network: bool = False, read_paths=(), write_paths=(),
                 read_only: bool = False, shell_name: str = "auto", argv=None, sandbox_root=None,
                 input_text=None) -> asyncio.subprocess.Process:
    selected = select_shell(shell_name, powershell=powershell)
    kwargs = dict(cwd=str(cwd), env=_child_env(env), stdin=stdin,
                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT, **_spawn_kwargs())
    if argv is not None:
        launch_argv = argv
    elif selected in {"powershell", "pwsh"}:
        import base64
        executable = shutil.which("pwsh") or shutil.which("powershell")
        # Windows PowerShell serializes progress and errors as CLIXML on a redirected
        # stderr; keep both out of the merged output and report errors as text.
        # Cmdlet errors stop the script, but a global 'Stop' would also abort on any
        # native stderr line (git hints) once 2>&1 wraps it; native lines stay verbatim.
        # An AppContainer cannot open the volume root, so PowerShell falls back to C:\
        # and denies every relative path; reach the workspace through its own drive.
        script = ("$ErrorActionPreference='Continue'; $PSDefaultParameterValues['*:ErrorAction']='Stop'; "
                  "$ProgressPreference='SilentlyContinue'; "
                  "[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false); "
                  "if ((Get-Location).ProviderPath -ne [Environment]::CurrentDirectory) { "
                  "$null = New-PSDrive -Name Workspace -PSProvider FileSystem "
                  "-Root ([Environment]::CurrentDirectory) -Scope Global; Set-Location Workspace:\\ }; "
                  "$global:LASTEXITCODE=0; $failed=$false; try { & {\n" + command +
                  "\n} 2>&1 | ForEach-Object { if ($_ -isnot [System.Management.Automation.ErrorRecord]) { $_ } "
                  "elseif ($_.FullyQualifiedErrorId -like 'NativeCommandError*') { $_.Exception.Message } "
                  "else { $failed=$true; $_ | Out-String -Width 4096 } } | Out-String -Stream -Width 4096 } "
                  "catch { [Console]::Out.Write(($_ | Out-String -Width 4096)); exit 1 }; "
                  "if ($failed) { exit 1 }; exit $LASTEXITCODE")
        encoded = base64.b64encode(script.encode("utf-16-le")).decode("ascii")
        launch_argv = [executable, "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded]
    elif selected == "cmd":
        # chcp reads its standard input; a sandboxed command's input is a file whose
        # position the whole tree shares, so chcp would swallow a hook's JSON first.
        launch_argv = [os.environ.get("COMSPEC", "cmd.exe"), "/d", "/s", "/c",
                       "chcp 65001 >nul <nul & " + command]
    else:
        launch_argv = posix_argv(command, selected)
    if IS_WINDOWS and (isolation != "none" or read_only):
        if isolation not in {"auto", "appcontainer"}:
            raise ToolError(f"unsupported Windows isolation backend: {isolation}")
        from .windows_runtime import start
        return await start(launch_argv, sandbox_root or cwd, cwd,
            network=not isolate_network, read_paths=read_paths, write_paths=write_paths,
            read_only=read_only, env={**NONINTERACTIVE_ENV, **(env or {})}, input_text=input_text)
    if isolation != "none" or read_only:
        from . import isolation as environments
        launch_argv = environments.command(command, sandbox_root or cwd, backend=isolation,
            network=not isolate_network, read_paths=read_paths, write_paths=write_paths,
            read_only=read_only, launch_argv=launch_argv, workdir=cwd)
        kwargs["env"] = environments.environment({**NONINTERACTIVE_ENV, **(env or {})})
    if IS_WINDOWS and argv is None and selected == "cmd":
        # cmd parses its own command line; exec-style quoting (\") would corrupt quoted
        # paths. Python's shell form passes the line verbatim as cmd.exe /c "<line>".
        process = await asyncio.create_subprocess_shell(launch_argv[-1], **kwargs)
    else:
        process = await asyncio.create_subprocess_exec(*launch_argv, **kwargs)
    if IS_WINDOWS:
        try:
            own_windows(process)
        except BaseException:
            process.kill()
            await process.wait()
            raise
    return process


def own_windows(process):
    from .windows_jobs import own
    process._eirene_job = own(process.pid)


def select_shell(name="auto", *, powershell=False):
    if powershell:
        name = "powershell"
    if name == "auto":
        return ("powershell" if shutil.which("pwsh") or shutil.which("powershell") else "cmd") if IS_WINDOWS else ("bash" if shutil.which("bash") else "sh")
    allowed = {"powershell", "cmd"} if IS_WINDOWS else {"bash", "sh"}
    if name not in allowed:
        raise ToolError(f"shell {name!r} is unavailable on this OS")
    if name == "powershell" and not (shutil.which("pwsh") or shutil.which("powershell")):
        raise ToolError("PowerShell is not installed")
    if name in {"bash", "sh"} and not shutil.which(name):
        raise ToolError(f"{name} is not installed")
    return name


def release_process(process):
    release = getattr(process, "release", None)
    if release is not None:
        release()
        return
    job = getattr(process, "_eirene_job", None)
    if job is not None:
        job.close()
        process._eirene_job = None


def posix_argv(command: str, selected: str = "auto") -> list[str]:
    """Preserve failed pipeline stages where the installed shell supports it."""
    if selected != "sh" and (bash := shutil.which("bash")):
        return [bash, "--noprofile", "--norc", "-o", "pipefail", "-c", command]
    return [shutil.which("sh") or "/bin/sh", "-c", command]
