"""cron: the scheduler for Linux systems that do not run systemd (Alpine, Void, Devuan, ...).

Each routine is one line in the user's crontab, tagged "#eirene:<id>", that runs a small
POSIX sh launcher kept in the data directory. The launcher carries what a crontab line
cannot: the environment, the working folder, interval gating and the startup delay.
BusyBox cron (Alpine's default) has no "@reboot", so startup routines use OpenRC's
"local" service there instead.
"""

from __future__ import annotations

import os
import shlex
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from ..core import paths
from ..core.errors import SchedulerError
from ..core.subprocesses import external_environment
from .base import Backend, Schedule, Task, quoted_command
from . import linux_init

PAUSED = "#paused# "
LOCAL_DIR = Path("/etc/local.d")
BOOT_DELAY = 120  # seconds; the network and the rest of boot need a moment


class CronBackend(Backend):
    """Manages crontab entries tagged with the routine id."""

    name = "cron"

    def __init__(self, init: str = "unknown") -> None:
        self.init = init

    # -- public interface -------------------------------------------------

    def validate(self, schedule: Schedule) -> None:
        if schedule.kind == "boot" and not self._boot_mode():
            raise SchedulerError(
                "this system's cron (BusyBox) cannot run things at startup, and a startup "
                "routine needs root here (it is installed as an OpenRC local script). "
                "Run Eirene as root, install cronie or dcron, or choose another schedule")

    def install(self, task: Task, password: str | None = None) -> str:
        if task.timezone != "local":
            raise SchedulerError("cron runs in the system time zone; use 'local' as the "
                                 "routine's time zone")
        self.validate(task.schedule)
        script = self._write_script(task)
        try:
            if task.schedule.kind == "boot" and self._boot_mode() == "local":
                return self._install_local(task, script)
            line = cron_line(task, script)
            text = self._read()
            self._write(_without(text, task.id) + line + "\n")
        except SchedulerError:
            self._forget_files(task)
            raise
        return f"installed cron entry {task.unit}"

    def set_enabled(self, task: Task, enabled: bool) -> str:
        local = _local_file(task)
        if local.exists():
            try:
                local.chmod(0o755 if enabled else 0o644)
            except OSError as exc:
                raise SchedulerError(f"cannot change {local}: {exc}") from exc
        else:
            lines = self._read().splitlines()
            changed = False
            for index, line in enumerate(lines):
                if not _is_ours(line, task.id):
                    continue
                paused = line.startswith(PAUSED)
                if enabled and paused:
                    lines[index], changed = line[len(PAUSED):], True
                elif not enabled and not paused:
                    lines[index], changed = PAUSED + line, True
            if not any(_is_ours(line, task.id) for line in lines):
                raise SchedulerError(f"{task.unit} is not in the crontab")
            if changed:
                self._write("\n".join(lines) + "\n")
        return f"{'enabled' if enabled else 'disabled'} {task.unit}"

    def run_now(self, task: Task) -> str:
        script = _script_path(task)
        if not script.is_file():
            raise SchedulerError(f"{script.name} is missing; recreate the routine")
        # The launcher forks into the background so this call returns at once and the
        # run outlives the caller, like a scheduled start would.
        try:
            subprocess.run(["/bin/sh", "-c", 'EIRENE_FORCE=1 /bin/sh "$1" '
                            '</dev/null >/dev/null 2>&1 &', "sh", str(script)],
                           timeout=15, env=external_environment(), start_new_session=True,
                           stdin=subprocess.DEVNULL, check=True)
        except (OSError, subprocess.SubprocessError) as exc:
            raise SchedulerError(f"cannot start the routine: {exc}") from exc
        return f"started {task.unit}"

    def remove(self, task: Task) -> str:
        removed = []
        if self._tool_present():
            text = self._read(check=False)
            kept = _without(text, task.id)
            if kept != text:
                self._write(kept)
                removed.append("crontab entry")
        local = _local_file(task)
        if local.exists():
            self._unlink(local)
            removed.append(local.name)
        for path in self._forget_files(task):
            removed.append(path)
        return f"removed {', '.join(removed)}" if removed else "nothing to remove"

    def status(self, task: Task) -> str:
        local = _local_file(task)
        if local.exists():
            if not os.access(local, os.X_OK):
                return "disabled"
            return "waits for the next startup"
        found = [line for line in self._read(check=False).splitlines()
                 if _is_ours(line, task.id)]
        if not found:
            return "not installed"
        if found[0].startswith(PAUSED):
            return "disabled"
        if linux_init.cron_running() is False:
            return "installed, but the cron daemon is not running"
        if task.schedule.kind == "boot":
            return "waits for the next startup"
        return "active"

    def warnings(self, task: Task | None = None) -> list[str]:
        notes = []
        if linux_init.cron_running() is False:
            notes.append("no cron daemon is running, so routines will not start: "
                         + linux_init.start_cron_hint(self.init))
        if task is not None and task.schedule.kind == "boot" and self._boot_mode() == "local" \
                and not _local_service_enabled():
            notes.append("startup routines run from OpenRC's 'local' service: "
                         "rc-update add local default")
        return notes

    # -- crontab access ---------------------------------------------------

    def _tool_present(self) -> bool:
        return bool(shutil.which("crontab"))

    def _boot_mode(self) -> str:
        """"cron" (@reboot), "local" (OpenRC local.d, root only) or "" (impossible)."""
        if not linux_init.is_busybox("crond") and not linux_init.is_busybox("crontab"):
            return "cron"
        if self.init == "openrc" and hasattr(os, "geteuid") and os.geteuid() == 0:
            return "local"
        return ""

    def _read(self, check: bool = True) -> str:
        result = _crontab(["-l"], check=False)
        if result.returncode == 0:
            return result.stdout or ""
        detail = ((result.stderr or "") + (result.stdout or "")).lower()
        # An account without a crontab exits non-zero on -l; that is an empty table.
        if (not detail.strip() or "no crontab" in detail
                or ("can't open" in detail and "no such file" in detail)):
            return ""
        if check:
            raise SchedulerError(_crontab_failure("read the crontab", result))
        return ""

    def _write(self, text: str) -> None:
        if not text.strip():
            _crontab(["-r"], check=False)
            return
        handle, name = tempfile.mkstemp(prefix="eirene-crontab-")
        try:
            with os.fdopen(handle, "w", encoding="utf-8") as stream:
                stream.write(text)
            result = _crontab([name], check=False)
        finally:
            try:
                os.unlink(name)
            except OSError:
                pass
        if result.returncode != 0:
            raise SchedulerError(_crontab_failure("save the crontab", result))

    # -- files ------------------------------------------------------------

    def _write_script(self, task: Task) -> Path:
        script = _script_path(task)
        try:
            script.parent.mkdir(parents=True, exist_ok=True)
            script.write_text(script_text(task, _stamp_path(task)), encoding="utf-8")
            script.chmod(0o700)
            if gated(task.schedule):
                _stamp_path(task).write_text(f"{int(time.time())}\n", encoding="utf-8")
        except OSError as exc:
            raise SchedulerError(f"cannot write the launcher {script}: {exc}") from exc
        return script

    def _install_local(self, task: Task, script: Path) -> str:
        target = _local_file(task)
        body = ("#!/bin/sh\n# Eirene routine: " + _one_line(task.name) + "\n"
                f"nohup /bin/sh {shlex.quote(str(script))} </dev/null >/dev/null 2>&1 &\n")
        try:
            LOCAL_DIR.mkdir(parents=True, exist_ok=True)
            target.write_text(body, encoding="utf-8")
            target.chmod(0o755)
        except OSError as exc:
            raise SchedulerError(f"cannot write {target}: {exc}") from exc
        return f"installed {target}"

    def _forget_files(self, task: Task) -> list[str]:
        removed = []
        for path in (_script_path(task), _stamp_path(task)):
            if path.exists():
                self._unlink(path)
                removed.append(path.name)
        return removed

    @staticmethod
    def _unlink(path: Path) -> None:
        try:
            path.unlink()
        except FileNotFoundError:
            pass
        except OSError as exc:
            raise SchedulerError(f"cannot remove {path}: {exc}") from exc


