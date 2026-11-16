"""/memory"""

from __future__ import annotations

from ..core import memory
from ..core.errors import CommandError, ToolError
from ..ui import art
from . import register

USAGE = "/memory [add <text> | edit <number> <text> | delete <number> | clear]"


@register("memory", "show or change the notes kept about this project", USAGE, wants_args=True)
async def run(app, args: str) -> None:
    root = app.sandbox.root
    action, _, rest = args.strip().partition(" ")
    action, rest = action.lower(), rest.strip()
    try:
        if not action or action in {"list", "show"}:
            notes = memory.load(root)
            if not notes:
                app.say("no notes are kept about this project yet; /memory add <text> keeps one")
                return
            app.say("\n".join(note.line() for note in notes))
        elif action == "add":
            note = memory.add(root, rest)
            app.say(f"{art.icon('ok')} kept as note {note.id}; new sessions here will see it")
        elif action == "edit":
            number, _, text = rest.partition(" ")
            note = memory.edit(root, _number(number), text)
            app.say(f"{art.icon('ok')} note {note.id} changed")
        elif action in {"delete", "remove", "rm", "forget"}:
            note = memory.delete(root, _number(rest))
            app.say(f"{art.icon('ok')} removed note {note.id}: {note.text}")
        elif action == "clear":
            count = len(memory.load(root))
            if not count:
                app.say("there are no notes to clear")
                return
            answer = await app.ask_choice(f"remove all {count} notes about this project?",
                                          [("yes", "remove them", "cannot be undone"),
                                           ("no", "cancel", "")])
            if answer == "yes":
                memory.clear(root)
                app.say(f"{art.icon('ok')} removed {count} notes")
        else:
            raise CommandError(f"use {USAGE}")
    except ToolError as exc:
        raise CommandError(exc.user_message()) from exc


def _number(text: str) -> int:
    try:
        return int(text.strip().lstrip("#[").rstrip("]"))
    except ValueError:
        raise CommandError(f"give the note's number; use {USAGE}") from None
