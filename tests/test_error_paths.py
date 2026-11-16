"""Failures a user will meet on any OS end as a clear tool result, never a traceback or a hang."""

import asyncio
import os
import stat
import sys

import pytest

from eirene.core.errors import EireneError, ToolError
from eirene.tools import isolation, processes, registry, shell

WINDOWS = sys.platform == "win32"
ODD = "dossier été/файл 文件.txt"
# How the host shell runs this Python: PowerShell needs the call operator before a quoted path.
PYTHON = f'& "{sys.executable}"' if WINDOWS else f'"{sys.executable}"'


async def run(name, args, box, **kwargs):
    try:
        return await registry.execute(name, args, box, **kwargs), None
    except EireneError as exc:
        return None, exc.user_message()


async def test_a_command_that_does_not_exist_reports_it(workdir, box):
    result = await shell.run("eirene-no-such-program-xyz --version", workdir, timeout=30)
    assert not result.ok and result.exit_code not in (None, 0)
    text = result.output.lower()
    assert "eirene-no-such-program-xyz" in text
    assert any(word in text for word in ("not found", "not recognized", "no such file")), text


async def test_paths_with_spaces_and_other_alphabets_round_trip(workdir, box):
    written, error = await run("write_file", {"path": ODD, "content": "première ligne\nвторая\n"}, box)
    assert error is None and (workdir / ODD).read_text(encoding="utf-8") == "première ligne\nвторая\n"
    edited, error = await run("edit_file", {"path": ODD, "old_string": "вторая", "new_string": "第二"}, box)
    assert error is None
    shown, error = await run("read_file", {"path": ODD}, box)
    assert error is None and "第二" in shown and "première" in shown
    found, error = await run("search_text", {"pattern": "第二", "literal": True}, box)
    assert error is None and "файл 文件.txt" in found
    listed, error = await run("glob", {"pattern": "**/*.txt"}, box)
    assert error is None and "dossier été" in listed


async def test_a_command_sees_such_a_path_too(workdir, box):
    (workdir / "dossier été").mkdir()
    (workdir / ODD).write_text("bonjour\n", encoding="utf-8")
    command = (f"Get-Content -LiteralPath '{ODD}'" if WINDOWS else f"cat '{ODD}'")
    result = await shell.run(command, workdir, timeout=30, shell_name="powershell" if WINDOWS else "auto")
    assert result.ok and "bonjour" in result.output, result.output


async def test_a_write_that_is_not_permitted_says_so_and_changes_nothing(workdir, box):
    target = workdir / "locked.txt"
    target.write_text("keep\n", encoding="utf-8")
    if WINDOWS:
        handle = os.open(target, os.O_RDWR)             # an open handle without delete sharing
        import msvcrt
        msvcrt.locking(handle, msvcrt.LK_NBLCK, 1)
    else:
        if os.geteuid() == 0:
            pytest.skip("root ignores file modes")
        workdir.chmod(stat.S_IRUSR | stat.S_IXUSR)      # no new files, no replacing this one
    try:
        _, error = await run("write_file", {"path": "locked.txt", "content": "changed\n"}, box)
        _, created = await run("write_file", {"path": "fresh.txt", "content": "x\n"}, box)
    finally:
        if WINDOWS:
            msvcrt.locking(handle, msvcrt.LK_UNLCK, 1)
            os.close(handle)
        else:
            workdir.chmod(stat.S_IRWXU)
    if not WINDOWS:
        assert error and created, "both writes must fail in a read-only folder"
        assert not (workdir / "fresh.txt").exists()
    if error:
        assert "Traceback" not in error and "locked.txt" in error, error
        assert target.read_text(encoding="utf-8") == "keep\n"


async def test_a_child_killed_from_outside_ends_the_command_as_a_failure(workdir, box):
    script = "import os,time; print(os.getpid(), flush=True); time.sleep(60)"
    task = asyncio.create_task(shell.run(f"{PYTHON} -c '{script}'", workdir, timeout=40))
    pid = 0
    for _ in range(100):
        await asyncio.sleep(0.1)
        for item in processes._processes.values():
            text = item.capture.text().strip() if item.capture else ""
            if item.running and text.isdigit():
                pid = int(text)
        if pid:
            break
    assert pid, "the child never reported its pid"
    if WINDOWS:
        proc = await asyncio.create_subprocess_exec("taskkill", "/F", "/PID", str(pid),
                                                    stdout=asyncio.subprocess.DEVNULL, stderr=asyncio.subprocess.DEVNULL)
        await proc.wait()
    else:
        import signal
        os.kill(pid, signal.SIGKILL)
    result = await asyncio.wait_for(task, 20)
    assert not result.ok and not result.timed_out, "a killed child is a failure, reported at once"


