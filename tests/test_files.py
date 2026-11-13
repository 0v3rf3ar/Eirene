"""Sandboxed file tools."""

from __future__ import annotations

import pytest

from eirene.core.errors import SandboxError, ToolError
from eirene.tools import files, registry


def test_write_then_read(box, workdir):
    files.write_file(box, "a.txt", "one\ntwo\n")
    assert (workdir / "a.txt").read_text() == "one\ntwo\n"
    body = files.read_file(box, "a.txt")
    assert "1\tone" in body and "2\ttwo" in body


def test_write_creates_parents(box, workdir):
    files.write_file(box, "deep/nest/a.txt", "x")
    assert (workdir / "deep" / "nest" / "a.txt").exists()


def test_write_outside_rejected(box, outside):
    with pytest.raises(SandboxError):
        files.write_file(box, str(outside / "bad.txt"), "x")


def test_read_missing_file(box):
    with pytest.raises(ToolError):
        files.read_file(box, "nope.txt")


def test_read_directory_rejected(box, workdir):
    (workdir / "sub").mkdir()
    with pytest.raises(ToolError):
        files.read_file(box, "sub")


def test_read_binary_rejected(box, workdir):
    (workdir / "b.bin").write_bytes(bytes(range(256)) * 40)
    with pytest.raises(ToolError):
        files.read_file(box, "b.bin")


def test_read_offset_and_limit(box):
    files.write_file(box, "n.txt", "\n".join(str(i) for i in range(100)))
    body = files.read_file(box, "n.txt", offset=10, limit=5)
    assert "11\t10" in body
    assert "more lines" in body


def test_edit_replaces_once(box, workdir):
    files.write_file(box, "e.txt", "alpha beta alpha")
    with pytest.raises(ToolError):
        files.edit_file(box, "e.txt", "alpha", "gamma")
    files.edit_file(box, "e.txt", "alpha beta", "gamma beta")
    assert (workdir / "e.txt").read_text() == "gamma beta alpha"


def test_edit_replace_all(box, workdir):
    files.write_file(box, "e.txt", "a a a")
    files.edit_file(box, "e.txt", "a", "b", replace_all=True)
    assert (workdir / "e.txt").read_text() == "b b b"


def test_edit_missing_string(box):
    files.write_file(box, "e.txt", "hello")
    with pytest.raises(ToolError):
        files.edit_file(box, "e.txt", "goodbye", "hi")


def test_edit_identical_strings_rejected(box):
    files.write_file(box, "e.txt", "hello")
    with pytest.raises(ToolError):
        files.edit_file(box, "e.txt", "hello", "hello")


def test_list_dir(box, workdir):
    (workdir / "sub").mkdir()
    files.write_file(box, "z.txt", "x")
    body = files.list_dir(box, ".")
    assert "sub/" in body and "z.txt" in body


def test_list_missing_dir(box):
    with pytest.raises(ToolError):
        files.list_dir(box, "nope")


def test_glob_finds_and_skips_noise(box, workdir):
    files.write_file(box, "src/a.py", "x")
    files.write_file(box, "node_modules/b.py", "x")
    body = files.glob_files(box, "**/*.py")
    assert "a.py" in body
    assert "node_modules" not in body


def test_glob_absolute_pattern_rejected(box):
    with pytest.raises(ToolError):
        files.glob_files(box, "/etc/*")


def test_glob_no_match(box):
    assert "no matches" in files.glob_files(box, "*.nothing")


def test_diff_preview_shows_change(box):
    files.write_file(box, "d.txt", "one\n")
    diff = files.diff_preview(box, "d.txt", "two\n")
    assert "-one" in diff and "+two" in diff


def test_diff_preview_of_new_file(box):
    diff = files.diff_preview(box, "new.txt", "hello\n")
    assert "+hello" in diff


def test_touched_path():
    assert registry.touched_path("write_file", {"path": "a.txt"}) == "a.txt"
    assert registry.touched_path("read_file", {"path": "a.txt"}) is None


def test_escape_detection(box, outside):
    assert registry.sandbox_escape("write_file", {"path": str(outside / "x")}, box)
    assert not registry.sandbox_escape("write_file", {"path": "x"}, box)


def test_dangerous_command_flagged(box):
    assert registry.sandbox_escape("run_command", {"command": "rm -rf /"}, box)


def test_indirect_and_multiline_shell_requires_approval(box):
    assert "indirect" in registry.sandbox_escape(
        "run_command", {"command": "echo $(whoami)"}, box)
    assert "multiple" in registry.sandbox_escape(
        "run_command", {"command": "echo one\necho two"}, box)


