"""Sandboxed file operations."""

from __future__ import annotations

import difflib
import errno
from dataclasses import dataclass
import os
import stat
import tempfile
from pathlib import Path

from ..core.errors import EireneError, ToolError
from .sandbox import Sandbox

MAX_LIST_ENTRIES = 500
BINARY_SNIFF = 8192
SKIP_DIRS = {".git", "node_modules", "__pycache__", ".venv", "venv", ".mypy_cache",
             ".pytest_cache", "dist", "build", ".tox", "target", ".idea", ".next"}


def read_file(box: Sandbox, path: str, offset: int = 0, limit: int = 0, **kwargs) -> str:
    from . import native
    return native.sync(native.read_file(box, path, offset, limit, **kwargs))


def _decode_fragment(data: bytes, *, final: bool = False) -> tuple[str, int]:
    """Keep continuation byte offsets on UTF-8 boundaries."""
    import codecs
    decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
    text = decoder.decode(data, final=final)
    pending, _ = decoder.getstate()
    return text, len(data) - len(pending)


@dataclass(frozen=True)
class FileVersion:
    path: Path
    data: bytes
    info: os.stat_result | None

    def matches(self, other: "FileVersion") -> bool:
        return (self.path == other.path and self.data == other.data
                and (self.info is None and other.info is None
                     or self.info is not None and other.info is not None
                     and _snapshot(self.info) == _snapshot(other.info)))


def file_version(box: Sandbox, path: str) -> FileVersion:
    resolved = box.check_write_target(path)
    try:
        if resolved.exists() and not stat.S_ISREG(resolved.stat().st_mode):
            raise ToolError("target must be a regular text file")
        with resolved.open("rb") as source:
            info = os.fstat(source.fileno())
            if not stat.S_ISREG(info.st_mode):
                raise ToolError("target must be a regular text file")
            data = source.read()
            if _snapshot(info) != _snapshot(os.fstat(source.fileno())):
                raise ToolError("file changed while reading; reread and retry")
        return FileVersion(resolved, data, info)
    except FileNotFoundError:
        return FileVersion(resolved, b"", None)


def _checked_version(box: Sandbox, path: str, expected: FileVersion | None) -> FileVersion:
    current = file_version(box, path)
    if expected is not None and not expected.matches(current):
        raise ToolError(f"{box.relative(current.path)} changed since the preview; reread and retry for a new preview")
    return current


def write_file(box: Sandbox, path: str, content: str, *, expected: FileVersion | None = None) -> str:
    """Create or fully rewrite a file without truncating the original."""
    name = path
    try:
        version = _checked_version(box, path, expected)
        name = box.relative(version.path)
        version.path.parent.mkdir(parents=True, exist_ok=True)
        try:
            encoded = content.encode("utf-8")
        except UnicodeEncodeError as exc:
            raise ToolError(f"cannot write {name}: content contains invalid Unicode") from exc
        _atomic_write(box, path, version, encoded)
    except OSError as exc:
        raise _edit_error(name, exc) from exc
    verb = "updated" if version.info is not None else "created"
    return f"{verb} {name} ({len(content.splitlines())} lines)"


def _edit_text(text: str, old: str, new: str, replace_all: bool, name: str) -> tuple[str, int]:
    if not isinstance(old, str) or not isinstance(new, str):
        raise ToolError("old_string and new_string must be strings")
    if not isinstance(replace_all, bool):
        raise ToolError("replace_all must be a boolean")
    if not old:
        raise ToolError("old_string must not be empty; use write_file for a complete file")
    old, new = _edit_newlines(text, old, new)
    if old == new:
        raise ToolError("old_string and new_string are identical")
    count = text.count(old)
    if not count:
        raise ToolError(f"no match in {name}; reread the target and copy exact text without line numbers")
    if count > 1 and not replace_all:
        raise ToolError(f"{count} matches in {name}; add unique context or set replace_all=true")
    return text.replace(old, new, -1 if replace_all else 1), count if replace_all else 1


