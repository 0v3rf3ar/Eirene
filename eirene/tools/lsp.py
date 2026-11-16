"""Language servers over stdio: semantic diagnostics, references and symbol information.

Only servers that are already installed are used; nothing is downloaded. One server runs per
language per workspace, started on first use and stopped when idle or when the application
stops its processes. Under command isolation a server sees the workspace read-only and has no
network. Every caller has a text-based fallback, so a missing or failing server is never an
error the model has to handle.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import shlex
import shutil
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any
from urllib.parse import unquote, urlparse
from urllib.request import url2pathname

from ..core import safe_json
from ..core.errors import ToolError
from ..core.subprocesses import executable_argv, external_environment, spawn, which

WINDOWS = os.name == "nt"
MESSAGE_LIMIT = 16 * 1024 * 1024
START_TIMEOUT = 30.0
REQUEST_TIMEOUT = 20.0
IDLE_SECONDS = 600.0
# How long a server that would not start is left alone before another attempt.
RETRY_SECONDS = 300.0
# Diagnostics arrive in batches (syntax, then types); wait this long for the next one.
SETTLE_SECONDS = 0.4
MAX_ROWS = 100
MAX_HOVER_CHARS = 2400
SEVERITY = {1: "error", 2: "warning", 3: "info", 4: "hint"}


class LspError(ToolError):
    """The language server could not answer; callers fall back to text tools."""


@dataclass(frozen=True)
class Server:
    name: str
    languages: dict[str, str]                     # file suffix -> LSP language id
    commands: tuple[tuple[str, ...], ...]         # first one installed wins
    options: dict[str, Any] = field(default_factory=dict)


SERVERS: tuple[Server, ...] = (
    Server("python", {".py": "python", ".pyi": "python"},
           (("basedpyright-langserver", "--stdio"), ("pyright-langserver", "--stdio"), ("pylsp",))),
    Server("typescript", {".ts": "typescript", ".tsx": "typescriptreact", ".mts": "typescript",
                          ".cts": "typescript", ".js": "javascript", ".jsx": "javascriptreact",
                          ".mjs": "javascript", ".cjs": "javascript"},
           (("typescript-language-server", "--stdio"),)),
    Server("go", {".go": "go"}, (("gopls",),)),
    # The workspace is read-only under isolation: no cargo check, build scripts or proc macros.
    Server("rust", {".rs": "rust"}, (("rust-analyzer",),),
           {"checkOnSave": False, "cargo": {"buildScripts": {"enable": False}},
            "procMacro": {"enable": False}}),
    Server("clangd", {".c": "c", ".h": "c", ".cc": "cpp", ".cpp": "cpp", ".cxx": "cpp",
                      ".hpp": "cpp", ".hh": "cpp"}, (("clangd",),)),
)
# Where a project keeps its own tools, before PATH.
LOCAL_BINS = ((".venv", "Scripts"), ("venv", "Scripts"), ("node_modules", ".bin")) if WINDOWS else (
    (".venv", "bin"), ("venv", "bin"), ("node_modules", ".bin"))


@dataclass(frozen=True)
class Policy:
    """How commands run for this call; a server runs the same way, but never writes."""
    isolation: str = "none"

    @property
    def isolated(self) -> bool:
        return self.isolation != "none"


def find(root: Path, suffix: str) -> tuple[Server, list[str]] | None:
    """The installed server for a file suffix and the command that starts it."""
    for server in SERVERS:
        if suffix.lower() not in server.languages:
            continue
        for command in server.commands:
            executable = _locate(root, command[0])
            if executable:
                return server, [executable, *command[1:]]
    return None


def available(root: Path) -> list[str]:
    """Names of the servers installed here, one per language."""
    names = []
    for server in SERVERS:
        if any(_locate(root, command[0]) for command in server.commands):
            names.append(server.name)
    return names


def relevant(root: Path) -> list[str]:
    """Installed servers for the languages this project visibly uses (a shallow look only)."""
    suffixes: set[str] = set()
    seen = 0
    folders = [root]
    try:
        folders += [entry for entry in sorted(root.iterdir())
                    if entry.is_dir() and not entry.name.startswith(".")
                    and entry.name not in {"node_modules", "venv", "dist", "build", "target", "__pycache__"}]
    except OSError:
        return []
    for folder in folders[:40]:
        try:
            for entry in folder.iterdir():
                suffixes.add(entry.suffix.lower())
                seen += 1
                if seen > 4000:
                    break
        except OSError:
            continue
    return [server.name for server in SERVERS
            if suffixes & set(server.languages)
            and any(_locate(root, command[0]) for command in server.commands)]


def _locate(root: Path, name: str) -> str | None:
    for parts in LOCAL_BINS:
        folder = root.joinpath(*parts)
        if folder.is_dir():
            found = shutil.which(name, path=str(folder))
            if found:
                return found
    return which(name)


def _program_mounts(executable: str, root: Path) -> tuple[str, list[Path]]:
    """What a sandbox must be able to read to run this program, and the path to start it by.

    Isolation shows system folders and the workspace only. A server installed in the user's
    home needs its own install folder, and nothing wider: never the home folder itself, the
    Eirene data directory, or a folder that holds either.
    """
    from ..core import paths as data_paths
    chain = [Path(executable)]
    real = Path(executable).resolve()
    if real.name == "rustup":
        # A rustup proxy picks the program from its own name; ask where the real one is.
        try:
            answer = subprocess.run([str(real), "which", Path(executable).name], capture_output=True,
                                    text=True, timeout=10, stdin=subprocess.DEVNULL,
                                    env=external_environment())
            if answer.returncode == 0 and answer.stdout.strip():
                real = Path(answer.stdout.strip()).resolve()
        except (OSError, subprocess.SubprocessError):
            pass
    chain.append(real)
    try:
        with real.open("rb") as handle:
            first = handle.readline(256).decode("utf-8", "replace").strip()
    except OSError:
        first = ""
    if first.startswith("#!"):
        words = first[2:].split()
        if words and Path(words[0]).name == "env":
            words = [word for word in words[1:] if not word.startswith("-")]
        interpreter = (shutil.which(words[0]) if words and not os.path.isabs(words[0])
                       else words[0] if words else None)
        if interpreter:
            chain.append(Path(interpreter).resolve())
    home = Path.home().resolve()
    private = [home, data_paths.home().resolve()]
    visible = [root.resolve(), *(Path(p) for p in ("/usr", "/bin", "/sbin", "/lib", "/lib64",
                                                   "/System", "/Library", "/opt/homebrew"))]

    def allowed(folder: Path) -> bool:
        return (len(folder.parts) >= 3
                and not any(folder == item or folder in item.parents for item in private)
                and not (home in folder.parents and len(folder.relative_to(home).parts) < 2
                         and folder.name not in {"bin", "Scripts"}))

    mounts: list[Path] = []
    for program in chain[1:]:
        folder = program.parent
        if any(folder == item or item in folder.parents for item in [*visible, *mounts]):
            continue
        outer = next((Path(*program.parts[:index + 1]) for index, part in enumerate(program.parts)
                      if part == "node_modules"), None)
        prefix = folder.parent
        if outer is not None and allowed(outer):
            choice = outer
        elif (folder.name in {"bin", "Scripts"} and allowed(prefix)
              and (len(prefix.relative_to(home).parts) >= 2 if home in prefix.parents else True)
              and any((prefix / name).exists() for name in ("lib", "pyvenv.cfg", "libexec"))):
            choice = prefix
        elif allowed(folder):
            choice = folder
        else:
            raise LspError(f"{program} is installed where the sandbox must not read")
        mounts.append(choice)
    return str(real), mounts


def _toolchain_mounts(server: Server) -> list[Path]:
    """Dependency sources a server reads outside the workspace; credentials stay out."""
    found: list[Path] = []
    if server.name == "rust":
        cargo = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
        found.append(cargo / "registry")
    if server.name == "go" and shutil.which("go"):
        try:
            answer = subprocess.run([shutil.which("go") or "go", "env", "GOROOT", "GOMODCACHE"],
                                    capture_output=True, text=True, timeout=10,
                                    stdin=subprocess.DEVNULL, env=external_environment())
            found.extend(Path(line) for line in answer.stdout.split("\n") if line.strip())
        except (OSError, subprocess.SubprocessError):
            pass
    return [path.resolve() for path in found if path.is_dir()]


def to_uri(path: Path) -> str:
    return path.resolve().as_uri()


def from_uri(uri: str) -> Path:
    parsed = urlparse(uri)
    return Path(url2pathname(unquote(parsed.path)))


def _same(left: Path, right: Path) -> bool:
    return os.path.normcase(str(left.resolve())) == os.path.normcase(str(right.resolve()))


def _utf16(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def _from_utf16(line: str, units: int) -> int:
    return len(line.encode("utf-16-le")[:units * 2].decode("utf-16-le", "ignore"))


class Client:
    """One running language server."""

    def __init__(self, server: Server, argv: list[str], root: Path, policy: Policy):
        self.server = server
        self.argv = argv
        self.root = root.resolve()
        self.policy = policy
        self.label = Path(argv[0]).stem.removesuffix("-langserver")
        self.process: asyncio.subprocess.Process | None = None
        self.loop = asyncio.get_running_loop()
        self.lock = asyncio.Lock()
        self.capabilities: dict[str, Any] = {}
        self.last_used = time.monotonic()
        self._next_id = 1
        self._waiting: dict[int, asyncio.Future] = {}
        self._documents: dict[str, tuple[int, str]] = {}       # uri -> (version, text)
        self._published: dict[str, list[dict]] = {}
        self._published_at: dict[str, float] = {}
        self._news = asyncio.Event()
        self._tasks: list[asyncio.Task] = []
        self._stderr = bytearray()

    @property
    def running(self) -> bool:
        return self.process is not None and self.process.returncode is None

    async def start(self) -> None:
        argv, cwd = list(self.argv), self.root
        try:
            if self.policy.isolated and WINDOWS:
                from .windows_runtime import start
                self.process = await start(executable_argv(argv[0], *argv[1:]), self.root, cwd,
                                           network=False, read_only=True, streams=True,
                                           limit=MESSAGE_LIMIT)
            else:
                env = external_environment()
                if self.policy.isolated:
                    from . import isolation
                    program, mounts = _program_mounts(argv[0], self.root)
                    mounts += [path for path in _toolchain_mounts(self.server) if path not in mounts]
                    argv = isolation.command(shlex.join([program, *argv[1:]]), self.root,
                                             backend=self.policy.isolation, network=False,
                                             read_only=True, read_paths=[str(path) for path in mounts],
                                             launch_argv=[program, *argv[1:]])
                    env = isolation.environment()
                self.process = await spawn(
                    *argv, cwd=str(cwd), env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE, start_new_session=not WINDOWS, limit=MESSAGE_LIMIT)
        except OSError as exc:
            raise LspError(f"cannot start {self.label}: {exc}") from exc
        self._tasks = [asyncio.create_task(self._read_loop()), asyncio.create_task(self._drain_stderr()),
                       asyncio.create_task(self._watch_idle())]
        try:
            result = await self.request("initialize", {
                "processId": None if self.policy.isolated else os.getpid(),
                "clientInfo": {"name": "eirene"},
                "rootUri": to_uri(self.root), "rootPath": str(self.root),
                "workspaceFolders": [{"uri": to_uri(self.root), "name": self.root.name}],
                "initializationOptions": self.server.options or None,
                "capabilities": {
                    "general": {"positionEncodings": ["utf-16"]},
                    "workspace": {"workspaceFolders": True, "configuration": True,
                                  "didChangeWatchedFiles": {"dynamicRegistration": True}},
                    "textDocument": {
                        "synchronization": {"didSave": False},
                        "publishDiagnostics": {"relatedInformation": False},
                        "diagnostic": {"dynamicRegistration": False},
                        "hover": {"contentFormat": ["plaintext", "markdown"]},
                        "definition": {"linkSupport": True},
                        "references": {},
                    },
                },
            }, timeout=START_TIMEOUT)
            self.capabilities = (result or {}).get("capabilities") or {}
            await self.notify("initialized", {})
        except BaseException:
            await self.close()
            raise

    async def close(self) -> None:
        process, self.process = self.process, None
        current = asyncio.current_task()
        for task in self._tasks:
            if task is not current:
                task.cancel()
        self._tasks = []
        for future in self._waiting.values():
            if not future.done():
                future.set_exception(LspError(f"{self.label} stopped"))
        self._waiting.clear()
        if process is not None:
            from .shell import _kill_tree
            try:
                await _kill_tree(process)
            except (OSError, ProcessLookupError):
                pass
            # Close the pipes now, on this loop, instead of whenever they are collected.
            transport = getattr(process, "_transport", None)
            if transport is not None:
                try:
                    transport.close()
                except (OSError, RuntimeError, ValueError):
                    pass

    async def request(self, method: str, params: Any, timeout: float = REQUEST_TIMEOUT) -> Any:
        if not self.running:
            raise LspError(f"{self.label} is not running{self._detail()}")
        number, self._next_id = self._next_id, self._next_id + 1
        future: asyncio.Future = self.loop.create_future()
        self._waiting[number] = future
        await self._send({"jsonrpc": "2.0", "id": number, "method": method, "params": params})
        try:
            return await asyncio.wait_for(future, timeout)
        except asyncio.TimeoutError as exc:
            self._waiting.pop(number, None)
            await self._send({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": number}})
            raise LspError(f"{self.label} did not answer {method} within {timeout:g}s") from exc

    async def notify(self, method: str, params: Any) -> None:
        await self._send({"jsonrpc": "2.0", "method": method, "params": params})

    async def _send(self, message: dict) -> None:
        process = self.process
        if process is None or process.stdin is None or process.returncode is not None:
            raise LspError(f"{self.label} is not running{self._detail()}")
        body = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        try:
            process.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
            await process.stdin.drain()
        except (OSError, ConnectionError) as exc:
            raise LspError(f"{self.label} stopped{self._detail()}") from exc

    def _detail(self) -> str:
        text = self._stderr.decode("utf-8", "replace").strip()
        return f": {text[-400:]}" if text else ""

    async def _read_loop(self) -> None:
        stream = self.process.stdout if self.process else None
        try:
            while stream is not None:
                length = 0
                while True:
                    header = await stream.readline()
                    if not header:
                        raise EOFError
                    header = header.strip()
                    if not header:
                        break
                    name, _, value = header.partition(b":")
                    if name.strip().lower() == b"content-length":
                        length = int(value.strip())
                if not 0 < length <= MESSAGE_LIMIT:
                    raise ValueError("bad frame length")
                message = safe_json.loads(await stream.readexactly(length))
                if isinstance(message, dict):
                    await self._handle(message)
        except asyncio.CancelledError:
            raise
        except (EOFError, ValueError, OSError, asyncio.IncompleteReadError, LspError):
            pass
        failure = LspError(f"{self.label} stopped{self._detail()}")
        for future in self._waiting.values():
            if not future.done():
                future.set_exception(failure)
        self._waiting.clear()
        self._news.set()

    async def _handle(self, message: dict) -> None:
        method = message.get("method")
        if method is None:
            number = message.get("id")
            future = self._waiting.pop(number, None) if isinstance(number, int) else None
            if future is None or future.done():
                return
            error = message.get("error")
            if error:
                future.set_exception(LspError(f"{self.label}: {str((error or {}).get('message') or error)[:300]}"))
            else:
                future.set_result(message.get("result"))
            return
        params = message.get("params") or {}
        if "id" not in message:
            if method == "textDocument/publishDiagnostics" and isinstance(params, dict):
                uri = to_uri(from_uri(str(params.get("uri") or "")))
                self._published[uri] = [d for d in params.get("diagnostics") or [] if isinstance(d, dict)]
                self._published_at[uri] = time.monotonic()
                self._news.set()
            return
        # The server asks the client something; answer plainly so it never waits on us.
        result: Any = None
        if method == "workspace/configuration":
            result = [None] * len((params or {}).get("items") or [])
        elif method == "workspace/workspaceFolders":
            result = [{"uri": to_uri(self.root), "name": self.root.name}]
        await self._send({"jsonrpc": "2.0", "id": message["id"], "result": result})

    async def _drain_stderr(self) -> None:
        stream = self.process.stderr if self.process else None
        while stream is not None:
            chunk = await stream.read(8192)
            if not chunk:
                return
            self._stderr.extend(chunk)
            del self._stderr[:-8192]

    async def _watch_idle(self) -> None:
        while self.running:
            await asyncio.sleep(30)
            if time.monotonic() - self.last_used > IDLE_SECONDS and not self.lock.locked():
                _clients.pop(_key(self.root, self.server, self.policy), None)
                await self.close()
                return

    async def sync(self, path: Path) -> str:
        """Make the server's copy of a file match the disk; return its URI."""
        uri = to_uri(path)
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            raise LspError(f"cannot read {path.name}: {exc}") from exc
        known = self._documents.get(uri)
        if known is None:
            self._documents[uri] = (1, text)
            self._forget(uri)
            await self.notify("textDocument/didOpen", {"textDocument": {
                "uri": uri, "languageId": self.server.languages.get(path.suffix.lower(), "plaintext"),
                "version": 1, "text": text}})
        elif known[1] != text:
            self._documents[uri] = (known[0] + 1, text)
            self._forget(uri)
            await self.notify("textDocument/didChange", {
                "textDocument": {"uri": uri, "version": known[0] + 1},
                "contentChanges": [{"text": text}]})
        return uri

    def _forget(self, uri: str) -> None:
        self._published.pop(uri, None)
        self._published_at.pop(uri, None)

    async def refresh(self) -> None:
        """Bring every open document up to date, and close the ones that are gone."""
        for uri in list(self._documents):
            path = from_uri(uri)
            if path.is_file():
                await self.sync(path)
            else:
                del self._documents[uri]
                self._forget(uri)
                await self.notify("textDocument/didClose", {"textDocument": {"uri": uri}})

    async def changed(self, paths: list[Path]) -> None:
        """Files changed on disk by a tool: tell the server, which has no watcher of its own here."""
        changes = [{"uri": to_uri(path), "type": 2 if path.exists() else 3} for path in paths
                   if path.suffix.lower() in self.server.languages]
        if changes and self.running:
            await self.notify("workspace/didChangeWatchedFiles", {"changes": changes})

    async def diagnostics(self, path: Path, timeout: float) -> list[dict]:
        uri = await self.sync(path)
        if self.capabilities.get("diagnosticProvider"):
            report = await self.request("textDocument/diagnostic", {"textDocument": {"uri": uri}},
                                        timeout=timeout)
            if isinstance(report, dict) and isinstance(report.get("items"), list):
                return [item for item in report["items"] if isinstance(item, dict)]
        deadline = time.monotonic() + timeout
        while uri not in self._published:
            self._news.clear()
            if uri in self._published:
                break
            if not self.running:
                raise LspError(f"{self.label} stopped{self._detail()}")
            left = deadline - time.monotonic()
            if left <= 0:
                raise LspError(f"{self.label} reported nothing for {path.name} within {timeout:g}s")
            try:
                await asyncio.wait_for(self._news.wait(), left)
            except asyncio.TimeoutError:
                continue
        # A later batch replaces the earlier one; wait until they stop coming.
        while time.monotonic() < deadline and time.monotonic() - self._published_at.get(uri, 0) < SETTLE_SECONDS:
            await asyncio.sleep(0.1)
        return self._published.get(uri, [])