def test_isolated_commands_may_use_expansion_and_several_lines(box):
    """The kernel confines them; asking would offer full host access for ordinary PowerShell."""
    for command in ('"Files: $($files.Count)"', 'Write-Output "a`tb"', "$files = Get-ChildItem\n$files.Count",
                    "echo $(whoami)"):
        assert registry.sandbox_escape("run_command", {"command": command}, box, isolated=True) == ""
    assert registry.sandbox_escape("run_command", {"command": "rm -rf /"}, box, isolated=True)
    assert registry.sandbox_escape("run_command", {"command": "rm /etc/hosts"}, box, isolated=True)


def test_ordinary_command_not_flagged(box):
    assert not registry.sandbox_escape("run_command", {"command": "ls -la"}, box)
    assert not registry.sandbox_escape("run_command", {"command": "python3 app.py"}, box)


def test_outside_write_command_flagged(box):
    assert registry.sandbox_escape("run_command", {"command": "rm /etc/hosts"}, box)


def test_redirect_outside_flagged(box):
    assert registry.sandbox_escape("run_command", {"command": "echo x > /tmp/zzz"}, box)


async def test_execute_dispatch(box, workdir, config):
    out = await registry.execute("write_file", {"path": "t.txt", "content": "hi"}, box)
    assert "created" in out
    out = await registry.execute("run_command", {"command": "echo run"}, box)
    assert "run" in out


async def test_execute_unknown_tool(box):
    with pytest.raises(ToolError):
        await registry.execute("nope", {}, box)


async def test_execute_bad_arguments(box):
    with pytest.raises(ToolError):
        await registry.execute("read_file", {}, box)


async def test_execute_refused_command_raises(box):
    with pytest.raises(ToolError):
        await registry.execute("run_command", {"command": "top"}, box)


def test_specs_hide_exec_in_plan_mode():
    names = {spec["name"] for spec in registry.specs(include_exec=False)}
    assert "run_command" not in names
    assert "read_file" in names


def test_size_aware_read_and_focused_tail(box, workdir):
    (workdir / "large.txt").write_text("\n".join(f"row {i}" for i in range(500)))
    body = files.read_file(box, "large.txt", max_chars=1000)
    assert len(body) <= 1000
    assert "500 lines" in body and "bytes" in body
    assert "continue with offset=" in body
    tail = files.read_file(box, "large.txt", tail=True, limit=3, max_chars=1000)
    assert "498\trow 497" in tail and "500\trow 499" in tail
    assert "row 0\n" not in tail


def test_pattern_read_includes_neighbors(box, workdir):
    (workdir / "a.txt").write_text("before\ntarget\nafter\nunrelated\n")
    body = files.read_file(box, "a.txt", pattern="target", context=1)
    assert "1\tbefore" in body and "2\ttarget" in body and "3\tafter" in body
    assert "unrelated" not in body


@pytest.mark.parametrize("unit", ["abcdef", "سلام漢字"])
def test_long_line_can_be_read_without_losing_bytes(box, workdir, unit):
    import re
    data = unit * 1000
    (workdir / "long.txt").write_text(data, encoding="utf-8")
    body = files.read_file(box, "long.txt", max_chars=700)
    fragments = [body.split("1\t", 1)[1].split("\n…", 1)[0]]
    while match := re.search(r"byte_offset=(\d+)", body):
        body = files.read_file(box, "long.txt", max_chars=700, byte_offset=int(match[1]))
        fragments.append(body.split("\n", 1)[1].split("\nContinue", 1)[0].split("\n(end", 1)[0])
        assert len(body) <= 700
    assert "".join(fragments) == data


def test_unicode_text_is_readable_and_controls_are_removed(box, workdir):
    (workdir / "unicode.txt").write_text("سلام دنیا\n漢字\n\x1b]52;c;unsafe\x07text\n", encoding="utf-8")
    body = files.read_file(box, "unicode.txt")
    assert "سلام دنیا" in body and "漢字" in body
    assert "\x1b" not in body and "\x07" not in body and "unsafe" not in body


def test_small_file_with_many_short_lines_is_read_fully(box, workdir):
    (workdir / "short.txt").write_text("x\n" * 2100)
    body = files.read_file(box, "short.txt")
    assert "2100\tx" in body
    assert "(end of file)" in body
    assert "continue" not in body


