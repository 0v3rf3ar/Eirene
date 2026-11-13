"""Platform scheduling backends."""

from __future__ import annotations

import sys

from .base import Backend, Task, load_tasks, save_tasks


def backend() -> Backend:
    """Pick the backend for this OS."""
    if sys.platform.startswith("linux"):
        return _linux_backend()
    if sys.platform == "darwin":
        from .macos_launchd import LaunchdBackend
        return LaunchdBackend()
    if sys.platform in ("win32", "cygwin"):
        from .windows_schtasks import SchtasksBackend
        return SchtasksBackend()
    from .base import UnsupportedBackend
    return UnsupportedBackend()


def _linux_backend() -> Backend:
    """systemd user timers on systemd; cron on OpenRC, runit, s6, sysvinit and the rest."""
    import shutil
    from . import linux_init
    init = linux_init.detect_init()
    if init == "systemd":
        from .linux_systemd import SystemdBackend
        return SystemdBackend()
    if shutil.which("crontab"):
        from .linux_cron import CronBackend
        return CronBackend(init)
    from .base import UnsupportedBackend
    return UnsupportedBackend(
        f"this system runs {init if init != 'unknown' else 'no systemd'} and has no "
        f"crontab command, so Eirene has nothing to schedule with. Install cron: "
        f"{linux_init.cron_install_hint()}, start it, then try again")


__all__ = ["Backend", "Task", "backend", "load_tasks", "save_tasks"]