_clients: dict[tuple, Client] = {}
_failed: dict[tuple, tuple[float, str]] = {}


def _key(root: Path, server: Server, policy: Policy) -> tuple:
    return (str(root.resolve()), server.name, policy.isolation)


async def _client(root: Path, suffix: str, policy: Policy) -> Client | None:
    found = find(root, suffix)
    if found is None:
        return None
    server, argv = found
    key = _key(root, server, policy)
    client = _clients.get(key)
    if client is not None and (client.loop is not asyncio.get_running_loop() or not client.running):
        _clients.pop(key, None)
        if client.loop is asyncio.get_running_loop():
            await client.close()
        client = None
    if client is None:
        failed = _failed.get(key)
        if failed and time.monotonic() - failed[0] < RETRY_SECONDS:
            raise LspError(failed[1])
        client = Client(server, argv, root, policy)
        try:
            await client.start()
        except ToolError as exc:
            _failed[key] = (time.monotonic(), exc.user_message())
            raise LspError(exc.user_message()) from exc
        _failed.pop(key, None)
        _clients[key] = client
    client.last_used = time.monotonic()
    return client


def started() -> bool:
    """Whether there is anything for stop_all to do."""
    return bool(_clients or _failed)


async def stop_all() -> None:
    clients = list(_clients.values())
    _clients.clear()
    _failed.clear()
    loop = asyncio.get_running_loop()
    for client in clients:
        if client.loop is loop:
            await client.close()


