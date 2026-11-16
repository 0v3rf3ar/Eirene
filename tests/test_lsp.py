"""Language servers: used when installed, sandboxed like commands, and never required."""

import asyncio
import sys
from pathlib import Path

import pytest

from eirene.core import paths
from eirene.tools import language, lsp, registry

FAKE = Path(__file__).parent / "fixtures" / "language_server.py"


@pytest.fixture
def fake_server(monkeypatch, workdir):
    """One server for *.fake files, started with this Python; every client is stopped afterwards."""
    server = lsp.Server("fake", {".fake": "fake"}, ((sys.executable, str(FAKE)),))
    monkeypatch.setattr(lsp, "SERVERS", (server,))
    monkeypatch.setattr(lsp, "SETTLE_SECONDS", 0.05)
    (workdir / "lib.fake").write_text("def target\ncall target  # target in a comment\n", encoding="utf-8")
    (workdir / "use.fake").write_text("target again\n# target only mentioned\nother\n", encoding="utf-8")
    return server


@pytest.fixture(autouse=True)
async def stop_servers():
    yield
    await lsp.stop_all()


def test_file_uris_round_trip(tmp_path):
    path = tmp_path / "a folder" / "ünï code.py"
    path.parent.mkdir()
    path.write_text("", encoding="utf-8")
    uri = lsp.to_uri(path)
    assert uri.startswith("file:///") and " " not in uri
    assert lsp.from_uri(uri) == path.resolve()


def test_positions_count_utf16_units(tmp_path):
    path = tmp_path / "a.py"
    path.write_text("x = 1\ns = '😀'; name = 2\n", encoding="utf-8")
    assert lsp._position(path, 2, "name") == {"line": 1, "character": 10}, "the emoji is two units"
    assert lsp._position(path, 1, "name") is None and lsp._position(path, 9, "x") is None


def test_only_installed_servers_are_found(workdir, monkeypatch):
    monkeypatch.setattr(lsp, "which", lambda name: None)
    assert lsp.find(workdir, ".py") is None and lsp.available(workdir) == []
    folder = workdir.joinpath(*lsp.LOCAL_BINS[0])
    folder.mkdir(parents=True)
    name = "pyright-langserver" + (".cmd" if sys.platform == "win32" else "")
    (folder / name).write_text("@echo off\n" if sys.platform == "win32" else "#!/bin/sh\n", encoding="utf-8")
    (folder / name).chmod(0o755)
    server, argv = lsp.find(workdir, ".py")
    assert server.name == "python" and Path(argv[0]).parent == folder and argv[1:] == ["--stdio"]
    assert lsp.find(workdir, ".txt") is None


@pytest.mark.parametrize("pull", [False, True])
async def test_diagnostics_come_from_the_server_and_follow_edits(workdir, box, fake_server, monkeypatch, pull):
    if pull:
        monkeypatch.setenv("FAKE_LSP_PULL", "1")
    target = workdir / "lib.fake"
    assert await lsp.diagnostics(box, target, policy=lsp.Policy()) == "no diagnostics from python (language server)".replace(
        "python", Path(sys.executable).stem)
    target.write_text("def target\nBUG here\n", encoding="utf-8")
    shown = await lsp.diagnostics(box, target, policy=lsp.Policy())
    assert "1 diagnostics" in shown and "lib.fake:2:1: error: BUG found here [fake-bug]" in shown
    assert len(lsp.running()) == 1, "the same server answered both"
    target.write_text("def target\n", encoding="utf-8")
    assert "no diagnostics" in await lsp.diagnostics(box, target, policy=lsp.Policy())


async def test_language_diagnostics_prefers_the_server_and_survives_without_one(workdir, box, fake_server, monkeypatch):
    (workdir / "lib.fake").write_text("BUG\n", encoding="utf-8")
    assert "fake-bug" in await registry.execute("language_diagnostics", {"path": "lib.fake"}, box)
    (workdir / "data.json").write_text("{}", encoding="utf-8")
    assert await registry.execute("language_diagnostics", {"path": "data.json"}, box) == "no JSON syntax errors"
    # A server that cannot start must not cost the syntax check that worked before it existed.
    monkeypatch.setattr(lsp, "SERVERS", (lsp.Server("python", {".py": "python"}, ((sys.executable, "-c", "raise SystemExit(3)"),)),))
    (workdir / "ok.py").write_text("x = 1\n", encoding="utf-8")
    if language._python():
        assert await language.diagnostics(box, "ok.py") == "no syntax diagnostics"


async def test_references_are_semantic_with_a_server_and_text_without(workdir, box, fake_server, monkeypatch):
    (workdir / "lib.fake").write_text("def target() {\n}\ncall target  # target in a comment\n", encoding="utf-8")
    semantic = await registry.execute("search_text", {"pattern": "target", "kind": "references"}, box)
    assert "language server" in semantic.splitlines()[-1]
    assert "lib.fake:1:" in semantic and "lib.fake:3:" in semantic and "use.fake:1:" in semantic
    assert "use.fake:2:" not in semantic, "a mention in a comment is not a reference"
    narrowed = await registry.execute("search_text", {"pattern": "target", "kind": "references", "path": "use.fake"}, box)
    assert "use.fake:1:" in narrowed and "lib.fake" not in narrowed
    monkeypatch.setattr(lsp, "SERVERS", ())
    text = await registry.execute("search_text", {"pattern": "target", "kind": "references"}, box)
    assert "use.fake:2:" in text and "language server" not in text


