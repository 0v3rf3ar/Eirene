"""Every host offers the surface commands are written against, and commands stay on it."""

import re
from pathlib import Path

from eirene.app import Eirene
from eirene.commands.host import MEMBERS
from eirene.headless_commands import HeadlessApp
from eirene.webui.commands import WebApp

COMMANDS = Path(__file__).parent.parent / "eirene" / "commands"
# Set per instance in each host's __init__ rather than on the class.
INSTANCE = {"config", "agent", "sandbox", "session", "turn", "theme"}
# Commands that reach past the surface on purpose: they only make sense in the terminal
# (or probe with getattr and do without). A new entry here needs the same justification.
BEYOND = {
    "btw.py": {"start_aside"},
    "clear.py": {"clear_session"},
    "compact.py": {"mark_busy", "show_compaction"},
    "companion.py": {"query_one"},
    "config.py": {"_editor_recorded", "suspend"},
    "connect.py": {"copy_to_clipboard", "show_outside"},
    "diff.py": {"query_one"},
    "exit.py": {"action_leave"},
    "plugins.py": {"push"},
    "prompt_suggest.py": {"_suggestion_status", "set_prompt_suggestions"},
    "restart.py": {"action_leave"},
    "snow.py": {"transcript"},
    "theme.py": {"refresh"},
    "update.py": {"_update_pending", "push"},
    "webui.py": {"_webui"},
}


def test_the_exception_list_has_nothing_stale():
    for name, extras in BEYOND.items():
        used = set(re.findall(r"\bapp\.([A-Za-z_]\w*)", (COMMANDS / name).read_text(encoding="utf-8")))
        assert extras <= used, f"{name} no longer uses {sorted(extras - used)}"


def test_each_host_has_the_whole_surface():
    for host in (Eirene, HeadlessApp, WebApp):
        missing = {name for name in MEMBERS - INSTANCE if not hasattr(host, name)}
        assert not missing, f"{host.__name__} lacks {sorted(missing)}"


def test_commands_use_only_the_surface_or_a_listed_exception():
    strays = {}
    for path in sorted(COMMANDS.glob("*.py")):
        used = set(re.findall(r"\bapp\.([A-Za-z_]\w*)", path.read_text(encoding="utf-8")))
        extra = used - MEMBERS - BEYOND.get(path.name, set())
        if extra:
            strays[path.name] = sorted(extra)
    assert not strays, f"commands reaching past commands/host.py: {strays}"


def test_no_command_builds_a_transcript_widget_for_plain_output():
    for path in sorted(COMMANDS.glob("*.py")):
        text = path.read_text(encoding="utf-8")
        assert "push(Block(" not in text and "push(UserBlock(" not in text, path.name
        assert "aside.show_content" not in text, path.name