async def note_changes(paths: list[Path]) -> None:
    """Called after file tools write: running servers hear about files they have not opened."""
    loop = asyncio.get_running_loop()
    for client in list(_clients.values()):
        if client.loop is not loop or not client.running:
            continue
        inside = [path for path in paths if client.root == path or client.root in path.parents]
        try:
            await client.changed(inside)
        except Exception:  # noqa: BLE001 - a server's trouble must never fail the edit that just succeeded
            from ..core.logging import ignored
            ignored("language server: change notice")


def running() -> list[str]:
    return [f"{client.label} ({client.root.name})" for client in _clients.values() if client.running]


def _position(path: Path, line: int, name: str) -> dict | None:
    """LSP position of a name on a 1-based line."""
    try:
        rows = path.read_text(encoding="utf-8", errors="replace").split("\n")
    except OSError:
        return None
    if not 1 <= line <= len(rows):
        return None
    match = re.search(rf"(?<![\w$]){re.escape(name)}(?![\w$])", rows[line - 1])
    if match is None:
        return None
    return {"line": line - 1, "character": _utf16(rows[line - 1][:match.start()])}


def _locations(result: Any) -> list[tuple[Path, int]]:
    """(path, 1-based line) from a Location, Location[] or LocationLink[] answer."""
    items = result if isinstance(result, list) else [result] if isinstance(result, dict) else []
    found = []
    for item in items:
        if not isinstance(item, dict):
            continue
        uri = item.get("uri") or item.get("targetUri")
        span = item.get("range") or item.get("targetSelectionRange") or item.get("targetRange") or {}
        try:
            found.append((from_uri(str(uri)), int(span["start"]["line"]) + 1))
        except (KeyError, TypeError, ValueError):
            continue
    return found


