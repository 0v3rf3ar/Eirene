"""Working-directory containment."""

from __future__ import annotations

import os
from contextlib import contextmanager
from pathlib import Path
from contextvars import ContextVar
from typing import Iterator

from ..core import paths
from ..core.errors import SandboxError


class Sandbox:
    """Resolves paths against a fixed root."""

    def __init__(self, root: Path):
        self.root = Path(root).expanduser().resolve()
        self.full_access = False
        self._grants: ContextVar[frozenset[Path]] = ContextVar("sandbox_grants", default=frozenset())

    def __str__(self) -> str:
        return str(self.root)

    def contains(self, path: Path | str, *, write: bool = True) -> bool:
        """Whether a path is usable; by default for writing (the project only)."""
        try:
            self.resolve(path, write=write)
        except SandboxError:
            return False
        return True

    def readable(self, resolved: Path) -> bool:
        """True inside a read-only root such as the installed skills folder."""
        return any(resolved == root or root in resolved.parents for root in paths.readable_roots())

    def resolve(self, path: Path | str, *, write: bool = False) -> Path:
        """Resolve inside the root or raise. Reads may also use the read-only roots."""
        raw = str(path).strip()
        if not raw:
            raise SandboxError("empty path")
        if "\0" in raw:
            raise SandboxError("a path cannot contain a null character")
        try:
            candidate = Path(raw).expanduser()
        except (RuntimeError, ValueError, OSError) as exc:   # "~nobody" with no such user
            raise SandboxError(f"cannot read the path '{raw}': {exc}") from exc
        if not candidate.is_absolute():
            candidate = self.root / candidate
        resolved = self._resolve_strict(candidate)
        if (resolved != self.root and self.root not in resolved.parents
                and not self.permitted(resolved) and (write or not self.readable(resolved))):
            raise SandboxError(f"'{raw}' is outside {self.root}")
        return resolved

    def permitted(self, resolved: Path) -> bool:
        """True for the session temp folder, or while the user has approved this path."""
        return self.full_access or any(resolved == allowed or allowed in resolved.parents
                   for allowed in (paths.temp_dir(), *self._grants.get()))

    @contextmanager
    def permit(self, *paths: str) -> Iterator[None]:
        """Let one approved call reach outside the root, then close it again."""
        granted: set[Path] = set()
        for path in paths:
            raw = str(path or "").strip()
            if not raw or "\0" in raw:
                continue
            try:
                candidate = Path(raw).expanduser()
                if not candidate.is_absolute():
                    candidate = self.root / candidate
                granted.add(self._resolve_strict(candidate))
            except (SandboxError, RuntimeError, ValueError):
                continue
        token = self._grants.set(self._grants.get() | granted)
        try:
            yield
        finally:
            self._grants.reset(token)

    def relative(self, path: Path | str) -> str:
        """Display path relative to root."""
        try:
            return str(Path(path).resolve().relative_to(self.root)) or "."
        except (ValueError, OSError, RuntimeError):
            return str(path)

    def _resolve_strict(self, candidate: Path) -> Path:
        """Resolve symlinks even for missing files."""
        try:
            return candidate.resolve()
        except (OSError, RuntimeError, ValueError) as exc:
            raise SandboxError(f"cannot resolve '{candidate}': {exc}") from exc

    def check_write_target(self, path: Path | str) -> Path:
        """Resolve and reject links escaping root."""
        resolved = self.resolve(path, write=True)
        parent = resolved.parent
        if parent.exists() and not parent.is_dir():
            raise SandboxError(f"'{self.relative(parent)}' is not a directory")
        return resolved


def default_root() -> Path:
    return Path(os.getcwd()).resolve()
