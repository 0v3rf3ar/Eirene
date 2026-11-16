"""A small HTTP/1.1 server on asyncio: static files, JSON and server-sent events.

It exists so /webui needs no new dependency. It answers one request per connection,
binds to the loopback address only, and refuses any request whose Host header is not
this machine's own name for the port, which is what stops a web page on another site
from reaching it through DNS rebinding.
"""

from __future__ import annotations

import asyncio
import json
from dataclasses import dataclass, field
from typing import AsyncIterator, Awaitable, Callable
from urllib.parse import parse_qs, unquote, urlsplit
from ..core import safe_json
from ..core.text import scrub_deep

MAX_HEADER_BYTES = 32 * 1024
MAX_BODY_BYTES = 8 * 1024 * 1024
# Only a file upload may be larger; the hub then applies the configured attachment limit.
UPLOAD_BYTES = 64 * 1024 * 1024
READ_TIMEOUT = 20.0
HEARTBEAT_SECONDS = 15.0

REASONS = {200: "OK", 202: "Accepted", 204: "No Content", 400: "Bad Request", 401: "Unauthorized",
           308: "Permanent Redirect", 403: "Forbidden", 404: "Not Found", 405: "Method Not Allowed", 408: "Request Timeout", 409: "Conflict",
           413: "Payload Too Large", 500: "Internal Server Error", 503: "Service Unavailable"}