def _show(box, path: Path) -> str:
    try:
        return box.relative(path).replace(os.sep, "/")
    except Exception:  # noqa: BLE001 - a location outside the workspace is shown as it is
        return str(path)


def _source(cache: dict[Path, list[str]], path: Path, line: int) -> str:
    if path not in cache:
        try:
            cache[path] = path.read_text(encoding="utf-8", errors="replace").split("\n")
        except OSError:
            cache[path] = []
    rows = cache[path]
    return rows[line - 1].strip()[:240] if 1 <= line <= len(rows) else ""


async def diagnostics(box, path: Path, *, policy: Policy, timeout: float = 30) -> str | None:
    """Diagnostics for one file, or None when no server is installed for it."""
    client = await _client(box.root, path.suffix, policy)
    if client is None:
        return None
    async with client.lock:
        await client.refresh()
        items = await client.diagnostics(path, timeout)
    source = f"{client.label} (language server)"
    if not items:
        return f"no diagnostics from {source}"
    rows = []
    for item in sorted(items, key=lambda d: (d.get("severity") or 1, (d.get("range") or {}).get("start", {}).get("line", 0))):
        start = (item.get("range") or {}).get("start") or {}
        code = item.get("code")
        message = " ".join(str(item.get("message") or "").split())
        rows.append(f"{_show(box, path)}:{int(start.get('line', 0)) + 1}:{int(start.get('character', 0)) + 1}: "
                    f"{SEVERITY.get(item.get('severity') or 1, 'error')}: {message}"
                    + (f" [{code}]" if code not in (None, "") else ""))
    more = f"\n({len(rows) - MAX_ROWS} more not shown)" if len(rows) > MAX_ROWS else ""
    return f"{len(rows)} diagnostics from {source}:\n" + "\n".join(rows[:MAX_ROWS]) + more


