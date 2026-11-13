"""/bg"""

from __future__ import annotations

from .. import detach
from ..core.errors import CommandError
from . import register


@register("bg", "close this window and keep running in the background", "/bg")
async def run(app, args: str) -> None:
    """Hand the terminal back and carry on without it.

    Nothing is stopped or restarted: the session, a response in progress and the commands it
    started all keep going in the same process. `eirene ls` lists it and `eirene --resume ID`
    attaches a terminal to it again.
    """
    if args.strip():
        raise CommandError("/bg takes no text; it keeps this session running exactly as it is")
    if not app.agent.ready:
        raise CommandError("no provider selected; run /connect")
    if not app.session.saved:
        app.session.start()                      # so the session can be found and resumed
    try:
        detach.host(app).detach()
    except detach.DetachError as exc:
        raise CommandError(exc.user_message()) from exc
