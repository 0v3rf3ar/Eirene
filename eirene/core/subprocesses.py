"""Small cross-platform helpers for launching command-line programs."""

from __future__ import annotations

import asyncio
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

IS_WINDOWS = os.name == "nt"


def external_environment() -> dict[str, str]:
    """Restore the host loader path for programs outside the frozen bundle."""
    env = dict(os.environ)
    if getattr(sys, "frozen", False):
        for name in ("LD_LIBRARY_PATH", "LIBPATH"):
            original = env.get(name + "_ORIG")
            if original is None:
                env.pop(name, None)
            else:
                env[name] = original
    return env


def _batch(executable: str) -> bool:
    return IS_WINDOWS and Path(executable).suffix.lower() in (".bat", ".cmd")


def executable_argv(executable: str, *args: str) -> list[str]:
    """Argv for the sandboxed Windows launcher, which can also start batch shims.

    npm-installed CLIs are ``.cmd`` files on Windows, and CreateProcess cannot execute those
    directly, so a shim goes through the command processor. The last element is the command
    line as cmd must read it: the sandbox launcher passes it on verbatim. To start a program
    without the sandbox, use spawn(), which gets the same line to cmd unescaped.
    """
    argv = [executable, *args]
    if not _batch(executable):
        return argv
    command_processor = os.environ.get("COMSPEC", "cmd.exe")
    return [command_processor, "/d", "/s", "/c", subprocess.list2cmdline(argv)]


async def spawn(executable: str, *args: str, **kwargs: Any) -> asyncio.subprocess.Process:
    """asyncio.create_subprocess_exec that can also start a Windows batch shim.

    Exec-style quoting escapes the quotes cmd needs to see, so a shim is started through the
    shell form, which hands cmd the line as written.
    """
    if IS_WINDOWS and not os.path.dirname(executable):
        # A bare name such as npx: CreateProcess would only ever try npx.exe.
        executable = which(executable) or executable
    if _batch(executable):
        return await asyncio.create_subprocess_shell(subprocess.list2cmdline([executable, *args]), **kwargs)
    return await asyncio.create_subprocess_exec(executable, *args, **kwargs)


def which(name: str) -> str | None:
    """shutil.which that also sees programs installed after Eirene started.

    A Windows process keeps the PATH it was started with, so a runtime installed
    meanwhile (such as Node.js for a plugin) looks missing until every terminal
    is reopened. Folders added to the saved PATH since then are appended once.
    """
    import shutil
    found = shutil.which(name)
    if found or not IS_WINDOWS:
        return found
    current = os.environ.get("PATH", "")
    known = {entry.rstrip("\\").casefold() for entry in current.split(os.pathsep) if entry}
    added = [entry for entry in _saved_path() if entry.rstrip("\\").casefold() not in known]
    if not added:
        return None
    os.environ["PATH"] = os.pathsep.join([current, *added]) if current else os.pathsep.join(added)
    return shutil.which(name)


def _saved_path() -> list[str]:
    """The machine and user PATH from the registry, as a new logon would see them."""
    if sys.platform != "win32":
        return []
    import winreg
    entries = []
    for root, key in ((winreg.HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"),
                      (winreg.HKEY_CURRENT_USER, "Environment")):
        try:
            with winreg.OpenKey(root, key) as handle:
                value, _ = winreg.QueryValueEx(handle, "Path")
        except OSError:
            continue
        entries += [os.path.expandvars(entry) for entry in str(value).split(os.pathsep) if entry.strip()]
    return entries