async def references(box, name: str, definitions: list[tuple[Path, int]], *, policy: Policy,
                     limit: int = 100) -> str | None:
    """Uses of the symbol defined at each of these places, or None when a server cannot say.

    Several things may share a name; each definition's uses are listed under it.
    """
    groups: list[tuple[str, list[tuple[Path, int]]]] = []
    seen: set[tuple[str, int]] = set()
    label = ""
    for path, line in definitions[:3]:
        client = await _client(box.root, path.suffix, policy)
        position = _position(path, line, name)
        if client is None or position is None:
            continue
        async with client.lock:
            await client.refresh()
            uri = await client.sync(path)
            result = await client.request("textDocument/references", {
                "textDocument": {"uri": uri}, "position": position,
                "context": {"includeDeclaration": True}})
        label = client.label
        fresh = []
        for where, row in sorted(set(_locations(result)), key=lambda item: (_show(box, item[0]), item[1])):
            key = (os.path.normcase(str(where)), row)
            if key not in seen:
                seen.add(key)
                fresh.append((where, row))
        if fresh:
            groups.append((f"{_show(box, path)}:{line}", fresh))
    if not groups:
        return None
    cache: dict[Path, list[str]] = {}
    rows: list[str] = []
    for defined, places in groups:
        if len(groups) > 1:
            rows.append(f"# {name} defined at {defined}")
        rows.extend(f"{_show(box, where)}:{row}:{_source(cache, where, row)}" for where, row in places)
    more = f"\n({len(rows) - limit} more not shown; narrow path or raise limit)" if len(rows) > limit else ""
    return "\n".join(rows[:limit]) + more + f"\n[engine: {label} language server; semantic references]"