def _edit_error(name: str, exc: OSError) -> ToolError:
    reasons = {
        errno.ENOSPC: "disk full; free space and retry",
        errno.EDQUOT: "disk quota exceeded; free space or increase quota",
        errno.EACCES: "permission denied; check file and parent directory permissions",
        errno.EPERM: "operation denied; check permissions or file protection",
        errno.EROFS: "read-only filesystem; use a writable location",
        errno.ENOENT: "file or parent missing; reread the target path",
        errno.EEXIST: "target appeared during creation; reread and retry",
        errno.ENOTDIR: "a path component is not a directory",
        errno.EISDIR: "target is a directory; select a text file",
        errno.EIO: "filesystem I/O error; check storage before retrying",
        errno.EMFILE: "too many open files; close handles and retry",
        errno.ENFILE: "system file-handle limit reached; retry later",
    }
    return ToolError(f"cannot edit {name}: {reasons.get(exc.errno, exc.strerror or str(exc))}; edit not committed")


def _snapshot(info: os.stat_result) -> tuple:
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns,
            info.st_ctime_ns, info.st_mode, info.st_uid, info.st_gid, info.st_nlink)


def _atomic_write(box: Sandbox, path: str, version: FileVersion, encoded: bytes) -> None:
    resolved, before = version.path, version.info
    name = box.relative(resolved)
    temporary = None
    committed = False
    try:
        if before is not None:
            if before.st_nlink > 1:
                raise ToolError(f"cannot edit {name}: hard-linked file; atomic replacement would break links")
            # Check write permission without truncation, and verify the opened file.
            with resolved.open("r+b") as source:
                if _snapshot(os.fstat(source.fileno())) != _snapshot(before):
                    raise ToolError(f"cannot edit {name}: file changed during edit; reread and retry")
        with tempfile.NamedTemporaryFile(mode="wb", dir=resolved.parent,
                                         prefix=".eirene-edit-", delete=False) as target:
            temporary = Path(target.name)
            target.write(encoded)
            target.flush()
            if before is not None:
                created = os.fstat(target.fileno())
                if (created.st_uid, created.st_gid) != (before.st_uid, before.st_gid):
                    os.chown(temporary, before.st_uid, before.st_gid)
                if hasattr(os, "listxattr"):
                    for key in os.listxattr(resolved):
                        os.setxattr(temporary, key, os.getxattr(resolved, key))
                os.chmod(temporary, stat.S_IMODE(before.st_mode))
            os.fsync(target.fileno())
        if not version.matches(file_version(box, path)):
            raise ToolError(f"cannot edit {name}: file changed during edit; reread and retry")
        if before is None:
            # Publish only if absent: never overwrite a concurrently created file.
            os.link(temporary, resolved)
        else:
            os.replace(temporary, resolved)
            temporary = None
        committed = True
    except OSError as exc:
        raise _edit_error(name, exc) from exc
    finally:
        if temporary is not None:
            try:
                temporary.unlink(missing_ok=True)
            except OSError as cleanup:
                prior = cleanup.__context__
                state = "file saved" if committed else str(prior or "edit failed")
                raise ToolError(f"{state}; temporary cleanup failed: "
                                f"{temporary.name}: {cleanup.strerror}") from cleanup


def edit_file(box: Sandbox, path: str, old: str, new: str, replace_all: bool = False,
              *, expected: FileVersion | None = None) -> str:
    """Validate exact replacements and commit using a sibling atomic replacement."""
    name = path
    try:
        version = _checked_version(box, path, expected)
        name = box.relative(version.path)
        if version.info is None:
            raise ToolError(f"cannot edit {name}: file missing; reread the target path")
        try:
            text = version.data.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise ToolError(f"cannot edit {name}: invalid UTF-8; use a tool for its encoding") from exc
        if b"\0" in version.data:
            raise ToolError(f"cannot edit {name}: binary file; select a text file")
        updated, replaced = _edit_text(text, old, new, replace_all, name)
        try:
            encoded = updated.encode("utf-8")
        except UnicodeEncodeError as exc:
            raise ToolError(f"cannot edit {name}: replacement contains invalid Unicode") from exc
        _atomic_write(box, path, version, encoded)
    except OSError as exc:
        raise _edit_error(name, exc) from exc
    return f"edited {name} ({replaced} replacement{'s' if replaced != 1 else ''})"


MAX_BATCH_EDITS = 50


