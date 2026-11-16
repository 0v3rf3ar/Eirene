"""How this program was started, and starting it again."""

from __future__ import annotations

import os
import sys
from pathlib import Path


from . import detach



def invocation() -> str:
    """How this program was started."""
    argument = sys.argv[0] if sys.argv else ""
    name = Path(argument).name if argument else ""
    if getattr(sys, "frozen", False):
        return argument or "eirene"
    if not name or name in ("__main__.py", "-c"):
        return f"{Path(sys.executable).name} -m eirene"
    return argument


def restart_argv(sandbox: Path, session_id: str = "") -> list[str]:
    """Start this same installation again; after /update that is the new binary."""
    program = [sys.executable] if getattr(sys, "frozen", False) else [sys.executable, "-m", "eirene"]
    return program + ["-C", str(sandbox)] + (["--resume", session_id] if session_id else [])


def relaunch(argv: list[str]) -> int:
    """Replace this process with a fresh Eirene (Windows: run it, then pass on its code)."""
    # A one-file build must unpack itself afresh instead of reusing this
    # process's extraction, or the restart would still run the old code.
    os.environ["PYINSTALLER_RESET_ENVIRONMENT"] = "1"
    if detach.request_restart(argv):
        return 0        # the supervisor, or the terminal attached to this program, starts it afterwards
    if os.name == "nt":
        # execv on Windows starts a child and exits, handing the console back
        # to the shell while the new Eirene is still drawing on it.
        import subprocess
        return subprocess.call(argv)
    os.execv(argv[0], argv)
    return 0  # not reached
