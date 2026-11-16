"""Portable language diagnostics and bounded reference discovery."""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import shlex
import tempfile
from ..core.subprocesses import executable_argv, external_environment, spawn
from pathlib import Path

from ..core.errors import ToolError
from .sandbox import Sandbox
from ..core import safe_json

MAX_OUTPUT = 80_000


async def diagnostics(box: Sandbox, path: str, timeout: float = 30, *,
                      isolation: str = "none", isolate_network: bool = True,
                      read_only: bool = False) -> str:
    target = box.resolve(path)
    if not target.is_file():
        raise ToolError(f"not a file: {path}")
    suffix = target.suffix.lower()
    if suffix == ".json":
        try:
            safe_json.loads(target.read_text(encoding="utf-8", errors="replace"))
            return "no JSON syntax errors"
        except (OSError, json.JSONDecodeError) as exc:
            return str(exc)
    from . import lsp
    try:
        found = await lsp.diagnostics(box, target, timeout=timeout, policy=lsp.Policy(isolation))
        if found is not None:
            return found[:MAX_OUTPUT]
    except ToolError:
        pass                        # no usable server: the compiler check below still answers
    command = _diagnostic_command(target, suffix)
    if suffix == ".rs" and (box.root / "Cargo.toml").is_file() and shutil.which("cargo"):
        command = [shutil.which("cargo"), "check", "--offline", "--message-format=short",
                   "--target-dir", str(Path(tempfile.gettempdir()) / "eirene-cargo-target")]
    if suffix == ".go" and (box.root / "go.mod").is_file() and shutil.which("go"):
        command = [shutil.which("go"), "test", "-run", "^$", "./..."]
    if suffix in {".ts", ".tsx"} and (box.root / "tsconfig.json").is_file():
        compiler = box.root / "node_modules" / ".bin" / ("tsc.cmd" if os.name == "nt" else "tsc")
        executable = str(compiler) if compiler.exists() else shutil.which("tsc")
        command = [executable, "--noEmit", "--pretty", "false", "--project", str(box.root / "tsconfig.json")] if executable else None
    if (isolation != "none" or read_only) and command is not None:
        from . import shell
        # As argv, not shell text: the host shell may be PowerShell, which reads quoting differently.
        result = await shell.run(shlex.join(command), box.root, timeout=timeout,
                                 argv=executable_argv(command[0], *command[1:]), allow_blocked=True,
                                 isolation=isolation, isolate_network=isolate_network,
                                 read_only=read_only)
        return result.output.strip() or ("no syntax diagnostics" if result.ok else result.summary())
    if command is None:
        raise ToolError(f"no installed diagnostic engine supports {suffix or 'this file'}")
    process = await spawn(
        *command, cwd=str(box.root), stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.STDOUT, env=external_environment())
    try:
        stdout, _ = await asyncio.wait_for(process.communicate(), timeout)
    except asyncio.TimeoutError as exc:
        process.kill()
        await process.wait()
        raise ToolError("language diagnostics timed out") from exc
    output = stdout.decode("utf-8", "replace").strip()
    if not output and process.returncode == 0:
        return "no syntax diagnostics"
    return (output or f"diagnostic engine exited {process.returncode}")[:MAX_OUTPUT]


def references(box: Sandbox, symbol: str, path: str = ".", limit: int = 100) -> str:
    from . import native
    return native.sync(native.references(box, symbol, path, limit=limit))


def _diagnostic_command(path: Path, suffix: str) -> list[str] | None:
    if suffix == ".py":
        python = _python()
        code = ("import pathlib,sys; p=pathlib.Path(sys.argv[1]); "
                "compile(p.read_text(encoding='utf-8'),str(p),'exec')")
        return [python, "-c", code, str(path)] if python else None
    if suffix in {".js", ".mjs", ".cjs"}:
        node = shutil.which("node")
        return [node, "--check", str(path)] if node else None
    if suffix in {".ts", ".tsx"}:
        tsc = shutil.which("tsc")
        return [tsc, "--noEmit", "--pretty", "false", str(path)] if tsc else None
    if suffix in {".c", ".h", ".cc", ".cpp", ".hpp"}:
        compiler = shutil.which("clang") or shutil.which("gcc")
        return [compiler, "-fsyntax-only", str(path)] if compiler else None
    if suffix == ".go":
        go = shutil.which("gofmt")
        return [go, "-e", str(path)] if go else None
    if suffix == ".rs":
        rustc = shutil.which("rustc")
        return [rustc, "--emit=metadata", "-o", os.devnull, str(path)] if rustc else None
    return None


def _python() -> str | None:
    """An installed Python, not the Windows Store placeholder that only prints an advert."""
    for name in ("python", "py", "python3") if os.name == "nt" else ("python3", "python"):
        found = shutil.which(name)
        if not found:
            continue
        if os.name == "nt" and "windowsapps" in found.casefold():
            try:
                if os.lstat(found).st_size == 0:
                    continue
            except OSError:
                continue
        return found
    return None