def test_tail_retains_end_when_requested_lines_exceed_budget(box, workdir):
    (workdir / "tail.txt").write_text("\n".join(f"row {i} " + "x" * 100 for i in range(100)))
    body = files.read_file(box, "tail.txt", tail=True, limit=100, max_chars=700)
    assert len(body) <= 700
    assert "100\trow 99" in body
    assert "earlier lines omitted" in body


def test_patch_tool_is_removed():
    assert "apply_patch" not in registry.BY_NAME
    assert all(tool.name != "apply_patch" for tool in registry.TOOLS)


async def test_removed_patch_cannot_execute(box):
    with pytest.raises(ToolError):
        await registry.execute("apply_patch", {"patch": "anything"}, box)


def test_edit_empty_search_cannot_insert_everywhere(box, workdir):
    files.write_file(box, "a.txt", "hello")
    with pytest.raises(ToolError, match="must not be empty"):
        files.edit_file(box, "a.txt", "", "bad")
    assert (workdir / "a.txt").read_text() == "hello"


async def test_edit_requires_explicit_replacement(box, workdir):
    files.write_file(box, "a.txt", "hello")
    with pytest.raises(ToolError, match="must be strings"):
        await registry.execute("edit_file", {"path": "a.txt", "old_string": "hello"}, box)
    assert (workdir / "a.txt").read_text() == "hello"


def test_edit_preserves_crlf_from_normalized_reader_text(box, workdir):
    target = workdir / "a.txt"
    target.write_bytes(b"one\r\ntwo\r\nthree\r\n")
    files.edit_file(box, "a.txt", "one\ntwo", "one\nchanged")
    assert target.read_bytes() == b"one\r\nchanged\r\nthree\r\n"


@pytest.mark.parametrize("operation,code,message", [
    ("fsync", 28, "disk full"),
    ("replace", 13, "permission denied"),
    ("replace", 30, "read-only filesystem"),
    ("replace", 5, "I/O error"),
])
def test_edit_os_failures_preserve_original(box, workdir, monkeypatch, operation, code, message):
    import os
    target = workdir / "a.txt"
    target.write_bytes(b"hello\n")
    def fail(*args, **kwargs):
        raise OSError(code, os.strerror(code))
    monkeypatch.setattr(files.os, operation, fail)
    with pytest.raises(ToolError, match=message):
        files.edit_file(box, "a.txt", "hello", "updated")
    assert target.read_bytes() == b"hello\n"
    assert not list(workdir.glob(".eirene-edit-*"))


def test_edit_partial_write_failure_preserves_original(box, workdir, monkeypatch):
    import errno
    target = workdir / "a.txt"
    target.write_bytes(b"hello")
    original_factory = files.tempfile.NamedTemporaryFile
    class BrokenWriter:
        def __init__(self, wrapped):
            self.wrapped = wrapped
            self.name = wrapped.name
        def __enter__(self):
            self.wrapped.__enter__()
            return self
        def __exit__(self, *args):
            return self.wrapped.__exit__(*args)
        def write(self, data):
            self.wrapped.write(data[:2])
            raise OSError(errno.ENOSPC, "No space left on device")
    monkeypatch.setattr(files.tempfile, "NamedTemporaryFile",
                        lambda **kwargs: BrokenWriter(original_factory(**kwargs)))
    with pytest.raises(ToolError, match="disk full"):
        files.edit_file(box, "a.txt", "hello", "updated")
    assert target.read_bytes() == b"hello"
    assert not list(workdir.glob(".eirene-edit-*"))


def test_edit_detects_concurrent_change(box, workdir, monkeypatch):
    target = workdir / "a.txt"
    target.write_text("hello")
    fsync = files.os.fsync
    def concurrent_write(fd):
        fsync(fd)
        target.write_text("someone else's change")
    monkeypatch.setattr(files.os, "fsync", concurrent_write)
    with pytest.raises(ToolError, match="file changed"):
        files.edit_file(box, "a.txt", "hello", "updated")
    assert target.read_text() == "someone else's change"
    assert not list(workdir.glob(".eirene-edit-*"))


def test_edit_preserves_executable_mode(box, workdir):
    import stat
    target = workdir / "a.sh"
    target.write_text("hello")
    target.chmod(0o751)
    files.edit_file(box, "a.sh", "hello", "updated")
    assert stat.S_IMODE(target.stat().st_mode) == 0o751


@pytest.mark.parametrize("body,message", [(b"hello\xff", "invalid UTF-8"),
                                           (b"hello\x00", "binary file")])