async def test_symbol_info_by_use_site_and_by_name(workdir, box, fake_server):
    (workdir / "lib.fake").write_text("def target() {\n}\n", encoding="utf-8")
    shown = await registry.execute("symbol_info", {"name": "target", "path": "use.fake", "line": 1}, box)
    assert "function target() -> fake" in shown and "defined at lib.fake:1" in shown
    by_name = await registry.execute("symbol_info", {"name": "target"}, box)
    assert "target at lib.fake:1" in by_name
    with pytest.raises(Exception, match="search_text"):
        await registry.execute("symbol_info", {"name": "other", "path": "use.fake", "line": 1}, box)
    with pytest.raises(Exception, match="no definition"):
        await registry.execute("symbol_info", {"name": "nowhere"}, box)


async def test_a_dead_server_is_replaced_and_a_failing_one_is_not_retried_at_once(workdir, box, fake_server, monkeypatch):
    target = workdir / "lib.fake"
    await lsp.diagnostics(box, target, policy=lsp.Policy())
    client = next(iter(lsp._clients.values()))
    client.process.kill()
    await client.process.wait()
    assert "no diagnostics" in await lsp.diagnostics(box, target, policy=lsp.Policy())
    await lsp.stop_all()
    assert lsp.running() == []
    starts = []
    real = asyncio.create_subprocess_exec

    async def counting(*argv, **kwargs):
        starts.append(argv)
        return await real(*argv, **kwargs)
    monkeypatch.setattr(asyncio, "create_subprocess_exec", counting)
    monkeypatch.setattr(lsp, "SERVERS", (lsp.Server("fake", {".fake": "fake"}, ((sys.executable, "-c", "raise SystemExit(3)"),)),))
    for _ in range(2):
        with pytest.raises(lsp.LspError):
            await lsp.diagnostics(box, target, policy=lsp.Policy())
    assert len(starts) == 1


async def test_file_tools_tell_a_running_server_what_changed(workdir, box, fake_server):
    await lsp.diagnostics(box, workdir / "lib.fake", policy=lsp.Policy())
    client = next(iter(lsp._clients.values()))
    sent = []
    original = client.notify

    async def notify(method, params):
        sent.append((method, params))
        await original(method, params)
    client.notify = notify
    (workdir / "gone.fake").touch()
    (workdir / "gone.fake").unlink()
    await lsp.note_changes([workdir / "use.fake", workdir / "gone.fake", workdir / "notes.txt"])
    assert sent == [("workspace/didChangeWatchedFiles", {"changes": [
        {"uri": lsp.to_uri(workdir / "use.fake"), "type": 2}, {"uri": lsp.to_uri(workdir / "gone.fake"), "type": 3}]})]


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX install layouts")
def test_sandbox_mounts_stay_narrow(tmp_path, monkeypatch):
    home = tmp_path / "home"
    monkeypatch.setattr(Path, "home", classmethod(lambda cls: home))
    monkeypatch.setattr(paths, "home", lambda: home / ".local" / "share" / "eirene")
    workspace = tmp_path / "ws"
    workspace.mkdir()

    def program(path: Path, text="\x7fELF") -> str:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        path.chmod(0o755)
        return str(path)
    venv = home / ".local" / "share" / "pipx" / "venvs" / "pyright"
    (venv / "pyvenv.cfg").parent.mkdir(parents=True)
    (venv / "pyvenv.cfg").write_text("", encoding="utf-8")
    real = program(venv / "bin" / "pyright-langserver")
    link = home / ".local" / "bin" / "pyright-langserver"
    link.parent.mkdir(parents=True)
    link.symlink_to(real)
    assert lsp._program_mounts(str(link), workspace) == (real, [venv]), "a tool's own environment, by its real path"
    assert lsp._program_mounts(program(home / ".cargo" / "bin" / "tool"), workspace)[1] == [home / ".cargo" / "bin"], \
        "never the folder that also holds cargo credentials"
    assert lsp._program_mounts(program(home / ".local" / "bin" / "plain"), workspace)[1] == [home / ".local" / "bin"]
    assert lsp._program_mounts(program(workspace / "node_modules" / ".bin" / "srv"), workspace)[1] == []
    assert lsp._program_mounts("/usr/bin/env", workspace)[1] == []
    with pytest.raises(lsp.LspError):
        lsp._program_mounts(program(home / "srv"), workspace)


def test_a_server_matters_only_where_its_language_is_used(workdir, fake_server):
    assert lsp.relevant(workdir) == ["fake"]
    for path in workdir.glob("*.fake"):
        path.unlink()
    assert lsp.relevant(workdir) == []
    (workdir / "src").mkdir()
    (workdir / "src" / "deep.fake").touch()
    assert lsp.relevant(workdir) == ["fake"], "one folder down still counts"


def test_symbol_info_is_offered_only_with_a_server_and_not_mid_session(workdir, fake_server, monkeypatch):
    from test_agent import Script, build
    from eirene.providers.base import Done, TextDelta
    runner = build(workdir, Script([TextDelta("hi"), Done("stop")]))
    assert "symbol_info" in {spec["name"] for spec in runner.tool_specs()}
    monkeypatch.setattr(lsp, "SERVERS", ())
    assert "symbol_info" in {spec["name"] for spec in runner.tool_specs()}, "a session's tool list stays as it started"
    fresh = build(workdir, Script([TextDelta("hi"), Done("stop")]))
    assert "symbol_info" not in {spec["name"] for spec in fresh.tool_specs()}


async def test_several_definitions_are_listed_apart(workdir, box, fake_server):
    (workdir / "lib.fake").write_text("def target() {\n}\n", encoding="utf-8")
    (workdir / "again.fake").write_text("def target() {\n}\n", encoding="utf-8")
    shown = await lsp.references(box, "target", [(workdir / "lib.fake", 1), (workdir / "again.fake", 1)],
                                 policy=lsp.Policy())
    assert shown.count("lib.fake:1:") == 1, "a place is listed once however many definitions reach it"