async def info(box, name: str, path: Path, line: int, *, policy: Policy) -> str:
    """Where a symbol is defined and what the server says about it (type, signature, docs)."""
    client = await _client(box.root, path.suffix, policy)
    if client is None:
        raise LspError(f"no language server is installed for {path.suffix or 'this file'}")
    position = _position(path, line, name)
    if position is None:
        raise LspError(f"{name} is not on line {line} of {_show(box, path)}")
    async with client.lock:
        await client.refresh()
        uri = await client.sync(path)
        where = {"textDocument": {"uri": uri}, "position": position}
        hover = await client.request("textDocument/hover", where)
        try:
            defined = _locations(await client.request("textDocument/definition", where))
        except LspError:
            defined = []
    text = _hover_text(hover)
    rows = [f"{name} at {_show(box, path)}:{line}"]
    if defined:
        rows.append("defined at " + ", ".join(f"{_show(box, target)}:{row}" for target, row in defined[:5]))
    rows.append(text[:MAX_HOVER_CHARS] if text else "the server has no description for it")
    rows.append(f"[engine: {client.label} language server]")
    return "\n".join(rows)


def _hover_text(hover: Any) -> str:
    contents = hover.get("contents") if isinstance(hover, dict) else None
    parts = contents if isinstance(contents, list) else [contents]
    texts = []
    for part in parts:
        if isinstance(part, str):
            texts.append(part)
        elif isinstance(part, dict):
            texts.append(str(part.get("value") or ""))
    return re.sub(r"\n\s*\n+", "\n", "\n".join(text.strip() for text in texts if text and text.strip()))

