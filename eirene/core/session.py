"""Append-only jsonl session log."""

from __future__ import annotations

import json
import os
import re
import time
import uuid
from pathlib import Path
from typing import Any, Iterator

from .errors import SessionError
from .text import scrub, scrub_deep
from . import paths
from . import safe_json

SCHEMA = 2
NAME_LIMIT = 60
NAME_WORDS = 6

# Openers that say nothing about the subject.
FILLER = re.compile(
    r"^(?:(?:hey|hi|hello|ok|okay|so|now|please|pls|kindly|eirene)[\s,]+|"
    r"(?:can|could|would|will)\s+you\s+(?:please\s+)?|"
    r"(?:i\s+(?:want|need|would\s+like)\s+(?:you\s+)?(?:to\s+)?)|"
    r"(?:let'?s|lets)\s+|(?:help\s+me\s+(?:to\s+)?)|"
    r"(?:make\s+sure\s+(?:you\s+)?)|(?:go\s+ahead\s+and\s+))+",
    re.IGNORECASE)


def name_from(text: str) -> str:
    """A short stand-in title until the model picks one."""
    cleaned = " ".join(str(text or "").split())
    cleaned = re.sub(r"\[pasted [^\]]*\]", "", cleaned).strip()
    cleaned = FILLER.sub("", cleaned).strip()
    if not cleaned:
        return "untitled"
    words = cleaned.split()
    short = " ".join(words[:NAME_WORDS]).rstrip(",.;:!?-")
    if len(words) > NAME_WORDS:
        short += "…"
    if len(short) > NAME_LIMIT:
        short = short[:NAME_LIMIT].rsplit(" ", 1)[0] + "…"
    return short[0].upper() + short[1:] if short else "untitled"


def clean_title(text: str, fallback: str = "") -> str:
    """Tidy a title the model wrote."""
    line = " ".join(str(text or "").split())
    line = re.sub(r"<think>.*?</think>", "", line, flags=re.IGNORECASE | re.DOTALL)
    line = line.split("\n")[0].strip().strip('"\'`').rstrip(".,;:!")
    line = re.sub(r"^(?:title|name)\s*[:\-]\s*", "", line, flags=re.IGNORECASE).strip()
    if not line or len(line) > NAME_LIMIT * 2 or len(line.split()) > 12:
        return fallback
    if len(line) > NAME_LIMIT:
        line = line[:NAME_LIMIT].rsplit(" ", 1)[0] + "…"
    return line[0].upper() + line[1:]


class Message(dict):
    """Normalised chat message."""

    @staticmethod
    def user(text: str, attachments: list[dict] | None = None,
             files: list[dict] | None = None) -> "Message":
        message = Message(role="user", content=text)
        if attachments:
            message["attachments"] = attachments
        if files:
            message["files"] = files
        return message

    @staticmethod
    def assistant(text: str = "", tool_calls: list[dict] | None = None) -> "Message":
        msg = Message(role="assistant", content=text)
        if tool_calls:
            msg["tool_calls"] = tool_calls
        return msg

    @staticmethod
    def tool(call_id: str, name: str, content: str, is_error: bool = False,
             seconds: float = 0.0) -> "Message":
        return Message(role="tool", tool_call_id=call_id, name=name,
                       content=content, is_error=is_error, seconds=seconds)

    @staticmethod
    def system(text: str) -> "Message":
        return Message(role="system", content=text)


