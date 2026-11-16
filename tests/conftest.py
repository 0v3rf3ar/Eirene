"""Shared fixtures."""

from __future__ import annotations

import os
import shlex
import subprocess
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from eirene.core import paths  # noqa: E402
from eirene.core.config import Config  # noqa: E402
from eirene.tools.sandbox import Sandbox  # noqa: E402


def _known_failures(platform: str) -> set[str]:
    listing = Path(__file__).parent / "known-failures" / f"{platform}.txt"
    try:
        lines = listing.read_text(encoding="utf-8").splitlines()
    except OSError:
        return set()
    return {line.strip() for line in lines if line.strip() and not line.startswith("#")}


def pytest_collection_modifyitems(config, items):
    """Hold each platform to "no new failures": its recorded ones run as expected failures."""
    known = _known_failures(sys.platform)
    for item in items:
        nodeid = item.nodeid.replace("\\", "/")
        # An entry without [parameters] covers every case of that test: for cases whose
        # outcome varies from run to run, or whose id is too long to write down.
        if nodeid in known or nodeid.split("[", 1)[0] in known:
            item.add_marker(pytest.mark.xfail(reason=f"known failure on {sys.platform}", strict=False))


@pytest.fixture(autouse=True)
def eirene_home(tmp_path, monkeypatch):
    """Redirect all app data to a temp dir."""
    home = tmp_path / "eirene-home"
    # Visual regression tests explicitly render true-colour output. Do not let
    # the developer's terminal preference silently disable those colours.
    monkeypatch.delenv("NO_COLOR", raising=False)
    monkeypatch.delenv("EIRENE_REDUCE_MOTION", raising=False)
    # Running the suite over SSH or inside tmux must not change clipboard and link behaviour.
    for name in ("SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "TMUX", "STY"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv(paths.ENV_HOME, str(home))
    monkeypatch.setenv("EIRENE_NO_UPDATE_CHECK", "1")
    system_temp = tmp_path / "system-temp"
    system_temp.mkdir()
    monkeypatch.setattr(paths, "_SYSTEM_TEMP", str(system_temp))
    monkeypatch.setattr(paths, "_session_temp", None)
    monkeypatch.setattr(paths.tempfile, "tempdir", None)
    for key in ("TMPDIR", "TEMP", "TMP", "EIRENE_SYSTEM_TEMP"):
        monkeypatch.delenv(key, raising=False)
    paths.ensure_tree()
    return home


@pytest.fixture
def workdir(tmp_path):
    root = tmp_path / "work"
    root.mkdir()
    return root


@pytest.fixture
def box(workdir):
    return Sandbox(workdir)


@pytest.fixture
def config():
    return Config.load()


@pytest.fixture
def python_command():
    """Build a shell command that runs the current Python on every platform."""
    def build(code: str) -> str:
        argv = [sys.executable, "-c", code]
        return subprocess.list2cmdline(argv) if os.name == "nt" else shlex.join(argv)
    return build


@pytest.fixture
def outside(tmp_path):
    """A directory next to the sandbox."""
    other = tmp_path / "outside"
    other.mkdir()
    (other / "secret.txt").write_text("do not read", encoding="utf-8")
    return other


skip_on_windows = pytest.mark.skipif(os.name == "nt", reason="posix only")


@pytest.fixture(autouse=True)
def skip_startup_animation(monkeypatch):
    """Keep ordinary UI tests immediate; splash tests opt into the real timer."""
    monkeypatch.setattr("eirene.ui.splash.SPLASH_SECONDS", 0)


@pytest.fixture(autouse=True)
def strict_ui_errors(monkeypatch):
    """A handler bug must fail its test, not become a recovered notice.

    Containment tests turn this back on explicitly.
    """
    monkeypatch.setattr("eirene.app.Eirene.CONTAIN_ERRORS", False)


@pytest.fixture
def trusted_plugins(monkeypatch):
    """For tests about what a working plugin does; tests/test_plugin_trust.py covers trust itself."""
    monkeypatch.setattr(Config, "plugin_trusted", lambda self, name: True)
