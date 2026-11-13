"""Small cross-platform helpers for launching command-line programs."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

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


def executable_argv(executable: str, *args: str) -> list[str]:
    """Return argv that can launch native executables and Windows batch shims.

    npm-installed CLIs are commonly exposed as ``.cmd`` files on Windows.
    CreateProcess (and therefore asyncio's exec API) cannot execute those files
    directly, so route only batch shims through the system command processor.
    """
    argv = [executable, *args]
    if not IS_WINDOWS or Path(executable).suffix.lower() not in (".bat", ".cmd"):
        return argv
    command_processor = os.environ.get("COMSPEC", "cmd.exe")
    return [command_processor, "/d", "/s", "/c", '"' + subprocess.list2cmdline(argv) + '"']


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
