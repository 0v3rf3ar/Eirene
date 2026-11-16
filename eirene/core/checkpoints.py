"""What each turn's file tools changed, kept so the turn can be undone.

Only write_file, edit_file and edit_files are recorded: Eirene knows exactly which files
they touch and what was there before. A shell command can change anything, so a turn that
ran one that may write files is marked, and undo says so instead of pretending.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import stat
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

from . import paths
from .private_dirs import make_private_dir

MAX_FILE_BYTES = 5_000_000
KEEP_TURNS = 20
INDEX = "index.json"

# Session -> the turn folder being written. Cleared by begin(), so the next change opens a new one.
_open: dict[str, Path] = {}


@dataclass
class Report:
    """What an undo did."""

    restored: list[str] = field(default_factory=list)   # put back as they were
    removed: list[str] = field(default_factory=list)    # created by the turn, now gone
    conflicts: list[str] = field(default_factory=list)  # changed again since; left alone
    skipped: list[str] = field(default_factory=list)    # too large to have been kept
    commands: list[str] = field(default_factory=list)   # shell commands that may have written files

    @property
    def changed(self) -> list[str]:
        return self.restored + self.removed


def _root(session_id: str) -> Path:
    return paths.home() / "checkpoints" / re.sub(r"[^A-Za-z0-9_.-]", "_", session_id)


def _turns(session_id: str) -> list[Path]:
    root = _root(session_id)
    if not root.is_dir():
        return []
    return sorted((p for p in root.iterdir() if p.is_dir() and p.name.isdigit()), key=lambda p: int(p.name))


def _read(turn: Path) -> dict:
    try:
        data = json.loads((turn / INDEX).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {"files": [], "commands": []}
    return data if isinstance(data, dict) else {"files": [], "commands": []}


def _write(turn: Path, data: dict) -> None:
    (turn / INDEX).write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")


def _digest(path: Path) -> str | None:
    """The file's content hash, or None when there is no regular file there."""
    try:
        if not path.is_file():
            return None
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return None


def begin(session_id: str) -> None:
    """A new turn starts: its first change opens a new checkpoint."""
    _open.pop(session_id, None)


def _turn(session_id: str) -> Path:
    turn = _open.get(session_id)
    if turn is not None and turn.is_dir():
        return turn
    root = _root(session_id)
    make_private_dir(root.parent, parents=True)
    make_private_dir(root)
    existing = _turns(session_id)
    turn = root / str(int(existing[-1].name) + 1 if existing else 1)
    make_private_dir(turn)
    _write(turn, {"files": [], "commands": []})
    for old in existing[:max(0, len(existing) + 1 - KEEP_TURNS)]:
        shutil.rmtree(old, ignore_errors=True)
    _open[session_id] = turn
    return turn


def before(session_id: str, targets: list[Path]) -> None:
    """Keep each file as it is now, unless this turn already has it."""
    if not session_id or not targets:
        return
    turn = _turn(session_id)
    data = _read(turn)
    known = {entry["path"] for entry in data["files"]}
    for target in targets:
        key = str(target)
        if key in known:
            continue
        known.add(key)
        entry: dict = {"path": key, "existed": False, "blob": None, "mode": None, "after": None}
        try:
            info = target.stat()
            if stat.S_ISREG(info.st_mode):
                entry["existed"] = True
                entry["mode"] = stat.S_IMODE(info.st_mode)
                if info.st_size <= MAX_FILE_BYTES:
                    entry["blob"] = f"{len(data['files'])}.bin"
                    shutil.copyfile(target, turn / entry["blob"])
        except OSError:
            pass  # nothing there yet: undo removes what the turn creates
        data["files"].append(entry)
    _write(turn, data)


def after(session_id: str, targets: list[Path]) -> None:
    """Remember what the tool left, so a later change by someone else is noticed."""
    turn = _open.get(session_id)
    if not session_id or turn is None or not turn.is_dir():
        return
    data = _read(turn)
    wanted = {str(target) for target in targets}
    for entry in data["files"]:
        if entry["path"] in wanted:
            entry["after"] = _digest(Path(entry["path"]))
    _write(turn, data)


def note_command(session_id: str, command: str) -> None:
    """A command that may have written files ran in this turn; undo cannot follow it."""
    if not session_id:
        return
    turn = _turn(session_id)
    data = _read(turn)
    data["commands"].append(" ".join(command.split())[:200])
    _write(turn, data)


def pending(session_id: str) -> int:
    """How many turns can still be undone."""
    return len(_turns(session_id))


def undo(session_id: str) -> Report | None:
    """Put back what the most recent recorded turn changed. None when nothing is recorded."""
    turns = _turns(session_id)
    if not turns:
        return None
    turn = turns[-1]
    data = _read(turn)
    report = Report(commands=[str(item) for item in data.get("commands", [])])
    # Newest first, so a file created and then edited in one turn unwinds in order.
    for entry in reversed(data.get("files", [])):
        target = Path(entry["path"])
        if entry.get("after") is None or _digest(target) != entry["after"]:
            # Never finished, or changed again since: not ours to overwrite.
            if entry.get("after") is not None or target.exists() != bool(entry.get("existed")):
                report.conflicts.append(str(target))
            continue
        try:
            if not entry.get("existed"):
                target.unlink()
                report.removed.append(str(target))
            elif entry.get("blob"):
                _restore(turn / entry["blob"], target, entry.get("mode"))
                report.restored.append(str(target))
            else:
                report.skipped.append(str(target))
        except OSError:
            report.conflicts.append(str(target))
    _open.pop(session_id, None)
    shutil.rmtree(turn, ignore_errors=True)
    return report


def _restore(saved: Path, target: Path, mode: int | None) -> None:
    """Replace target with the saved bytes in one step; nothing is left half-written."""
    handle, name = tempfile.mkstemp(prefix=".eirene-undo-", dir=str(target.parent))
    temporary = Path(name)
    try:
        with os.fdopen(handle, "wb") as out, open(saved, "rb") as source:
            shutil.copyfileobj(source, out)
        if mode is not None and os.name != "nt":
            os.chmod(temporary, mode)
        if os.name == "nt" and target.exists() and not os.access(target, os.W_OK):
            os.chmod(target, stat.S_IWRITE)  # a read-only file cannot be replaced on Windows
        os.replace(temporary, target)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def forget(session_id: str) -> None:
    _open.pop(session_id, None)
    shutil.rmtree(_root(session_id), ignore_errors=True)
