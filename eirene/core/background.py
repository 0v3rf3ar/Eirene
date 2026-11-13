"""Every session that is running, in a terminal or in the background.

`/bg` detaches the running program from its terminal, the way `screen` and `tmux` do. The
program, its session, its running turn and everything it has started carry on untouched;
only the terminal goes away. This module is the registry that lets other commands find
such a program again:

* every open window writes a record for its session (`Entry`), refreshed every few seconds, so
  it can be listed whether a terminal has it or it has been detached,
* ``eirene ls`` reads the records,
* ``eirene --resume ID`` finds the record and asks the program, over the Unix socket named
  in it, to take over the terminal it is run from (see ``eirene/detach.py``).

A record is plain JSON in ``<data>/background``. A program that vanished leaves a record
behind; it is recognised by its process id and heartbeat and reported as lost.
"""

from __future__ import annotations

import hashlib
import json
import os
import tempfile
import time
from dataclasses import asdict, dataclass, field, fields
from pathlib import Path
from typing import Any

from . import paths
from .errors import EireneError
from .text import safe_text

# What a detached program is doing.
WORKING, WAITING, IDLE = "working", "waiting", "idle"
HEARTBEAT = 3.0        # seconds between a detached program's reports
STALE = 30.0           # a program silent for this long is gone, whatever its record says
MIN_PREFIX = 4
SOCKET_LIMIT = 100     # longest socket path that every Unix accepts


@dataclass
class Entry:
    """What `eirene ls` shows about one detached session."""

    id: str
    name: str = ""
    cwd: str = ""
    pid: int = 0
    state: str = IDLE
    detail: str = ""
    task: str = ""
    socket: str = ""
    attached: bool = False
    provider: str = ""
    model: str = ""
    started: float = field(default_factory=time.time)
    updated: float = field(default_factory=time.time)
    detached_at: float = field(default_factory=time.time)

    @property
    def live(self) -> bool:
        """The program is running and still reporting."""
        return self.pid > 0 and pid_alive(self.pid) and time.time() - self.updated < STALE

    @property
    def status(self) -> str:
        """What it is doing, or lost when the program has gone."""
        return self.state if self.live else "lost"

    @property
    def where(self) -> str:
        """Whether a terminal has the session or it is running without one."""
        return "terminal" if self.attached else "background"


class BackgroundError(EireneError):
    """A background session could not be reached."""


# -- files -----------------------------------------------------------------------------------------

def directory() -> Path:
    return paths.background_dir()


def record_path(session_id: str) -> Path:
    return directory() / f"{_safe(session_id)}.json"


def socket_path(pid: int) -> str:
    """Where a detached program listens. Unix socket paths are short, so a long data path is avoided."""
    preferred = directory() / f"{int(pid)}.sock"
    if len(str(preferred)) <= SOCKET_LIMIT:
        return str(preferred)
    digest = hashlib.sha256(str(directory()).encode()).hexdigest()[:12]
    uid = os.getuid() if hasattr(os, "getuid") else 0
    return str(Path(tempfile.gettempdir()) / f"eirene-{uid}-{digest}-{int(pid)}.sock")


def _safe(session_id: str) -> str:
    """Session ids name files here; keep anything else out of the path."""
    text = str(session_id)
    if not text or any(ch not in "0123456789abcdefABCDEF-" for ch in text) or len(text) > 64:
        raise BackgroundError(f"not a session id: {text[:40]!r}")
    return text


def write(entry: Entry) -> None:
    """Save a record atomically, so a reader never sees half of one."""
    import uuid
    target = record_path(entry.id)
    target.parent.mkdir(parents=True, exist_ok=True)
    paths._tighten(target.parent)
    temporary = target.with_name(f".{target.name}.{os.getpid()}.{uuid.uuid4().hex[:8]}.tmp")
    try:
        temporary.write_text(json.dumps(asdict(entry), ensure_ascii=False), encoding="utf-8")
        os.replace(temporary, target)
    except OSError as exc:
        raise BackgroundError(f"cannot save the background record: {exc}") from exc


def read(session_id: str) -> Entry | None:
    try:
        return _load(record_path(session_id))
    except BackgroundError:
        return None


def _load(path: Path) -> Entry | None:
    from . import safe_json
    try:
        data = safe_json.loads(path.read_text(encoding="utf-8", errors="replace"))
    except (OSError, ValueError):
        return None
    if not isinstance(data, dict) or not isinstance(data.get("id"), str):
        return None
    known = {item.name for item in fields(Entry)}
    template = Entry(id="x")
    clean: dict[str, Any] = {}
    for key, value in data.items():
        if key not in known:
            continue
        default = getattr(template, key)
        if isinstance(value, bool) != isinstance(default, bool) or not isinstance(value, type(default)):
            if isinstance(default, float) and isinstance(value, int) and not isinstance(value, bool):
                value = float(value)
            else:
                continue
        clean[key] = value
    try:
        return Entry(**clean)
    except TypeError:
        return None