class Session:
    """One conversation, one jsonl file."""

    def __init__(self, session_id: str, sandbox: Path, path: Path):
        self.id = session_id
        self.sandbox = sandbox
        self.path = path
        self.messages: list[Message] = []
        self.file_attachments: dict[str, dict] = {}
        self.transcript_messages: list[Message] | None = None
        # The turn_status record of the last turn when resumed, if it reached the end.
        self.last_turn: dict[str, Any] | None = None
        # Delegated agents started from this session, keyed by their session id.
        self.subagents: dict[str, dict[str, Any]] = {}
        self.started = time.time()
        self.name = ""
        self._handle = None
        self._closed = False

    # lifecycle

    @classmethod
    def create(cls, sandbox: Path, session_id: str | None = None) -> "Session":
        """Reserve a session; the file waits for real input."""
        session_id = session_id or str(uuid.uuid4())
        paths.ensure_tree()
        path = paths.sessions_dir() / f"{session_id}.jsonl"
        return cls(session_id, sandbox, path)

    @property
    def saved(self) -> bool:
        return self._handle is not None or self.path.exists()

    def start(self) -> None:
        """Open the log on the first real input."""
        if self._handle or self._closed:
            return
        paths.ensure_tree()
        self._open()
        self._write({"t": "meta", "schema": SCHEMA, "id": self.id,
                     "name": self.name, "sandbox": str(self.sandbox),
                     "started": self.started})

    def clear(self) -> None:
        """Forget the history and delete the log."""
        self.messages.clear()
        self.file_attachments.clear()
        self.subagents.clear()
        self.transcript_messages = None
        self.last_turn = None
        self.close()
        self._closed = False
        self.name = ""
        self.started = time.time()
        try:
            self.path.unlink()
        except OSError:
            pass

    @classmethod
    def resume(cls, session_id: str) -> "Session":
        path = paths.sessions_dir() / f"{session_id}.jsonl"
        if not path.exists():
            raise SessionError(f"no session {session_id}")
        records = list(read_records(path))
        meta = next((r for r in records if r.get("t") == "meta"), {})
        sandbox = Path(meta.get("sandbox", Path.cwd()))
        session = cls(session_id, sandbox, path)
        session.name = str(meta.get("name") or "")
        for record in records:
            if record.get("t") == "user":
                # A later turn that left no status was cancelled or cut off.
                session.last_turn = None
                for item in record.get("files") or []:
                    session.file_attachments[item["id"]] = item
            if record.get("t") == "turn_status":
                session.last_turn = record
            if record.get("t") == "rename" and record.get("name"):
                session.name = str(record["name"])
            if record.get("t") == "subagent" and record.get("session_id"):
                session.subagents[record["session_id"]] = dict(
                    name=str(record.get("agent") or "subagent"), status="interrupted",
                    read_only=bool(record.get("read_only", True)), activity="", tools=0,
                    started=float(record.get("ts") or 0), seconds=0.0)
            if record.get("t") == "subagent_status" and record.get("session_id") in session.subagents:
                session.subagents[record["session_id"]].update(
                    status=str(record.get("status") or "completed"),
                    tools=int(record.get("tools") or 0), seconds=float(record.get("seconds") or 0))
        session.messages = replay(records)
        session.transcript_messages = replay(records, apply_compaction=False)
        if not session.name:
            first = next((m for m in session.messages if m.get("role") == "user"), None)
            session.name = name_from(str(first.get("content", ""))) if first else ""
        session._open()
        return session

    def _open(self) -> None:
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            self._handle = open(self.path, "a", encoding="utf-8")
            if self.path.stat().st_size:
                with self.path.open("rb") as previous:
                    previous.seek(-1, os.SEEK_END)
                    if previous.read(1) != b"\n":
                        # Preserve a torn record as an invalid line; never join
                        # a new valid record onto its incomplete JSON payload.
                        self._handle.write("\n")
                        self._handle.flush()
        except OSError as exc:
            raise SessionError(f"cannot open session log: {exc}") from exc

    def close(self) -> None:
        self._closed = True
        if self._handle:
            try:
                self._handle.flush()
                self._handle.close()
            except OSError:
                pass
            self._handle = None

    # writing

    def _write(self, record: dict[str, Any]) -> None:
        if not self._handle:
            return
        record.setdefault("ts", time.time())
        try:
            line = json.dumps(record, ensure_ascii=False)
            try:
                line.encode("utf-8")
            except UnicodeEncodeError:
                # A lone surrogate (invalid JSON escape, undecodable file name): keep the
                # record, minus the characters that cannot be stored.
                line = json.dumps(scrub_deep(record), ensure_ascii=False)
            self._handle.write(line + "\n")
            self._handle.flush()
            if record.get("t") in {"assistant", "tool_state", "tool_result", "compact", "provider_tool"}:
                os.fsync(self._handle.fileno())
        except (OSError, TypeError, ValueError) as exc:
            raise SessionError(f"cannot persist session: {exc}") from exc

    def add_user(self, text: str, attachments: list[dict] | None = None,
                 files: list[dict] | None = None) -> Message:
        text = scrub(text)
        if not self.name:
            self.name = name_from(text)
        self.start()
        msg = Message.user(text, attachments, files)
        self.messages.append(msg)
        record = {"t": "user", "content": text}
        if attachments:
            record["attachments"] = attachments
        if files:
            record["files"] = files
            self.file_attachments.update({item["id"]: item for item in files})
        self._write(record)
        return msg

    def attach_state(self, key: str, text: str) -> None:
        """Record session state on the newest message, a user message not yet sent to a model."""
        key, text = scrub(key), scrub(text)
        self.messages[-1]["context_state"] = key
        self.messages[-1]["state_text"] = text
        self._write({"t": "state", "key": key, "text": text})

    def add_assistant(self, text: str, tool_calls: list[dict] | None = None,
                      thinking: str = "", *, response_items: list[dict] | None = None,
                      gemini_parts: list[dict] | None = None,
                      reasoning_content: str | None = None,
                      anthropic_blocks: list[dict] | None = None,
                      host_generated: bool = False, context_state: str = "") -> Message:
        text, thinking, reasoning_content = scrub(text), scrub(thinking), scrub(reasoning_content)
        tool_calls = scrub_deep(tool_calls)
        response_items, gemini_parts, anthropic_blocks = (
            scrub_deep(response_items), scrub_deep(gemini_parts), scrub_deep(anthropic_blocks))
        msg = Message.assistant(text, tool_calls)
        self.messages.append(msg)
        record: dict[str, Any] = {"t": "assistant", "content": text}
        if host_generated:
            msg["host_generated"] = record["host_generated"] = True
        if context_state:
            msg["context_state"] = record["context_state"] = context_state
        for key, value in (("reasoning_content", reasoning_content), ("anthropic_blocks", anthropic_blocks)):
            if value is not None:
                msg[key] = value
                record[key] = value
        if gemini_parts is not None:
            msg["gemini_parts"] = gemini_parts
            record["gemini_parts"] = gemini_parts
        if response_items is not None:
            msg["response_items"] = response_items
            record["response_items"] = response_items
        if tool_calls:
            record["tool_calls"] = tool_calls
        if thinking:
            record["thinking"] = thinking
        self._write(record)
        return msg

    def add_tool_result(self, call_id: str, name: str, content: str,
                        is_error: bool = False, seconds: float = 0.0,
                        artifact_id: str = "") -> Message:
        call_id, name, content = scrub(call_id), scrub(name), scrub(content)
        msg = Message.tool(call_id, name, content, is_error, seconds)
        if artifact_id:
            msg["artifact_id"] = artifact_id
        self.messages.append(msg)
        self._write({"t": "tool_result", "tool_call_id": call_id, "name": name,
                     "content": content, "is_error": is_error, "seconds": seconds,
                     "artifact_id": artifact_id})
        return msg

    def repair_pending(self, reason: str = "interrupted; execution outcome is unknown; inspect state before retrying") -> None:
        pending = {}
        for message in self.messages:
            for call in message.get("tool_calls", []):
                pending[call["id"]] = call
            if message.get("role") == "tool":
                pending.pop(message.get("tool_call_id"), None)
        for call in pending.values():
            self.add_tool_result(call["id"], call["name"], reason, True)
            self.add_note("tool_state", call_id=call["id"], state="outcome_unknown")

    def rename(self, name: str) -> None:
        """Give the session a better title."""
        title = scrub(name or "").strip()
        if not title or title == self.name:
            return
        self.name = title
        self._write({"t": "rename", "name": title})

    def add_note(self, kind: str, **fields: Any) -> None:
        """Log a non-conversational event."""
        self._write({"t": kind, **fields})

    def replace_history(self, messages: list[Message], summary: str) -> None:
        """Swap history after a compaction."""
        self.messages = list(messages)
        self._write({"t": "compact", "summary": summary,
                     "messages": [dict(m) for m in messages]})


