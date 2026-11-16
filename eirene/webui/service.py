"""The routes of the web interface, and starting and stopping it."""

from __future__ import annotations

import hmac
import re
import secrets
from pathlib import Path

from .. import __version__
from ..core.errors import EireneError, SessionError
from .http import (UPLOAD_BYTES, BadRequest, Request, Response, Server, error_response, json_response)
from . import commands as web_commands
from .hub import Busy, Hub, NotReady, ReadOnly

STATIC = Path(__file__).parent / "static"
ASSETS = {"/": ("index.html", "text/html; charset=utf-8"), "/app.css": ("app.css", "text/css; charset=utf-8"),
          "/app.js": ("app.js", "text/javascript; charset=utf-8"),
          "/favicon.svg": ("favicon.svg", "image/svg+xml"), "/eirene.png": ("eirene.png", "image/png"),
          "/Geist.ttf": ("Geist.ttf", "font/ttf"), "/GeistMono.ttf": ("GeistMono.ttf", "font/ttf"),
          "/JetBrainsMono.ttf": ("JetBrainsMono.ttf", "font/ttf")}
SESSION_ID = re.compile(r"^[0-9a-zA-Z_-]{6,64}$")
PORTS = range(8470, 8500)
# Nothing may be loaded from anywhere but this server, so the page cannot be made to leak.
CSP = ("default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; "
       "connect-src 'self'; font-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")