def entries(*, include_attached: bool = True) -> list[Entry]:
    """Every record, most recently active first. Records of programs that are long gone are removed."""
    found: list[Entry] = []
    try:
        files = sorted(directory().glob("*.json"))
    except OSError:
        return []
    now = time.time()
    for path in files:
        entry = _load(path)
        if entry is None:
            continue
        if not entry.live and now - entry.updated > 3600:
            remove(entry.id)                       # a crashed program's leftovers
            continue
        if include_attached or not entry.attached:
            found.append(entry)
    return sorted(found, key=lambda item: item.updated, reverse=True)


def active(session_id: str) -> Entry | None:
    """The record of a live detached program for this session, or None."""
    entry = read(session_id)
    return entry if entry is not None and entry.live else None


def is_running(session_id: str) -> bool:
    """A live program holds this session (detached or attached): nothing else may write it."""
    return active(session_id) is not None


def running_ids() -> set[str]:
    return {entry.id for entry in entries() if entry.live}


def resolve(text: str) -> tuple[Entry | None, list[Entry]]:
    """A record by full id or unique prefix: (match, ambiguous candidates)."""
    wanted = (text or "").strip().lower()
    if not wanted:
        return None, []
    everything = entries()
    exact = [entry for entry in everything if entry.id.lower() == wanted]
    if exact:
        return exact[0], []
    if len(wanted) < MIN_PREFIX:
        return None, []
    matches = [entry for entry in everything if entry.id.lower().startswith(wanted)]
    if len(matches) == 1:
        return matches[0], []
    return None, matches


def remove(session_id: str) -> None:
    """Forget a record (the saved session itself stays)."""
    try:
        record_path(session_id).unlink()
    except (OSError, BackgroundError):
        pass


def pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    if os.name == "nt":
        import ctypes
        kernel = ctypes.windll.kernel32  # type: ignore[attr-defined]
        handle = kernel.OpenProcess(0x00100000, False, int(pid))   # SYNCHRONIZE
        if not handle:
            return False
        try:
            return kernel.WaitForSingleObject(handle, 0) == 0x102   # WAIT_TIMEOUT: still running
        finally:
            kernel.CloseHandle(handle)
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False
    try:                                            # a zombie has ended, whatever kill() says
        with open(f"/proc/{pid}/stat", "rb") as handle:
            return handle.read().rsplit(b")", 1)[1].split()[0] != b"Z"
    except (OSError, IndexError):
        return True


# -- showing it ------------------------------------------------------------------------------------

def age(seconds: float) -> str:
    seconds = max(0, int(seconds))
    if seconds < 60:
        return f"{seconds}s"
    if seconds < 3600:
        return f"{seconds // 60}m"
    if seconds < 86400:
        return f"{seconds // 3600}h"
    return f"{seconds // 86400}d"


def table(rows: list[Entry], *, now: float | None = None, home: str | None = None) -> str:
    """The plain text `eirene ls` prints: one short line per session."""
    now = time.time() if now is None else now
    home = home if home is not None else str(Path.home())
    cells = []
    for entry in rows:
        place = entry.cwd.replace(home, "~", 1) if home and entry.cwd.startswith(home) else entry.cwd
        # Everything below came from a model or a tool: never let it carry terminal commands.
        place = " ".join(safe_text(place).split())
        if len(place) > 26:
            place = "…" + place[-25:]
        what = " ".join(safe_text(entry.name or entry.task or "").split())
        note = " ".join(safe_text(entry.detail).split())
        note = "" if note == entry.status else note
        text = what + (f" ({note})" if note else "")
        if len(text) > 64:
            text = text[:63] + "…"
        since = entry.started if entry.attached else entry.detached_at
        mark = "●" if entry.status == WORKING else "○"          # ● the AI is working, ○ idle or waiting
        cells.append((f"{mark} {entry.id[:8]}", entry.status, entry.where, age(now - since), place, text))
    head = ("  SESSION", "STATE", "WHERE", "AGE", "WORKSPACE", "TASK")
    widths = [max(len(row[i]) for row in [head] + cells) for i in range(5)]
    return "\n".join(
        "  ".join([row[0].ljust(widths[0]), row[1].ljust(widths[1]), row[2].ljust(widths[2]),
                   row[3].rjust(widths[3]), row[4].ljust(widths[4]), row[5]]).rstrip()
        for row in [head] + cells)