def _batch_items(edits) -> list[tuple[str, str, str, bool]]:
    """Validate the shape of a batch before touching any file."""
    if not isinstance(edits, list) or not edits:
        raise ToolError("edits must be a non-empty array of {path, old_string, new_string}")
    if len(edits) > MAX_BATCH_EDITS:
        raise ToolError(f"at most {MAX_BATCH_EDITS} edits per call; split the change")
    items = []
    for index, item in enumerate(edits, 1):
        if not isinstance(item, dict):
            raise ToolError(f"edit {index}: must be an object with path, old_string and new_string")
        path = item.get("path")
        if not isinstance(path, str) or not path.strip():
            raise ToolError(f"edit {index}: path is required")
        if not isinstance(item.get("old_string"), str) or not isinstance(item.get("new_string"), str):
            raise ToolError(f"edit {index} ({path}): old_string and new_string must be strings; "
                            "use an empty new_string to delete text")
        replace_all = item.get("replace_all", False)
        if not isinstance(replace_all, bool):
            raise ToolError(f"edit {index} ({path}): replace_all must be a boolean")
        items.append((path, item["old_string"], item["new_string"], replace_all))
    return items


def _plan_batch(box: Sandbox, edits, expected: dict | None = None):
    """Apply every edit in memory. Returns [(version, original text, new text, count)].

    Edits to one file run in the order given, each on the result of the last.
    Nothing is written; any failure names the edit that caused it.
    """
    items = _batch_items(edits)
    order: list[Path] = []
    versions: dict[Path, FileVersion] = {}
    texts: dict[Path, str] = {}
    original: dict[Path, str] = {}
    counts: dict[Path, int] = {}
    for index, (path, old, new, replace_all) in enumerate(items, 1):
        try:
            resolved = box.check_write_target(path)
            if resolved not in versions:
                wanted = (expected or {}).get(resolved)
                version = _checked_version(box, path, wanted)
                name = box.relative(version.path)
                if version.info is None:
                    raise ToolError(f"cannot edit {name}: file missing; reread the target path")
                if b"\0" in version.data:
                    raise ToolError(f"cannot edit {name}: binary file; select a text file")
                try:
                    text = version.data.decode("utf-8")
                except UnicodeDecodeError as exc:
                    raise ToolError(f"cannot edit {name}: invalid UTF-8; use a tool for its encoding") from exc
                versions[resolved], texts[resolved], original[resolved] = version, text, text
                counts[resolved] = 0
                order.append(resolved)
            name = box.relative(resolved)
            texts[resolved], replaced = _edit_text(texts[resolved], old, new, replace_all, name)
            counts[resolved] += replaced
        except EireneError as exc:
            raise ToolError(f"edit {index} ({path}): {exc.user_message()}; nothing was written") from exc
        except OSError as exc:
            raise ToolError(f"edit {index} ({path}): {_edit_error(path, exc)}; nothing was written") from exc
    return [(versions[p], original[p], texts[p], counts[p]) for p in order]


def edit_files(box: Sandbox, edits, *, expected: dict | None = None) -> str:
    """Apply a batch of exact-text edits across files: every one lands or none does."""
    plan = _plan_batch(box, edits, expected)
    for version, _, updated, _ in plan:
        try:
            updated.encode("utf-8")
        except UnicodeEncodeError as exc:
            raise ToolError(f"cannot edit {box.relative(version.path)}: replacement contains "
                            "invalid Unicode; nothing was written") from exc
    committed: list[tuple[FileVersion, str]] = []
    try:
        for version, before, updated, _ in plan:
            _atomic_write(box, str(version.path), version, updated.encode("utf-8"))
            committed.append((version, before))
    except (EireneError, OSError) as exc:
        failed = []
        for version, before in reversed(committed):
            try:
                _atomic_write(box, str(version.path), file_version(box, str(version.path)),
                              before.encode("utf-8"))
            except (EireneError, OSError):
                failed.append(box.relative(version.path))
        reason = exc.user_message() if isinstance(exc, EireneError) else str(exc)
        if failed:
            raise ToolError(f"{reason}; rollback failed for {', '.join(failed)}; check those files") from exc
        raise ToolError(f"{reason}; every earlier edit in this call was rolled back") from exc
    total = sum(count for *_, count in plan)
    detail = ", ".join(f"{box.relative(v.path)} ({count})" for v, _, _, count in plan)
    return (f"edited {len(plan)} file{'s' if len(plan) != 1 else ''} "
            f"({total} replacement{'s' if total != 1 else ''}): {detail}")