class WebUI:
    """One running web interface: a server, a hub of conversations and the key that unlocks them."""

    def __init__(self, config, workspace: Path, *, reserved=None, terminal=None):
        self.config = config
        self.workspace = Path(workspace)
        self.token = secrets.token_urlsafe(24)
        # Five random hex digits lead every path, so knowing the port alone reaches nothing.
        self.prefix = secrets.token_hex(3)[:5]
        self.hub = Hub(config, self.workspace, reserved=reserved, terminal=terminal)
        self._server: Server | None = None
        self.port = 0

    @property
    def running(self) -> bool:
        return self._server is not None

    @property
    def url(self) -> str:
        return f"http://localhost:{self.port}/{self.prefix}/#t={self.token}"

    @property
    def address(self) -> str:
        return f"http://localhost:{self.port}"

    async def start(self, port: int | None = None) -> int:
        """Listen on this port, or on the first free one from 8470 when none is given."""
        candidates = [port] if port else [*PORTS, 0]
        error: OSError | None = None
        for candidate in candidates:
            server = Server(self.handle, host="127.0.0.1", port=candidate)
            try:
                self.port = await server.start()
            except OSError as exc:
                error = exc
                continue
            self._server = server
            return self.port
        raise EireneError(f"cannot listen on port {port}: {error.strerror if error else 'unavailable'}"
                          if port else "no free port was found")

    async def stop(self) -> None:
        if self._server is not None:
            await self._server.stop()
            self._server = None
        await self.hub.close()

    # routing

    def _authorised(self, request: Request) -> bool:
        given = request.headers.get("x-eirene-token", "")
        return bool(given) and hmac.compare_digest(given, self.token)

    async def handle(self, request: Request) -> Response:
        head, _, rest = request.path.lstrip("/").partition("/")
        if not hmac.compare_digest(head.encode(), self.prefix.encode()):
            return error_response(404, "not found")
        if not request.path.lstrip("/").startswith(self.prefix + "/"):
            return Response(308, b"", "text/plain", {"Location": f"/{self.prefix}/"})
        path = "/" + rest
        if request.method == "GET" and path in ASSETS:
            return self._asset(path)
        if not path.startswith("/api/"):
            return error_response(404, "not found")
        if not self._authorised(request):
            return error_response(401, "open the link Eirene printed, which carries the key")
        origin = request.headers.get("origin", "")
        if origin and origin != self.address and origin != f"http://127.0.0.1:{self.port}":
            return error_response(403, "cross-site request refused")
        try:
            return await self._api(request, path[5:].strip("/").split("/"))
        except Busy as exc:
            return error_response(409, exc.user_message())
        except (NotReady, ReadOnly) as exc:
            return error_response(409, exc.user_message())
        except SessionError as exc:
            return error_response(404, exc.user_message())
        except EireneError as exc:
            return error_response(400, exc.user_message())

    def _asset(self, path: str) -> Response:
        name, kind = ASSETS[path]
        try:
            body = (STATIC / name).read_bytes()
        except OSError:
            return error_response(404, "missing asset")
        headers = {"Content-Security-Policy": CSP} if path == "/" else {}
        return Response(200, body, kind, headers)

    async def _api(self, request: Request, parts: list[str]) -> Response:
        method, hub = request.method, self.hub
        head = parts[0] if parts else ""
        if head == "state" and method == "GET":
            return json_response(self._state())
        if head == "themes" and method == "GET":
            return json_response(themes())
        if head == "settings":
            if method == "GET":
                return json_response(hub.settings())
            if method == "POST":
                body = request.json()
                done = {}
                for key, value in body.items():
                    done[key] = hub.change_setting(str(key), value)
                return json_response({"changed": done, **hub.settings()})
            return error_response(405, "method not allowed")
        if head == "commands" and method == "GET":
            ws = hub.get(request.query.get("session", "")) if SESSION_ID.match(request.query.get("session", "")) else None
            if ws is None:
                raise BadRequest("session is required")
            return json_response({"commands": web_commands.listing(web_commands.WebApp(hub, ws))})
        if head == "models" and method == "GET":
            key = request.query.get("provider", "")
            if not key:
                raise BadRequest("provider is required")
            return json_response({"models": await hub.models(key)})
        if head == "files" and method == "GET":
            root = self._file_root(request.query.get("root", ""))
            return json_response({"files": await hub.files(root, request.query.get("q", ""))})
        if head == "sessions":
            return await self._sessions(request, parts[1:])
        if head == "decisions" and method == "POST" and len(parts) == 3:
            body = request.json()
            tab = body.get("tab", 0)
            return json_response({"ok": hub.answer(parts[1], parts[2], str(body.get("value", "")),
                                                   tab if isinstance(tab, int) and not isinstance(tab, bool) else 0)})
        return error_response(404, "not found")

    def _file_root(self, asked: str) -> Path:
        """The folder to suggest files from: the interface's own or an open session's, never any other."""
        if not asked:
            return self.workspace
        try:
            wanted = Path(asked).resolve()
            known = {self.workspace.resolve(),
                     *(ws.agent.sandbox.root.resolve() for ws in self.hub.sessions.values())}
        except (OSError, RuntimeError):
            raise BadRequest("not a folder") from None
        if wanted not in known:
            raise BadRequest("that folder is not open in this interface")
        return wanted

    async def _sessions(self, request: Request, parts: list[str]) -> Response:
        method, hub = request.method, self.hub
        if not parts:
            if method == "GET":
                return json_response({"sessions": hub.listing(request.query.get("scope", "folder"),
                                                              request.query.get("q", ""))})
            if method == "POST":
                body = request.json()
                ws = hub.new(str(body.get("workspace") or "") or None)
                return json_response(hub.snapshot(ws.id))
            return error_response(405, "method not allowed")
        session_id = parts[0]
        if not SESSION_ID.match(session_id):
            raise BadRequest("not a session id")
        action = parts[1] if len(parts) > 1 else ""
        if not action:
            if method == "GET":
                return json_response(hub.snapshot(session_id))
            if method == "DELETE":
                hub.delete(session_id)
                return json_response({"ok": True})
            return error_response(405, "method not allowed")
        if action == "export" and method == "GET":
            if hub.get(session_id) is None and not hub.is_reserved(session_id):
                raise SessionError("no such session")
            name, kind, body = web_commands.export(session_id, request.query.get("format", "markdown"))
            return Response(200, body, kind, {"Content-Disposition": f'attachment; filename="{name}"'})
        if action == "events" and method == "GET":
            ws = hub.get(session_id)
            if ws is None:
                raise ReadOnly("this session is open in the terminal")
            after = request.query.get("after", "0")
            return Response(200, content_type="text/event-stream; charset=utf-8",
                            stream=hub.events(ws, int(after) if after.isdigit() else 0))
        if action == "attachments" and method in {"POST", "DELETE"}:
            ws = hub.get(session_id)
            if ws is None:
                raise ReadOnly("this session is open in the terminal; continue it there")
            if method == "DELETE":
                return json_response({"ok": hub.detach(ws, request.query.get("id", ""))})
            return json_response(hub.attach(ws, request.query.get("name", ""), request.body), 201)
        if method != "POST":
            return error_response(405, "method not allowed")
        ws = hub.get(session_id)
        if ws is None:
            raise ReadOnly("this session is open in the terminal; continue it there")
        body = request.json()
        if action == "send":
            files = body.get("files")
            await hub.send(ws, str(body.get("text", "")), str(body.get("mode", "")),
                           [str(key) for key in files] if isinstance(files, list) else None)
            return json_response({"ok": True, "cursor": ws.log.next}, 202)
        if action == "stop":
            return json_response({"stopped": await hub.stop(ws)})
        if action == "mode":
            hub.set_mode(ws, str(body.get("mode", "")))
            return json_response({"status": await hub.status(ws)})
        if action == "model":
            hub.set_model(ws, str(body.get("provider", "")), str(body.get("model", "")))
            return json_response({"status": await hub.status(ws)})
        if action == "rename":
            return json_response({"name": hub.rename(session_id, str(body.get("name", "")))})
        if action == "compact":
            return json_response(await hub.compact(ws))
        if action == "status":
            return json_response(await hub.status(ws))
        return error_response(404, "not found")

    def _state(self) -> dict:
        config = self.config
        return {"version": __version__, "workspace": str(self.workspace), "home": str(Path.home()),
                "attachLimit": min(int(config.get("max_attachment_bytes", 20_000_000)), UPLOAD_BYTES - 1_000_000),
                "provider": config.provider or "", "model": config.model or "",
                "providers": self.hub.providers(), "theme": str(config.get("theme", "default")),
                "banner": _banner(),
                # The terminal's accessibility settings: the page drops motion and spinners too.
                "calm": bool(config.get("reduce_motion", False) or config.get("accessible_icons", False)),
                "modes": [{"value": value, "label": label} for value, label in
                          (("manual", "manual"), ("accept", "accept-edits"), ("auto", "auto"), ("plan", "plan"))],
                "terminal": sorted(self.hub.reserved() | ({self.hub.terminal.agent.session.id} if self.hub.terminal else set()))}


