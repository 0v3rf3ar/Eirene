"""/undo"""

from __future__ import annotations

from ..core import checkpoints
from ..core.errors import CommandError
from ..ui import art
from . import register


@register("undo", "put back the files the last turn changed", "/undo")
async def run(app, args: str) -> None:
    if args:
        raise CommandError("use /undo")
    if app.turn and not app.turn.done():
        raise CommandError("wait for the current answer to finish")
    scope = getattr(app.agent, "checkpoint_scope", "") or app.session.id
    report = checkpoints.undo(scope)
    if report is None:
        app.say("nothing to undo: no file changes are recorded for this session")
        return

    def shown(items: list[str]) -> str:
        names = [app.sandbox.relative(item) if app.sandbox.contains(item) else item for item in items]
        return ", ".join(names[:6]) + (f" and {len(names) - 6} more" if len(names) > 6 else "")

    lines = []
    if report.restored:
        lines.append(f"restored {shown(report.restored)}")
    if report.removed:
        lines.append(f"removed {shown(report.removed)}")
    if not report.changed:
        lines.append("no files were put back")
    app.say(f"{art.icon('ok')} " + "; ".join(lines))
    if report.conflicts:
        app.say(f"left alone, changed again since: {shown(report.conflicts)}", "warn")
    if report.skipped:
        app.say(f"too large to have been kept: {shown(report.skipped)}", "warn")
    if report.commands:
        app.say("that turn also ran commands that may have changed files; those are not undone: "
                + "; ".join(report.commands[:3]), "warn")
    left = checkpoints.pending(scope)
    if left:
        app.say(f"/undo again goes back one more turn ({left} left)")
    if report.changed:
        # The conversation still says the edits happened; tell the model they did not last.
        note = "The user undid the previous turn's file changes."
        if report.restored:
            note += f" Restored to their earlier content: {shown(report.restored)}."
        if report.removed:
            note += f" Removed again: {shown(report.removed)}."
        note += " Reread these files before relying on what they contain."
        app.session.add_assistant(note, host_generated=True)