def read_records(path: Path) -> Iterator[dict[str, Any]]:
    """Yield records, skipping corrupt lines."""
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            for line in handle:
                line = line.strip()
                if not line:
                    continue
                try:
                    record = safe_json.loads(line)
                except (json.JSONDecodeError, ValueError):
                    continue
                if isinstance(record, dict):
                    yield record
    except OSError as exc:
        raise SessionError(f"cannot read session: {exc}") from exc


def _str(value: Any) -> str:
    """Text for a field that should be a string, whatever a damaged or hand-edited log holds."""
    if value is None:
        return ""
    if isinstance(value, str):
        return scrub(value)
    try:
        return scrub(json.dumps(value, ensure_ascii=False))
    except (TypeError, ValueError):
        return scrub(str(value))


def _dicts(value: Any) -> list[dict]:
    return [item for item in value if isinstance(item, dict)] if isinstance(value, list) else []


def _calls(value: Any) -> list[dict] | None:
    """Tool calls with the shape the rest of Eirene reads: a dict each, with text id and name."""
    if not isinstance(value, list):
        return None
    calls = []
    for item in value:
        if not isinstance(item, dict):
            continue
        arguments = item.get("arguments")
        calls.append({**scrub_deep(item), "id": _str(item.get("id")), "name": _str(item.get("name")),
                      "arguments": scrub_deep(arguments) if isinstance(arguments, dict) else {}})
    return calls