@dataclass
class Request:
    method: str
    path: str
    query: dict[str, str]
    headers: dict[str, str]
    body: bytes = b""

    def json(self) -> dict:
        if not self.body:
            return {}
        try:
            data = safe_json.loads(self.body.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as exc:
            raise BadRequest("the body is not valid JSON") from exc
        if not isinstance(data, dict):
            raise BadRequest("the body must be a JSON object")
        return data


@dataclass
class Response:
    status: int = 200
    body: bytes = b""
    content_type: str = "application/json; charset=utf-8"
    headers: dict[str, str] = field(default_factory=dict)
    stream: AsyncIterator[bytes] | None = None


class BadRequest(Exception):
    """The request cannot be understood; the message is safe to show."""


def encode_json(data) -> bytes:
    """JSON as UTF-8. A lone surrogate (a file name that is not valid UTF-8, a model's bad escape)
    cannot be encoded; it becomes the replacement character instead of ending the response."""
    text = json.dumps(data, ensure_ascii=False, separators=(",", ":"))
    try:
        return text.encode("utf-8")
    except UnicodeEncodeError:
        return json.dumps(scrub_deep(data), ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def json_response(data, status: int = 200) -> Response:
    return Response(status, encode_json(data))


def error_response(status: int, message: str) -> Response:
    return json_response({"error": message}, status)


Handler = Callable[[Request], Awaitable[Response]]


class Server:
    def __init__(self, handler: Handler, *, host: str = "127.0.0.1", port: int = 0):
        self.handler = handler
        self.host = host
        self.port = port
        self._server: asyncio.AbstractServer | None = None
        self._connections: set[asyncio.Task] = set()

    @property
    def allowed_hosts(self) -> set[str]:
        return {f"localhost:{self.port}", f"127.0.0.1:{self.port}", f"[::1]:{self.port}"}

    async def start(self) -> int:
        self._server = await asyncio.start_server(self._serve, self.host, self.port,
                                                  limit=MAX_HEADER_BYTES, reuse_address=True)
        self.port = self._server.sockets[0].getsockname()[1]
        return self.port

    async def stop(self) -> None:
        if self._server is not None:
            self._server.close()
            for task in list(self._connections):
                task.cancel()
            await asyncio.gather(*self._connections, return_exceptions=True)
            try:
                await asyncio.wait_for(self._server.wait_closed(), 2)
            except (asyncio.TimeoutError, Exception):  # noqa: BLE001, S110 - shutting down regardless
                pass
            self._server = None

    # one connection

    async def _serve(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        task = asyncio.current_task()
        self._connections.add(task)
        try:
            await self._exchange(reader, writer)
        except (ConnectionError, asyncio.IncompleteReadError, asyncio.CancelledError):
            pass
        except Exception:  # noqa: BLE001 - one bad connection must not take the server down
            from ..core.logging import ignored
            ignored("web interface: connection")
        finally:
            self._connections.discard(task)
            try:
                writer.close()
                await writer.wait_closed()
            except Exception:  # noqa: BLE001, S110 - the peer may already have gone
                pass

    async def _exchange(self, reader, writer) -> None:
        try:
            request = await asyncio.wait_for(self._read(reader), READ_TIMEOUT)
        except BadRequest as exc:
            await self._send(writer, error_response(400, str(exc)))
            return
        except asyncio.TimeoutError:
            await self._send(writer, error_response(408, "request timed out"))
            return
        except _TooLarge:
            await self._send(writer, error_response(413, "the request is too large"))
            return
        host = request.headers.get("host", "").lower()
        if host not in self.allowed_hosts:
            await self._send(writer, error_response(403, "unexpected host"))
            return
        try:
            response = await self.handler(request)
        except BadRequest as exc:
            response = error_response(400, str(exc))
        except Exception:  # noqa: BLE001 - never show a trace to the browser
            response = error_response(500, "something went wrong; see Eirene's log")
        if response.stream is not None:
            await self._stream(reader, writer, response)
        else:
            await self._send(writer, response)

    async def _read(self, reader) -> Request:
        try:
            head = await reader.readuntil(b"\r\n\r\n")
        except asyncio.LimitOverrunError as exc:
            raise _TooLarge() from exc
        lines = head.decode("latin-1").split("\r\n")
        try:
            method, target, version = lines[0].split(" ")
        except ValueError as exc:
            raise BadRequest("malformed request line") from exc
        if not version.startswith("HTTP/1."):
            raise BadRequest("unsupported protocol")
        headers: dict[str, str] = {}
        for line in lines[1:]:
            if not line:
                continue
            name, _, value = line.partition(":")
            headers[name.strip().lower()] = value.strip()
        parts = urlsplit(target)
        query = {key: values[-1] for key, values in parse_qs(parts.query, keep_blank_values=True).items()}
        body = b""
        if "transfer-encoding" in headers:
            raise BadRequest("chunked requests are not supported")
        length = headers.get("content-length", "0")
        if not length.isdigit():
            raise BadRequest("bad content length")
        size = int(length)
        if size > (UPLOAD_BYTES if parts.path.endswith("/attachments") else MAX_BODY_BYTES):
            raise _TooLarge()
        if size:
            body = await reader.readexactly(size)
        return Request(method.upper(), unquote(parts.path), query, headers, body)

    async def _send(self, writer, response: Response) -> None:
        head = [f"HTTP/1.1 {response.status} {REASONS.get(response.status, 'OK')}",
                f"Content-Type: {response.content_type}", f"Content-Length: {len(response.body)}",
                "Connection: close", "Cache-Control: no-store", "X-Content-Type-Options: nosniff",
                "Referrer-Policy: no-referrer", "Cross-Origin-Resource-Policy: same-origin"]
        head += [f"{name}: {value}" for name, value in response.headers.items()]
        writer.write(("\r\n".join(head) + "\r\n\r\n").encode("latin-1") + response.body)
        await writer.drain()

    async def _stream(self, reader, writer, response: Response) -> None:
        head = [f"HTTP/1.1 {response.status} {REASONS.get(response.status, 'OK')}",
                f"Content-Type: {response.content_type}", "Connection: close",
                "Cache-Control: no-store", "X-Accel-Buffering: no", "X-Content-Type-Options: nosniff",
                "Referrer-Policy: no-referrer", "Cross-Origin-Resource-Policy: same-origin"]
        head += [f"{name}: {value}" for name, value in response.headers.items()]
        writer.write(("\r\n".join(head) + "\r\n\r\n").encode("latin-1"))
        await writer.drain()
        # The browser closing the tab shows up as the peer ending the stream.
        gone = asyncio.ensure_future(reader.read(1))
        chunks = response.stream.__aiter__()
        pending = None
        try:
            while True:
                pending = pending or asyncio.ensure_future(chunks.__anext__())
                done, _ = await asyncio.wait({pending, gone}, return_when=asyncio.FIRST_COMPLETED)
                if gone in done:
                    return
                try:
                    chunk = pending.result()
                except StopAsyncIteration:
                    return
                pending = None
                writer.write(chunk)
                await writer.drain()
        finally:
            for task in (pending, gone):
                if task is not None and not task.done():
                    task.cancel()
            aclose = getattr(response.stream, "aclose", None)
            if aclose is not None:
                try:
                    await aclose()
                except Exception:  # noqa: BLE001, S110 - the stream is being abandoned anyway
                    pass


class _TooLarge(Exception):
    pass


def sse(data, *, event_id: int | str | None = None, event: str = "") -> bytes:
    """One server-sent event."""
    lines = []
    if event_id is not None:
        lines.append(f"id: {event_id}")
    if event:
        lines.append(f"event: {event}")
    lines.append("data: " + encode_json(data).decode("utf-8"))
    return ("\n".join(lines) + "\n\n").encode("utf-8")
