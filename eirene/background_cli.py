"""`eirene ls`, and `eirene --resume SESSION` for a session that is running detached."""

from __future__ import annotations

import json
import sys
import time
from dataclasses import asdict
from pathlib import Path

from .core import background, paths
from .core.text import safe_text


def list_sessions(*, background_only: bool = False, json_output: bool = False, out=None) -> int:
    """Print the sessions that are running, in a terminal or in the background.

    Each shows what it is doing right now, so a session in the middle of an answer says so.
    """
    out = out or sys.stdout
    rows = background.entries(include_attached=not background_only)
    if json_output:
        out.write(json.dumps([{**asdict(entry), "status": entry.status, "where": entry.where}
                              for entry in rows], ensure_ascii=False) + "\n")
        return 0
    if not rows:
        out.write(("no sessions are running in the background\n" if background_only else "no sessions are running\n")
                  + "send the current one to the background with /bg\n")
        return 0
    out.write(background.table(rows, now=time.time()) + "\n")
    if any(not entry.attached for entry in rows):
        out.write("\nbring a background one back: eirene --resume SESSION\n")
    return 0


def session_workspace(session_id: str) -> Path | None:
    """The folder a saved session was started in, if it still exists."""
    from .core.session import read_records
    path = paths.sessions_dir() / f"{session_id}.jsonl"
    try:
        for record in read_records(path):
            if record.get("t") == "meta":
                folder = Path(str(record.get("sandbox") or "")).expanduser()
                return folder.resolve() if folder.is_dir() else None
    except Exception:  # noqa: BLE001 - an unreadable session is reported when it is opened
        return None
    return None


def resolve_id(text: str, err=None) -> str | None:
    """The full session id for an id or a unique prefix of a background session.

    Anything that is not a background session is returned unchanged for the normal path
    to open or reject. None means the answer was ambiguous (and has been explained).
    """
    err = err or sys.stderr
    entry, candidates = background.resolve(text)
    if entry is not None:
        return entry.id
    if candidates:
        err.write(f"'{text}' matches several background sessions:\n")
        for item in candidates:
            err.write(f"  {item.id}  {item.status}  {_plain(item.name or item.task)}\n")
        return None
    return text


def _plain(text: str) -> str:
    """Model-written text for the terminal: one line, no escape sequences."""
    return " ".join(safe_text(text).split())


def attach_if_running(session_id: str, *, out=None, err=None) -> int | None:
    """Attach this terminal to the session's running program.

    None means no program holds it, so the saved session should be opened the ordinary way.
    """
    out, err = out or sys.stdout, err or sys.stderr
    entry = background.read(session_id)
    if entry is None:
        return None
    if not entry.live:
        out.write("the program that had this session is gone; opening the saved session instead\n")
        background.remove(session_id)
        return None
    if entry.attached:
        err.write("that session is open in another terminal; use /bg there to send it back to the background\n")
        return 1
    from . import detach
    return detach.attach(entry, out=out, err=err)