def test_edit_rejects_non_text(box, workdir, body, message):
    target = workdir / "a.txt"
    target.write_bytes(body)
    with pytest.raises(ToolError, match=message):
        files.edit_file(box, "a.txt", "hello", "updated")
    assert target.read_bytes() == body


def test_edit_rejects_non_boolean_replace_all(box, workdir):
    files.write_file(box, "a.txt", "hello hello")
    with pytest.raises(ToolError, match="boolean"):
        files.edit_file(box, "a.txt", "hello", "updated", "false")
    assert (workdir / "a.txt").read_text() == "hello hello"


def test_preview_does_not_claim_ambiguous_edit(box):
    files.write_file(box, "a.txt", "hello hello")
    assert "2 matches" in files.edit_preview(box, "a.txt", "hello", "updated")


def test_preview_matches_crlf_edit(box, workdir):
    (workdir / "a.txt").write_bytes(b"one\r\ntwo\r\n")
    preview = files.edit_preview(box, "a.txt", "one\ntwo", "one\nchanged")
    assert "-two" in preview and "+changed" in preview
    files.edit_file(box, "a.txt", "one\ntwo", "one\nchanged")
    assert (workdir / "a.txt").read_bytes() == b"one\r\nchanged\r\n"


@pytest.mark.parametrize("code,message", [(13, "permission denied"), (122, "quota exceeded")])
def test_edit_temp_creation_failure_preserves_original(box, workdir, monkeypatch, code, message):
    import errno
    if code == 122:
        code = errno.EDQUOT
    target = workdir / "a.txt"
    target.write_text("hello")
    def fail(**kwargs):
        raise OSError(code, "storage failure")
    monkeypatch.setattr(files.tempfile, "NamedTemporaryFile", fail)
    with pytest.raises(ToolError, match=message):
        files.edit_file(box, "a.txt", "hello", "updated")
    assert target.read_text() == "hello"


def test_edit_cleanup_failure_reports_both_errors(box, workdir, monkeypatch):
    import errno
    target = workdir / "a.txt"
    target.write_text("hello")
    def full(*args):
        raise OSError(errno.ENOSPC, "No space left on device")
    unlink = type(target).unlink
    def denied(path, *args, **kwargs):
        if path.name.startswith(".eirene-edit-"):
            raise PermissionError(errno.EACCES, "Permission denied")
        return unlink(path, *args, **kwargs)
    monkeypatch.setattr(files.os, "fsync", full)
    monkeypatch.setattr(type(target), "unlink", denied)
    with pytest.raises(ToolError, match="disk full.*temporary cleanup failed"):
        files.edit_file(box, "a.txt", "hello", "updated")
    assert target.read_text() == "hello"
    for temporary in workdir.glob(".eirene-edit-*"):
        unlink(temporary)


def test_edit_missing_and_directory_targets(box, workdir):
    with pytest.raises(ToolError, match="missing"):
        files.edit_file(box, "missing.txt", "hello", "updated")
    with pytest.raises(ToolError, match="regular text file"):
        files.edit_file(box, ".", "hello", "updated")


def test_edit_hard_link_is_not_silently_broken(box, workdir):
    target = workdir / "a.txt"
    target.write_text("hello")
    (workdir / "alias.txt").hardlink_to(target)
    with pytest.raises(ToolError, match="hard-linked"):
        files.edit_file(box, "a.txt", "hello", "updated")
    assert target.read_text() == "hello"
    assert (workdir / "alias.txt").read_text() == "hello"


def test_edit_surrogate_replacement_leaves_original(box, workdir):
    target = workdir / "a.txt"
    target.write_text("hello")
    with pytest.raises(ToolError, match="invalid Unicode"):
        files.edit_file(box, "a.txt", "hello", "\ud800")
    assert target.read_text() == "hello"


@pytest.mark.parametrize("exists", [False, True])
@pytest.mark.parametrize("operation,code", [("fsync", 28), ("replace", 13)])
def test_write_failure_never_truncates_target(box, workdir, monkeypatch, exists, operation, code):
    import os
    if not exists and operation == "replace":
        operation = "link"
    target = workdir / "a.txt"
    if exists:
        target.write_bytes(b"original\r\n")
    def fail(*args):
        raise OSError(code, os.strerror(code))
    monkeypatch.setattr(files.os, operation, fail)
    with pytest.raises(ToolError, match="not committed"):
        files.write_file(box, "a.txt", "replacement" * 1000)
    if exists:
        assert target.read_bytes() == b"original\r\n"
    else:
        assert not target.exists()
    assert not list(workdir.glob(".eirene-edit-*"))


