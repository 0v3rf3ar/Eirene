"""Which init system and cron a Linux machine runs."""

from __future__ import annotations

import os
import shutil
from pathlib import Path

# /proc/1/comm -> init system, for the common cases where the filesystem hints are absent.
_PID1 = {"systemd": "systemd", "openrc-init": "openrc", "runit": "runit", "runit-init": "runit",
         "s6-svscan": "s6", "s6-linux-init": "s6", "dinit": "dinit", "finit": "finit"}

CRON_DAEMONS = ("cron", "crond", "dcron", "fcron", "cronie", "snooze")


def detect_init() -> str:
    """"systemd", "openrc", "runit", "s6", "dinit", "sysv" or "unknown".

    systemd is only claimed when it is the running init (the same test as
    sd_booted(3)): a distribution that ships the binaries but boots something else
    (Devuan, containers, WSL1) has no user manager to talk to.
    """
    if Path("/run/systemd/system").is_dir():
        return "systemd"
    pid1 = _read("/proc/1/comm")
    if pid1 in _PID1:
        return _PID1[pid1]
    if Path("/run/openrc").is_dir() or Path("/lib/rc/sh/openrc-run.sh").exists() \
            or shutil.which("openrc-run"):
        return "openrc"
    if Path("/run/runit").is_dir() or Path("/etc/runit").is_dir():
        return "runit"
    if Path("/run/s6").is_dir() or Path("/run/s6-rc").is_dir():
        return "s6"
    if Path("/etc/init.d").is_dir() or pid1 == "init":
        return "sysv"
    return "unknown"


def is_busybox(tool: str) -> bool:
    """Whether a command is a BusyBox applet (Alpine's default cron and crontab)."""
    path = shutil.which(tool)
    return bool(path) and Path(os.path.realpath(path)).name.startswith("busybox")


def cron_running() -> bool | None:
    """True/False when /proc can tell whether a cron daemon runs, None when it cannot."""
    proc = Path("/proc")
    if not (proc / "1").exists():
        return None
    try:
        entries = list(proc.iterdir())
    except OSError:
        return None
    for entry in entries:
        if entry.name.isdigit() and _read(entry / "comm") in CRON_DAEMONS:
            return True
    return False


def start_cron_hint(init: str) -> str:
    """How to start and enable the cron service under this init system."""
    return {
        "openrc": "rc-service crond start && rc-update add crond default "
                  "(the service is 'cronie' or 'dcron' with those packages)",
        "runit": "sv up cron (enable it by linking its service directory into /var/service)",
        "s6": "start the cron service with s6-rc or s6-svc",
        "dinit": "dinitctl start cron",
        "sysv": "service cron start (and update-rc.d cron defaults)",
    }.get(init, "start your cron daemon (cron or crond) and enable it at boot")


def cron_install_hint() -> str:
    """How to install a cron implementation on this distribution."""
    for tool, command in (("apk", "apk add dcron  (or cronie)"),
                          ("apt-get", "apt install cron"),
                          ("dnf", "dnf install cronie"),
                          ("yum", "yum install cronie"),
                          ("pacman", "pacman -S cronie"),
                          ("zypper", "zypper install cron"),
                          ("xbps-install", "xbps-install -S cronie"),
                          ("emerge", "emerge sys-process/cronie")):
        if shutil.which(tool):
            sudo = "" if hasattr(os, "geteuid") and os.geteuid() == 0 else "sudo "
            return sudo + command
    return "install a cron package"


def _read(path) -> str:
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return ""
