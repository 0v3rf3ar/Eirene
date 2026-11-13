"""Init-system detection and the cron scheduler used where systemd is absent (Alpine, Void...)."""

from __future__ import annotations

import os
import shutil
import stat
import subprocess
import sys

import pytest

from eirene.core.errors import SchedulerError
from eirene.scheduling import linux_cron as cron
from eirene.scheduling import linux_init
from eirene.scheduling.base import Schedule, Task

pytestmark = pytest.mark.skipif(os.name == "nt", reason="POSIX scheduler")


def make(schedule: Schedule, **extra) -> Task:
    return Task(id="abc123", name="nightly build", prompt="run tests", cwd="/srv/app",
                schedule=schedule, **extra)


FAKE_CRONTAB = """#!/bin/sh
# Stand-in for crontab(1): the table lives in $FAKE_CRONTAB_FILE.
f="$FAKE_CRONTAB_FILE"
case "$1" in
  -l) [ -f "$f" ] || { echo "no crontab for tester" >&2; exit 1; }; cat "$f" ;;
  -r) rm -f "$f" ;;
  *) cp "$1" "$f" ;;
esac
"""


@pytest.fixture
def table(tmp_path, monkeypatch, workdir):
    """A working crontab command plus an isolated data directory."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    tool = bin_dir / "crontab"
    tool.write_text(FAKE_CRONTAB)
    tool.chmod(tool.stat().st_mode | stat.S_IXUSR)
    store = tmp_path / "table"
    monkeypatch.setenv("FAKE_CRONTAB_FILE", str(store))
    monkeypatch.setenv("PATH", f"{bin_dir}{os.pathsep}{os.environ['PATH']}")
    monkeypatch.setenv("EIRENE_HOME", str(tmp_path / "home"))
    monkeypatch.setattr(linux_init, "cron_running", lambda: True)
    monkeypatch.setattr(linux_init, "is_busybox", lambda tool: False)
    return store


def entries(store):
    return store.read_text().splitlines() if store.exists() else []


# -- init detection ---------------------------------------------------------


def test_systemd_needs_the_running_init_not_just_the_binary(monkeypatch, tmp_path):
    seen = {"/run/systemd/system": True}
    monkeypatch.setattr(linux_init.Path, "is_dir", lambda self: seen.get(str(self), False))
    assert linux_init.detect_init() == "systemd"
    seen.clear()
    monkeypatch.setattr(linux_init, "_read", lambda path: "openrc-init"
                        if str(path) == "/proc/1/comm" else "")
    assert linux_init.detect_init() == "openrc"


@pytest.mark.parametrize("pid1,expected", [("runit", "runit"), ("s6-svscan", "s6"),
                                            ("dinit", "dinit")])
def test_pid_one_names_the_init(monkeypatch, pid1, expected):
    monkeypatch.setattr(linux_init.Path, "is_dir", lambda self: False)
    monkeypatch.setattr(linux_init, "_read", lambda path: pid1)
    assert linux_init.detect_init() == expected


def test_openrc_is_found_from_its_runtime_directory(monkeypatch):
    monkeypatch.setattr(linux_init.Path, "is_dir", lambda self: str(self) == "/run/openrc")
    monkeypatch.setattr(linux_init, "_read", lambda path: "sleep")  # a container's pid 1
    assert linux_init.detect_init() == "openrc"


def test_backend_choice_follows_the_init_system(monkeypatch):
    from eirene import scheduling
    monkeypatch.setattr(scheduling.sys, "platform", "linux")
    monkeypatch.setattr(linux_init, "detect_init", lambda: "systemd")
    assert scheduling.backend().name == "systemd"
    monkeypatch.setattr(linux_init, "detect_init", lambda: "openrc")
    monkeypatch.setattr(shutil, "which", lambda name: "/usr/bin/crontab")
    engine = scheduling.backend()
    assert engine.name == "cron" and engine.init == "openrc"
    monkeypatch.setattr(shutil, "which", lambda name: None)
    engine = scheduling.backend()
    assert not engine.available and "cron" in engine.unavailable_reason


# -- schedule translation -----------------------------------------------------


@pytest.mark.parametrize("schedule,expected", [
    (Schedule("hourly"), "0 * * * *"),
    (Schedule("daily", hour=9, minute=5), "5 9 * * *"),
    (Schedule("weekly", hour=18, minute=30, weekday=0), "30 18 * * 1"),
    (Schedule("weekly", hour=6, minute=0, weekday=6), "0 6 * * 0"),
    (Schedule("interval", minutes=15), "*/15 * * * *"),
    (Schedule("interval", minutes=120), "0 */2 * * *"),
    (Schedule("interval", minutes=45), "* * * * *"),        # gated by the launcher
    (Schedule("interval", minutes=7 * 60), "* * * * *"),
    (Schedule("boot"), "@reboot"),
])
def test_cron_fields(schedule, expected):
    assert cron.cron_fields(schedule) == expected


def test_launcher_carries_environment_folder_and_gate(tmp_path):
    task = make(Schedule("interval", minutes=45), env={"TOKEN": "it's secret"})
    text = cron.script_text(task, tmp_path / "x.stamp")
    assert text.startswith("#!/bin/sh\n")
    assert "export TOKEN='it'\"'\"'s secret'" in text
    assert "cd /srv/app" in text and "exec " in text and "--task abc123" in text
    assert "-ge 2670" in text and "EIRENE_FORCE" in text
    assert "export PATH=" in text


def test_launcher_is_valid_sh(tmp_path):
    task = make(Schedule("interval", minutes=45), env={"A": "b c"})
    path = tmp_path / "launch.sh"
    path.write_text(cron.script_text(task, tmp_path / "s"))
    assert subprocess.run(["/bin/sh", "-n", str(path)]).returncode == 0


def test_percent_signs_are_escaped_in_the_crontab_line(tmp_path):
    line = cron.cron_line(make(Schedule("hourly")), tmp_path / "50%" / "a.sh")
    assert "50\\%" in line and line.endswith("#eirene:abc123")


# -- installing ---------------------------------------------------------------


def test_install_pause_resume_remove(table):
    engine, task = cron.CronBackend("openrc"), make(Schedule("daily", hour=9, minute=0))
    table.write_text("MAILTO=me\n0 1 * * * backup\n")
    engine.install(task)
    lines = entries(table)
    assert lines[:2] == ["MAILTO=me", "0 1 * * * backup"]       # the user's own lines survive
    assert lines[2].startswith("0 9 * * * /bin/sh ") and lines[2].endswith("#eirene:abc123")
    assert engine.status(task) == "active"
    assert (cron._script_path(task)).is_file()

    engine.set_enabled(task, False)
    assert entries(table)[2].startswith(cron.PAUSED) and engine.status(task) == "disabled"
    engine.set_enabled(task, True)
    assert not entries(table)[2].startswith("#") and engine.status(task) == "active"

    engine.install(task)                                          # reinstall: no duplicate
    assert sum("#eirene:abc123" in line for line in entries(table)) == 1

    engine.remove(task)
    assert entries(table) == ["MAILTO=me", "0 1 * * * backup"]
    assert not cron._script_path(task).exists()
    assert engine.status(task) == "not installed"
    assert engine.remove(task) == "nothing to remove"


def test_removing_the_last_entry_clears_the_crontab(table):
    engine, task = cron.CronBackend(), make(Schedule("hourly"))
    engine.install(task)
    engine.remove(task)
    assert not table.exists()


def test_run_now_starts_the_launcher_with_the_gate_open(table, tmp_path):
    engine, task = cron.CronBackend(), make(Schedule("interval", minutes=45))
    engine.install(task)
    marker = tmp_path / "ran"
    script = cron._script_path(task)
    script.write_text(f'#!/bin/sh\necho "$EIRENE_FORCE" > {marker}\n')
    engine.run_now(task)
    for _ in range(50):
        if marker.exists() and marker.read_text().strip():
            break
        import time
        time.sleep(0.1)
    assert marker.read_text().strip() == "1"


def test_gated_interval_waits_for_its_period(table, tmp_path):
    task = make(Schedule("interval", minutes=45))
    cron.CronBackend().install(task)
    script = cron._script_path(task)
    text = script.read_text().replace(f"exec {cron.quoted_command(task)}",
                                      f"echo ran >> {tmp_path / 'log'}")
    script.write_text(text)
    subprocess.run(["/bin/sh", str(script)], check=True)           # stamped just now: skipped
    assert not (tmp_path / "log").exists()
    cron._stamp_path(task).write_text("0\n")
    subprocess.run(["/bin/sh", str(script)], check=True)
    assert (tmp_path / "log").read_text() == "ran\n"
    subprocess.run(["/bin/sh", str(script)], check=True)           # and not twice in a row
    assert (tmp_path / "log").read_text() == "ran\n"


def test_named_time_zones_are_refused(table):
    with pytest.raises(SchedulerError, match="time zone"):
        cron.CronBackend().install(make(Schedule("daily"), timezone="UTC"))


def test_failed_save_leaves_no_launcher_behind(table, monkeypatch):
    engine, task = cron.CronBackend(), make(Schedule("hourly"))
    monkeypatch.setattr(engine, "_write", lambda text: (_ for _ in ()).throw(
        SchedulerError("cannot save the crontab")))
    with pytest.raises(SchedulerError):
        engine.install(task)
    assert not cron._script_path(task).exists()


def test_a_stopped_daemon_is_reported(table, monkeypatch):
    engine, task = cron.CronBackend("openrc"), make(Schedule("hourly"))
    engine.install(task)
    monkeypatch.setattr(linux_init, "cron_running", lambda: False)
    assert "not running" in engine.status(task)
    assert "rc-service crond start" in engine.warnings(task)[0]


# -- startup routines ---------------------------------------------------------


def test_startup_uses_reboot_where_cron_supports_it(table):
    engine, task = cron.CronBackend("sysv"), make(Schedule("boot"))
    engine.install(task)
    assert entries(table)[0].startswith("@reboot ")
    assert engine.status(task) == "waits for the next startup"
    assert "sleep 120" in cron._script_path(task).read_text()


def test_busybox_startup_uses_openrc_local_when_root(table, monkeypatch, tmp_path):
    monkeypatch.setattr(linux_init, "is_busybox", lambda tool: True)
    monkeypatch.setattr(cron, "LOCAL_DIR", tmp_path / "local.d")
    monkeypatch.setattr(cron.os, "geteuid", lambda: 0)
    engine, task = cron.CronBackend("openrc"), make(Schedule("boot"))
    engine.install(task)
    start = tmp_path / "local.d" / "eirene-abc123.start"
    assert os.access(start, os.X_OK) and "nohup /bin/sh" in start.read_text()
    assert not entries(table)                                      # nothing in the crontab
    engine.set_enabled(task, False)
    assert not os.access(start, os.X_OK) and engine.status(task) == "disabled"
    engine.remove(task)
    assert not start.exists()


def test_busybox_startup_is_refused_without_root(table, monkeypatch):
    monkeypatch.setattr(linux_init, "is_busybox", lambda tool: True)
    monkeypatch.setattr(cron.os, "geteuid", lambda: 1000)
    with pytest.raises(SchedulerError, match="startup"):
        cron.CronBackend("openrc").validate(Schedule("boot"))
    cron.CronBackend("openrc").validate(Schedule("daily"))          # other schedules are fine


def test_busybox_crontab_failure_explains_the_root_requirement(monkeypatch):
    monkeypatch.setattr(linux_init, "is_busybox", lambda tool: True)
    monkeypatch.setattr(cron.os, "geteuid", lambda: 1000)
    failed = subprocess.CompletedProcess([], 1, "", "crontab: can't open '/etc/crontabs/u'")
    assert "only works for root" in cron._crontab_failure("save the crontab", failed)


def test_environment_values_a_process_cannot_hold_are_dropped():
    from eirene.scheduling.base import Task
    task = Task.from_dict({"id": "a", "name": "n", "prompt": "p", "cwd": "/x",
                           "env": {"GOOD": "1", "NUL": "a\x00b", "bad key": "x", "PYTHONPATH": "/evil"}})
    assert task.env == {"GOOD": "1"}