def _seconds(value: Any) -> float:
    try:
        number = float(value or 0.0)
    except (TypeError, ValueError):
        return 0.0
    return number if number == number and abs(number) < 1e12 else 0.0


def _message(raw: Any) -> Message | None:
    """One stored message, repaired; None when it is not a message at all."""
    if not isinstance(raw, dict):
        return None
    message = Message(scrub_deep(raw))
    message["role"] = _str(raw.get("role")) or "user"
    message["content"] = _str(raw.get("content"))
    if "tool_calls" in message:
        message["tool_calls"] = _calls(raw.get("tool_calls")) or []
    for key in ("attachments", "files"):
        if key in message:
            message[key] = _dicts(raw.get(key))
    if message["role"] == "tool":
        message["tool_call_id"] = _str(raw.get("tool_call_id"))
        message["name"] = _str(raw.get("name"))
        message["seconds"] = _seconds(raw.get("seconds"))
    return message


def replay(records: list[dict[str, Any]], *, apply_compaction: bool = True) -> list[Message]:
    """Rebuild message history from records.

    A record that is damaged or edited by hand is repaired or skipped; it never stops
    a conversation from opening.
    """
    messages: list[Message] = []
    for record in records:
        try:
            _apply(messages, record, apply_compaction)
        except (TypeError, ValueError, KeyError, AttributeError, OverflowError):
            continue
    return messages


def _apply(messages: list[Message], record: dict[str, Any], apply_compaction: bool) -> None:
    kind = record.get("t")
    if kind == "user":
        messages.append(Message.user(_str(record.get("content")), _dicts(record.get("attachments")) or None,
                                     _dicts(record.get("files")) or None))
    elif kind == "assistant":
        messages.append(Message.assistant(_str(record.get("content")), _calls(record.get("tool_calls"))))
        if record.get("response_items") is not None:
            messages[-1]["response_items"] = scrub_deep(record["response_items"])
        if record.get("gemini_parts") is not None:
            messages[-1]["gemini_parts"] = scrub_deep(record["gemini_parts"])
        for key in ("reasoning_content", "anthropic_blocks", "host_generated", "context_state"):
            if record.get(key) is not None:
                messages[-1][key] = scrub_deep(record[key])
    elif kind == "state":
        if messages and messages[-1].get("role") == "user":
            messages[-1]["context_state"] = _str(record.get("key"))
            messages[-1]["state_text"] = _str(record.get("text"))
    elif kind == "tool_result":
        messages.append(Message.tool(_str(record.get("tool_call_id")), _str(record.get("name")),
                                     _str(record.get("content")), bool(record.get("is_error", False)),
                                     _seconds(record.get("seconds"))))
        if record.get("artifact_id"):
            messages[-1]["artifact_id"] = _str(record["artifact_id"])
    elif kind == "compact" and apply_compaction:
        raw = record.get("messages")
        rebuilt = [m for m in (_message(item) for item in (raw if isinstance(raw, list) else [])) if m]
        messages[:] = rebuilt
    elif kind == "provider_tool" and not apply_compaction:
        identity = _str(record.get("id"))
        if not identity:
            return
        if record.get("finished"):
            msg = Message.tool(identity, _str(record.get("name")), _str(record.get("result")),
                               bool(record.get("is_error")))
            msg["artifact_id"] = _str(record.get("artifact_id"))
            messages.append(msg)
        else:
            messages.append(Message.assistant("", [{"id": identity, "name": _str(record.get("name")),
                "arguments": {}, "label": _str(record.get("label")),
                "attachment_id": _str(record.get("attachment_id"))}]))