def test_write_cannot_overwrite_concurrent_creation(box, workdir, monkeypatch):
    target = workdir / "a.txt"
    link = files.os.link
    def create_then_link(source, destination):
        target.write_text("concurrent")
        return link(source, destination)
    monkeypatch.setattr(files.os, "link", create_then_link)
    with pytest.raises(ToolError, match="target appeared"):
        files.write_file(box, "a.txt", "replacement")
    assert target.read_text() == "concurrent"
    assert not list(workdir.glob(".eirene-edit-*"))


def test_write_preserves_existing_mode(box, workdir):
    import stat
    target = workdir / "a.sh"
    target.write_text("original")
    target.chmod(0o751)
    files.write_file(box, "a.sh", "replacement")
    assert target.read_text() == "replacement"
    assert stat.S_IMODE(target.stat().st_mode) == 0o751


@pytest.mark.parametrize("tool,args", [
    ("edit_file", {"old_string": "hello", "new_string": "updated"}),
    ("write_file", {"content": "rewritten"}),
])
async def test_execution_rejects_stale_preview(box, workdir, tool, args):
    target = workdir / "a.txt"
    target.write_text("hello")
    args = dict(args, path="a.txt")
    preview, version = registry.prepare_change(tool, args, box)
    assert "hello" in preview
    target.write_text("hello from another editor")
    with pytest.raises(ToolError, match="changed since the preview"):
        await registry.execute(tool, args, box, expected_file=version)
    assert target.read_text() == "hello from another editor"


async def test_creation_preview_rejects_new_file(box, workdir):
    args = {"path": "a.txt", "content": "new"}
    _, version = registry.prepare_change("write_file", args, box)
    (workdir / "a.txt").write_text("concurrent")
    with pytest.raises(ToolError, match="changed since the preview"):
        await registry.execute("write_file", args, box, expected_file=version)
    assert (workdir / "a.txt").read_text() == "concurrent"


def test_null_and_stream_redirects_are_not_an_escape(box):
    from eirene.tools.registry import sandbox_escape
    for command in ("git log --oneline 2>/dev/null", "cat notes.txt > /dev/null",
                    "git status 2> /dev/stderr", "echo hi >/dev/fd/2"):
        assert sandbox_escape("run_command", {"command": command}, box) == "", command
    assert "touches /etc/passwd" in sandbox_escape(
        "run_command", {"command": "git show > /etc/passwd"}, box)
    assert "touches /dev/sda1" in sandbox_escape(
        "run_command", {"command": "cp x /dev/sda1"}, box)


def test_windows_switches_are_not_paths_outside_the_workspace(box, monkeypatch):
    """"rmdir /s /q build" once asked to leave the sandbox, as if /s were C:\\s."""
    monkeypatch.setattr(registry.shell, "IS_WINDOWS", True)
    for command in ("rmdir /s /q build", "mkdir /p out", "cmd /c rmdir /s /q build", "robocopy src dst /MIR"):
        assert registry.sandbox_escape("run_command", {"command": command}, box, isolated=True) == "", command
    assert registry.sandbox_escape("run_command", {"command": "mv a.txt /archive/a.txt"}, box, isolated=True)


def test_quoted_text_is_not_a_path(box):
    assert registry.sandbox_escape("run_command", {"command": 'git commit -m "fix /api route"'}, box) == ""
    assert registry.sandbox_escape("run_command", {"command": 'rm "/etc/hosts"'}, box)


def test_only_wiping_the_root_counts_as_rm_rf_slash(box):
    inside = str(box.root / "build")
    assert registry.sandbox_escape("run_command", {"command": f"rm -rf {inside}"}, box) == ""
    for command in ("rm -rf /", "rm -rf /*", "rm -fr / --no-preserve-root"):
        assert "rm -rf /" in registry.sandbox_escape("run_command", {"command": command}, box), command
    assert registry.sandbox_escape("run_command", {"command": "rm -rf /tmp/elsewhere"}, box)