# -- pure builders (unit tested) -----------------------------------------------


def cron_fields(schedule: Schedule) -> str:
    """The five time fields, or "@reboot"."""
    if schedule.kind == "boot":
        return "@reboot"
    if schedule.kind == "hourly":
        return "0 * * * *"
    if schedule.kind == "daily":
        return f"{schedule.minute} {schedule.hour} * * *"
    if schedule.kind == "weekly":
        return f"{schedule.minute} {schedule.hour} * * {(schedule.weekday + 1) % 7}"
    minutes = schedule.minutes
    if gated(schedule):
        return "* * * * *"
    if minutes < 60:
        return f"*/{minutes} * * * *"
    return f"0 */{minutes // 60} * * *"


def gated(schedule: Schedule) -> bool:
    """Whether the launcher itself must enforce the interval (cron cannot express it)."""
    if schedule.kind != "interval":
        return False
    minutes = schedule.minutes
    if minutes < 60:
        return 60 % minutes != 0
    return minutes % 60 != 0 or 24 % (minutes // 60) != 0


def cron_line(task: Task, script: Path) -> str:
    command = f"/bin/sh {shlex.quote(str(script))} >/dev/null 2>&1"
    # % starts stdin data in a crontab command.
    command = command.replace("%", "\\%")
    return f"{cron_fields(task.schedule)} {command} #eirene:{task.id}"


def script_text(task: Task, stamp: Path) -> str:
    """The POSIX sh launcher cron runs."""
    lines = ["#!/bin/sh", f"# Eirene routine: {_one_line(task.name)}",
             f"# {task.schedule.describe()}; managed by Eirene, do not edit"]
    if task.schedule.kind == "boot":
        lines.append(f'[ -n "$EIRENE_FORCE" ] || sleep {BOOT_DELAY}')
    if gated(task.schedule):
        step = task.schedule.minutes * 60
        lines += [
            '[ -n "$EIRENE_FORCE" ] || {',
            "    now=$(date +%s)",
            f"    last=$(cat {shlex.quote(str(stamp))} 2>/dev/null || echo 0)",
            f"    [ $((now - last)) -ge {step - 30} ] || exit 0",
            f"    echo \"$now\" > {shlex.quote(str(stamp))}",
            "}",
        ]
    # cron starts with a bare environment; keep the PATH the routine was made with.
    env = dict(task.env)
    env.setdefault("PATH", os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"))
    lines.append(': "${HOME:=' + str(Path.home()) + '}"; export HOME')
    for key, value in env.items():
        lines.append(f"export {key}={shlex.quote(value)}")
    lines.append(f"cd {shlex.quote(task.cwd)} 2>/dev/null || true")
    lines.append(f"exec {quoted_command(task)}")
    return "\n".join(lines) + "\n"


def _is_ours(line: str, task_id: str) -> bool:
    return line.rstrip().endswith(f"#eirene:{task_id}")


def _without(text: str, task_id: str) -> str:
    kept = [line for line in text.splitlines() if not _is_ours(line, task_id)]
    return "".join(line + "\n" for line in kept)


def _one_line(text: str) -> str:
    return " ".join(str(text).split())


def _script_path(task: Task) -> Path:
    return paths.task_scripts_dir() / f"{task.unit}.sh"


def _stamp_path(task: Task) -> Path:
    return paths.task_scripts_dir() / f"{task.unit}.stamp"


def _local_file(task: Task) -> Path:
    return LOCAL_DIR / f"{task.unit}.start"


def _local_service_enabled() -> bool:
    if not shutil.which("rc-update"):
        return True
    result = _run(["rc-update", "show"])
    return any(line.split("|")[0].strip() == "local" for line in (result.stdout or "").splitlines())


def _crontab(args: list[str], check: bool = True) -> subprocess.CompletedProcess:
    result = _run(["crontab", *args])
    if check and result.returncode != 0:
        raise SchedulerError(_crontab_failure("run crontab", result))
    return result


def _crontab_failure(action: str, result: subprocess.CompletedProcess) -> str:
    detail = ((result.stderr or result.stdout or "").strip() or "no output")[:200]
    hint = ""
    if linux_init.is_busybox("crontab") and hasattr(os, "geteuid") and os.geteuid() != 0:
        hint = (" BusyBox crontab only works for root; run Eirene as root, or install "
                "cronie or dcron, which allow per-user crontabs.")
    return f"cannot {action}: {detail}.{hint}"


def _run(argv: list[str]) -> subprocess.CompletedProcess:
    try:
        return subprocess.run(argv, capture_output=True, text=True, timeout=30,
                              stdin=subprocess.DEVNULL, env=external_environment())
    except FileNotFoundError as exc:
        raise SchedulerError(f"{argv[0]} not found on this system") from exc
    except subprocess.TimeoutExpired as exc:
        raise SchedulerError(f"{argv[0]} timed out") from exc