@pytest.mark.skipif(WINDOWS, reason="POSIX isolation backends")
def test_a_missing_sandbox_backend_refuses_instead_of_running_unsandboxed(workdir, monkeypatch):
    monkeypatch.setattr(isolation.shutil, "which", lambda name: None)
    with pytest.raises(ToolError, match="no unsandboxed fallback"):
        isolation.command("echo hi", workdir, backend="auto")


@pytest.mark.skipif(WINDOWS, reason="POSIX isolation backends")
async def test_that_refusal_reaches_the_model_as_a_tool_error(workdir, box, monkeypatch):
    monkeypatch.setattr(isolation.shutil, "which", lambda name: None)
    result, error = await run("run_command", {"command": "echo hi"}, box, isolation="auto", isolate_network=True)
    text = error or result
    assert "Traceback" not in text and ("isolation" in text.lower() or "bwrap" in text.lower() or "sandbox" in text.lower()), text


@pytest.mark.skipif(not WINDOWS, reason="Windows console encodings")
async def test_output_survives_a_legacy_console_code_page(workdir, box):
    (workdir / "say.py").write_text("print('naïve — 文件 ✓')\n", encoding="utf-8")
    result = await shell.run(f"{PYTHON} say.py", workdir, timeout=30,
                             env={"PYTHONIOENCODING": "", "PYTHONUTF8": ""})
    assert "Traceback" not in result.output or "UnicodeEncodeError" in result.output
    assert result.exit_code is not None, "the command must finish either way"
    forced = await shell.run(f"{PYTHON} -X utf8 say.py", workdir, timeout=30)
    assert forced.ok and "文件" in forced.output, forced.output


def test_powershell_serialized_errors_read_as_plain_text():
    raw = ('#< CLIXML\n\n<Objs Version="1.1.0.1" xmlns="http://schemas.microsoft.com/powershell/2004/04">'
           '<S S="Error">At line:2 char:63_x000D__x000A_</S>'
           '<S S="Error">Unexpected token &apos;noEmit&apos; in expression._x000D__x000A_</S></Objs>')
    assert shell.plain_clixml("kept\n" + raw) == "kept\nAt line:2 char:63\nUnexpected token 'noEmit' in expression.\n"
    assert shell.plain_clixml("nothing special") == "nothing special"


@pytest.mark.skipif(not WINDOWS, reason="PowerShell parse errors")
async def test_a_command_powershell_cannot_parse_fails_readably(workdir, box):
    result = await shell.run('"quoted program" --flag', workdir, timeout=30, shell_name="powershell")
    assert not result.ok and "CLIXML" not in result.output and "_x000D_" not in result.output
    assert "Unexpected token" in result.output, result.output


async def test_nobody_is_asked_to_approve_an_edit_that_cannot_apply(workdir):
    from eirene.core.modes import Mode
    from eirene.providers.base import Done, TextDelta, ToolCall
    from test_agent import Script, build, drive
    (workdir / "a.py").write_text("alpha\n", encoding="utf-8")
    asked = []

    async def approve(*args, **kwargs):
        asked.append(args)
        return "yes"
    provider = Script([ToolCall("c1", "edit_file", {"path": "a.py", "old_string": "not there", "new_string": "x"}), Done("tool_use")],
                      [TextDelta("ok"), Done("stop")])
    runner = build(workdir, provider)
    runner.mode, runner.approve = Mode.MANUAL, approve
    await drive(runner)
    assert asked == [], "the edit was already known not to match"
    result = next(m for m in runner.session.messages if m.get("role") == "tool")
    assert result["is_error"] and "a.py" in result["content"]
    assert (workdir / "a.py").read_text(encoding="utf-8") == "alpha\n"