def test_edit_files_applies_every_edit_across_files(box, workdir):
    (workdir / "a.py").write_text("alpha\nbeta\n")
    (workdir / "b.py").write_text("one\ntwo\n")
    result = files.edit_files(box, [
        {"path": "a.py", "old_string": "alpha", "new_string": "ALPHA"},
        {"path": "b.py", "old_string": "two", "new_string": "2"},
        {"path": "a.py", "old_string": "ALPHA\nbeta", "new_string": "ALPHA\nBETA"},
    ])
    assert (workdir / "a.py").read_text() == "ALPHA\nBETA\n"
    assert (workdir / "b.py").read_text() == "one\n2\n"
    assert result.startswith("edited 2 files (3 replacements)")


def test_edit_files_writes_nothing_when_any_edit_fails(box, workdir):
    (workdir / "a.py").write_text("alpha\n")
    (workdir / "b.py").write_text("one\n")
    with pytest.raises(ToolError, match=r"edit 2 \(b\.py\).*no match.*nothing was written"):
        files.edit_files(box, [
            {"path": "a.py", "old_string": "alpha", "new_string": "ALPHA"},
            {"path": "b.py", "old_string": "missing", "new_string": "x"},
        ])
    assert (workdir / "a.py").read_text() == "alpha\n"
    assert (workdir / "b.py").read_text() == "one\n"


def test_edit_files_rolls_back_when_a_write_fails(box, workdir, monkeypatch):
    (workdir / "a.py").write_text("alpha\n")
    (workdir / "b.py").write_text("one\n")
    real = files._atomic_write
    calls = []

    def flaky(box_, path, version, encoded):
        calls.append(path)
        if len(calls) == 2:
            raise ToolError("disk full")
        return real(box_, path, version, encoded)

    monkeypatch.setattr(files, "_atomic_write", flaky)
    with pytest.raises(ToolError, match="rolled back"):
        files.edit_files(box, [
            {"path": "a.py", "old_string": "alpha", "new_string": "ALPHA"},
            {"path": "b.py", "old_string": "one", "new_string": "1"},
        ])
    monkeypatch.setattr(files, "_atomic_write", real)
    assert (workdir / "a.py").read_text() == "alpha\n"
    assert (workdir / "b.py").read_text() == "one\n"


def test_edit_files_rejects_outside_paths_and_bad_shapes(box, workdir, outside):
    (outside / "x.txt").write_text("x")
    with pytest.raises(ToolError, match="outside"):
        files.edit_files(box, [{"path": str(outside / "x.txt"), "old_string": "x", "new_string": "y"}])
    assert (outside / "x.txt").read_text() == "x"
    for bad in ([], "nope", [{"path": "a.py"}], [{"old_string": "a", "new_string": "b"}]):
        with pytest.raises(ToolError):
            files.edit_files(box, bad)


def test_edit_files_preview_and_tool_plumbing(box, workdir):
    (workdir / "a.py").write_text("alpha\n")
    (workdir / "b.py").write_text("one\n")
    args = {"edits": [{"path": "a.py", "old_string": "alpha", "new_string": "ALPHA"},
                      {"path": "b.py", "old_string": "one", "new_string": "1"}]}
    registry.validate_arguments("edit_files", args)
    assert registry.escape_paths("edit_files", args) == ["a.py", "b.py"]
    assert registry.describe("edit_files", args, box) == "a.py, b.py"
    assert registry.sandbox_escape("edit_files", args, box) == ""
    outside_args = {"edits": [{"path": "/etc/hosts", "old_string": "a", "new_string": "b"}]}
    assert "outside" in registry.sandbox_escape("edit_files", outside_args, box)
    body, versions = registry.prepare_change("edit_files", args, box)
    assert "+ALPHA" in body and "+1" in body and len(versions) == 2
    # A file edited between preview and execution is refused, not overwritten.
    (workdir / "b.py").write_text("changed\n")
    with pytest.raises(ToolError, match="changed since the preview"):
        files.edit_files(box, args["edits"], expected=versions)
    assert (workdir / "a.py").read_text() == "alpha\n"


@pytest.mark.parametrize("command", [
    'bash -c "rm -rf /etc/x"', "sh -c 'echo hi > /etc/passwd'",
    'sudo bash -lc "mv /etc/a /etc/b"', 'eval "rm -rf /etc/x"'])
def test_a_script_handed_to_a_shell_is_read_like_the_rest_of_the_command(box, command):
    assert "outside" in registry.sandbox_escape("run_command", {"command": command}, box)


@pytest.mark.parametrize("command", [
    'git commit -m "fix /etc handling"', 'bash -c "echo hi"', 'bash -c "ls /etc"'])
def test_quoted_text_and_harmless_scripts_do_not_ask(box, command):
    assert not registry.sandbox_escape("run_command", {"command": command}, box)