def edit_files_preview(box: Sandbox, edits, *, expected: dict | None = None, strict: bool = False) -> str:
    """Unified diffs of a pending batch, or the reason it would fail.

    strict raises that reason instead: nobody should be asked to approve a change that
    is already known not to apply.
    """
    try:
        plan = _plan_batch(box, edits, expected)
    except ToolError as exc:
        if strict:
            raise
        return str(exc)
    diffs = [_unified(box.relative(v.path), before, after) for v, before, after, _ in plan]
    return "\n".join(diffs)


def list_dir(box: Sandbox, path: str = ".") -> str:
    from . import native
    return native.sync(native.list_dir(box, path, limit=MAX_LIST_ENTRIES))


def glob_files(box: Sandbox, pattern: str, path: str = ".", **kwargs) -> str:
    from . import native
    return native.sync(native.glob_files(box, pattern, path, limit=MAX_LIST_ENTRIES, **kwargs))


def search_text(box: Sandbox, pattern: str, path: str = ".", glob: str = "",
                limit: int = 100, **kwargs) -> str:
    from . import native
    return native.sync(native.search_text(box, pattern, path, glob, limit, **kwargs))


def find_symbol(box: Sandbox, name: str, path: str = ".", limit: int = 100) -> str:
    """Find common language definitions for an exact symbol name."""
    from . import native
    return native.sync(native.find_symbol(box, name, path, limit))


def _edit_newlines(text: str, old: str, new: str) -> tuple[str, str]:
    # Readers display normalized newlines; preserve CRLF when applying their text.
    if "\r\n" in text and "\n" not in text.replace("\r\n", ""):
        old = old.replace("\r\n", "\n").replace("\n", "\r\n")
        new = new.replace("\r\n", "\n").replace("\n", "\r\n")
    return old, new


def edit_preview(box: Sandbox, path: str, old: str, new: str,
                 replace_all: bool = False, *, version: FileVersion | None = None,
                 strict: bool = False) -> str:
    """Unified diff of a pending edit, or the reason it would fail (raised when strict)."""
    resolved = box.resolve(path)
    name = box.relative(resolved)
    try:
        current = (version.data if version is not None else resolved.read_bytes()).decode("utf-8")
    except OSError as exc:
        return str(_edit_error(name, exc))     # the tool itself reports an unreadable file
    except UnicodeDecodeError:
        return f"cannot edit {name}: invalid UTF-8"
    try:
        updated, _ = _edit_text(current, old, new, replace_all, name)
    except ToolError as exc:
        if strict and resolved.is_file():
            raise                               # text that does not match: nothing to approve
        return str(exc)                         # a missing file is reported by the tool itself
    return _unified(name, current, updated)



def diff_preview(box: Sandbox, path: str, content: str, *, version: FileVersion | None = None) -> str:
    """Unified diff of a pending write."""
    try:
        resolved = box.resolve(path)
    except (EireneError, OSError, ValueError):
        return content
    if version is not None:
        return _unified(box.relative(resolved), version.data.decode("utf-8", errors="replace"), content)
    old = ""
    if resolved.exists() and resolved.is_file() and not _is_binary(resolved):
        try:
            old = resolved.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError):
            old = ""
    name = box.relative(resolved)
    return _unified(name, old, content)


def _unified(name: str, old: str, content: str) -> str:
    lines = list(difflib.unified_diff(old.splitlines(), content.splitlines(),
                                      fromfile=name, tofile=name, lineterm="", n=2))
    if not lines:
        return "(no change)"
    if len(lines) > 200:
        lines = lines[:200] + [f"… {len(lines) - 200} more diff lines"]
    return "\n".join(lines)


def _is_binary(path: Path) -> bool:
    try:
        with open(path, "rb") as handle:
            chunk = handle.read(BINARY_SNIFF)
    except OSError:
        return False
    if b"\0" in chunk:
        return True
    if not chunk:
        return False
    text = chunk.decode("utf-8", "replace")
    printable = sum(1 for char in text if char.isprintable() or char in "\t\n\r")
    return printable / len(text) < 0.7 or text.count("\ufffd") / len(text) > 0.1