def themes() -> list[dict]:
    """Eirene's own palettes, so the page can wear any of them."""
    from ..ui.theme import DEFAULT_SHELL, LABELS, SHELL_COLOURS, THEMES
    rows = []
    for key, built in THEMES.items():
        if key == "default":
            # The terminal's own colours have no values to copy; on a page they are black and white.
            rows.append({"key": key, "label": LABELS.get(key, "Default") + " (black and white)", "dark": True,
                         "bg": "#000000", "fg": "#f2f2f2", "accent": "#ffffff", "ok": "#7ee787",
                         "err": "#ff7b72", "warn": "#e3b341", "panel": "#161616", "shell": DEFAULT_SHELL})
            continue
        rows.append({"key": key, "label": LABELS.get(key, key), "dark": bool(built.dark),
                     "bg": built.background, "fg": built.foreground, "accent": built.accent,
                     "ok": built.secondary, "err": built.error, "warn": built.warning, "panel": built.panel,
                     "shell": SHELL_COLOURS.get(key, DEFAULT_SHELL)})
    return rows


def _banner() -> str:
    """The block-letter name the terminal opens with."""
    try:
        from ..ui import art
        return art.BANNERS[1].strip("\n")
    except Exception:  # noqa: BLE001 - a missing banner just means a plainer page
        return "e i r e n e"