def list_sessions(limit: int = 50, sandbox: Path | str | None = None) -> list[dict[str, Any]]:
    """Recent sessions, newest first."""
    from .session_index import metadata
    wanted = str(Path(sandbox).expanduser().resolve()) if sandbox else ""
    rows = metadata()
    return [info for info in rows if not wanted or info["sandbox"] == wanted][:limit]


def search_sessions(query: str, *, sandbox: Path | str | None = None,
                    limit: int = 20) -> list[dict[str, Any]]:
    """Search titles and conversational text without loading corrupt records."""
    needle = " ".join(query.lower().split())
    if not needle:
        return list_sessions(limit=limit, sandbox=sandbox)
    results = []
    for info in list_sessions(limit=500, sandbox=sandbox):
        haystack = [str(info.get("name") or "")]
        snippets = []
        try:
            for record in read_records(Path(info["path"])):
                if record.get("t") in ("user", "assistant"):
                    content = " ".join(str(record.get("content") or "").split())
                    haystack.append(content)
                    if needle in content.lower() and len(snippets) < 2:
                        snippets.append(content[:180])
        except SessionError:
            continue
        if needle in "\n".join(haystack).lower():
            results.append({**info, "snippets": snippets})
            if len(results) >= limit:
                break
    return results


def export_session(session_id: str, destination: Path, format: str = "markdown") -> Path:
    session = Session.resume(session_id)
    try:
        destination.parent.mkdir(parents=True, exist_ok=True)
        if format == "json":
            payload = {"schema": SCHEMA, "id": session.id, "name": session.name,
                       "sandbox": str(session.sandbox),
                       "messages": [dict(message) for message in session.messages]}
            destination.write_text(json.dumps(payload, indent=2, ensure_ascii=False),
                                   encoding="utf-8")
        elif format == "markdown":
            rows = [f"# {session.name or 'Eirene session'}", ""]
            for message in session.messages:
                role = message.get("role")
                if role not in ("user", "assistant", "tool") or message.get("context_state"):
                    continue
                title = {"user": "User", "assistant": "Eirene", "tool": "Tool"}[role]
                if role == "tool":
                    title += f": {message.get('name', '')}"
                rows.extend([f"## {title}", "", str(message.get("content") or ""), ""])
            destination.write_text("\n".join(rows), encoding="utf-8")
        else:
            raise SessionError("export format must be markdown or json")
    except OSError as exc:
        raise SessionError(f"cannot export session: {exc}") from exc
    finally:
        session.close()
    return destination


def import_session(source: Path, sandbox: Path) -> "Session":
    """Import a JSON export into a new append-only local session."""
    try:
        body = safe_json.loads(source.read_text(encoding="utf-8", errors="replace"))
    except (OSError, json.JSONDecodeError, ValueError) as exc:
        raise SessionError(f"cannot import session: {exc}") from exc
    if not isinstance(body, dict) or not isinstance(body.get("messages"), list):
        raise SessionError("import file is not an Eirene session export")
    session = Session.create(sandbox)
    session.name = clean_title(str(body.get("name") or ""))
    for raw in body["messages"]:
        if not isinstance(raw, dict):
            continue
        role = raw.get("role")
        if role == "user":
            session.add_user(str(raw.get("content") or ""), raw.get("attachments"), raw.get("files"))
            if raw.get("context_state"):
                session.attach_state(str(raw["context_state"]), str(raw.get("state_text") or ""))
        elif role == "assistant":
            session.add_assistant(str(raw.get("content") or ""), raw.get("tool_calls"),
                                  gemini_parts=raw.get("gemini_parts"),
                                  reasoning_content=raw.get("reasoning_content"),
                                  anthropic_blocks=raw.get("anthropic_blocks"),
                                  response_items=raw.get("response_items"),
                                  host_generated=raw.get("host_generated") is True,
                                  context_state=str(raw.get("context_state") or ""))
        elif role == "tool":
            session.add_tool_result(str(raw.get("tool_call_id") or ""),
                                    str(raw.get("name") or ""),
                                    str(raw.get("content") or ""),
                                    bool(raw.get("is_error")),
                                    float(raw.get("seconds") or 0.0))
    session.close()
    return session
