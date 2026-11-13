"""/webui"""

from __future__ import annotations

import asyncio

from ..core.errors import CommandError, EireneError
from . import register


@register("webui", "open Eirene in your browser, with all your sessions", "/webui [port | stop | status]",
          wants_args=True)
async def run(app, args: str) -> None:
    word = args.strip().lower()
    ui = getattr(app, "_webui", None)
    if word in ("stop", "off", "close"):
        if ui is None or not ui.running:
            raise CommandError("the web interface is not running")
        await ui.stop()
        app._webui = None
        app.say("web interface stopped")
        return
    if word == "status":
        if ui is None or not ui.running:
            app.say("the web interface is not running; /webui starts it")
        else:
            busy = sum(1 for ws in ui.hub.sessions.values() if ws.running)
            app.say(f"web interface: {ui.address} · {len(ui.hub.sessions)} open session"
                    f"{'' if len(ui.hub.sessions) == 1 else 's'}, {busy} working")
        return
    port = None
    if word:
        if not word.isdigit() or not 1 <= int(word) <= 65535:
            raise CommandError("give a port from 1 to 65535, or 'stop' or 'status'")
        port = int(word)
    if ui is not None and ui.running and port in (None, ui.port):
        pass  # already up: just show it again
    else:
        if ui is not None and ui.running:
            await ui.stop()
        from ..webui.service import WebUI
        ui = WebUI(app.config, app.sandbox.root, terminal=app)
        try:
            await ui.start(port)
        except EireneError as exc:
            raise CommandError(exc.user_message()) from exc
        app._webui = ui
    app.say(f"web interface on {ui.address}")
    app.say(f"open {ui.url}")
    app.say("only this computer can reach it, and only through that link; /webui stop closes it")
    try:
        from ..ui import links
        await asyncio.wait_for(asyncio.to_thread(links.open_external, ui.url), 5)
    except Exception:  # noqa: BLE001 - the link above works if no browser opens
        pass
