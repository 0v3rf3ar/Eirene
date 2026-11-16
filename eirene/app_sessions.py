"""Starting, clearing and switching sessions, and redrawing a saved one.

A part of the terminal application (eirene/app.py), which mixes this class in.
"""

from __future__ import annotations

import asyncio
import os
import re
from concurrent.futures import ThreadPoolExecutor


from .core import paths
from .core import plans as plan_mod
from .core import user_shell
from .core.errors import EireneError
from .core.session import Session
from .core.usage import Usage as UsageTotals
from .providers import registry as providers
from .tools import registry as tool_registry
from .ui.chat import (AnswerBlock, ArtBlock, ChangeBlock, NoticeBlock, ToolBlock, UserBlock, ShellBlock)
from .ui.splash import StartupSplash

from .app_restart import invocation


class SessionControl:
    async def replay_transcript(self) -> int:
        """Redraw a resumed conversation."""
        cards: dict[str, ToolBlock] = {}
        attachment_cards: dict[str, ToolBlock] = {}
        process_cards: dict[str, ToolBlock] = {}
        poll_processes: dict[str, str] = {}
        shown = 0
        history = self.session.transcript_messages or self.session.messages
        for message in history:
            role = message.get("role")
            body = str(message.get("content") or "")
            if role == "user" and (record := user_shell.parse_record(body)) is not None:
                await self.push(ShellBlock(record.command, output=record.output,
                                           exit_code=record.exit_code, seconds=record.seconds,
                                           finished=True))
                shown += 1
            elif role == "user":
                if not message.get("attachments"):
                    attachment_cards.clear()
                await self.push(UserBlock(body, file_tokens=[item["token"]
                    for item in message.get("files") or [] if item.get("token")]))
                shown += 1
            elif role == "assistant":
                if message.get("context_state"):
                    continue
                if body.strip():
                    block = AnswerBlock()
                    block.feed(body)
                    await self.push(block)
                    block.flush()
                    shown += 1
                for call in message.get("tool_calls") or []:
                    if call.get("name") == "read_output":
                        continue
                    if call.get("name") == "poll_process":
                        poll_processes[str(call.get("id", ""))] = str(
                            (call.get("arguments") or {}).get("process_id", ""))
                        continue
                    attachment_id = str(call.get("attachment_id") or
                        ((call.get("arguments") or {}).get("attachment_id")
                         if call.get("name") == "read_attachment" else "") or "")
                    if attachment_id and attachment_id in attachment_cards:
                        cards[str(call.get("id", ""))] = attachment_cards[attachment_id]
                        continue
                    label = (call.get("label") or
                             tool_registry.describe(call.get("name", ""),
                                                    call.get("arguments") or {},
                                                    self.sandbox))
                    if call.get("preview"):
                        card = await self.push(ChangeBlock(
                            label, str(call.get("preview") or ""),
                            str(call.get("action") or "Update")))
                    else:
                        card = await self.push(self._tool_card(call.get("name", ""), label))
                    cards[str(call.get("id", ""))] = card
                    if attachment_id:
                        attachment_cards[attachment_id] = card
                    shown += 1
            elif role == "tool":
                call_id = str(message.get("tool_call_id", ""))
                card = cards.get(call_id)
                process_id = poll_processes.get(call_id)
                if process_id:
                    # Polls are hidden, but their terminal results belong to the
                    # original command, including host-generated completions.
                    if not body.startswith(f"{process_id}: exited "):
                        continue
                    card = process_cards.get(process_id)
                if card is not None:
                    pending = re.match(r"Still running as managed process ([\w-]+)", body)
                    if pending:
                        process_cards[pending[1]] = card
                    card.artifact_id = str(message.get("artifact_id") or "")
                    failed = bool(message.get("is_error"))
                    if process_id:
                        failed = failed or not body.startswith(f"{process_id}: exited 0; succeeded")
                    card.finish(body, failed,
                                card.seconds + float(message.get("seconds") or 0.0))
                    card.flush()
        def typed(message: dict) -> str:
            body = str(message.get("content", ""))
            record = user_shell.parse_record(body)
            return "!" + record.command if record else body
        self.prompt.recall_from([typed(m) for m in history if m.get("role") == "user"])
        if shown:
            await self.push(NoticeBlock(
                f"resumed {shown} earlier messages - the model has them in context"))
        return shown

    def _restore_provider(self) -> None:
        key = self.config.provider
        if not key:
            self.call_after_refresh(self.say,
                                    "no provider yet - run /connect to add an API key")
            return
        try:
            key = providers.resolve_alias(key)
            model = (self.config.provider_config(key).get("model")
                     or self.config.model or providers.default_model(key))
            self.agent.use(providers.build(key, self.config), key, model)
        except EireneError as exc:
            self.call_after_refresh(self.say, exc.user_message(), "warn")

    def clear_session(self) -> None:
        """Forget this session and its log."""
        self.clear_prompt_suggestion()
        if self.turn and not self.turn.done():
            self.say("still working - press esc first", "warn")
            return
        self.session.clear()
        self._web_mirror({"t": "cleared"})
        self.agent.always.clear()
        self._titled = False
        self._recaps.pop(self.session.id, None)
        self.name_the_tab()
        self.agent.usage = UsageTotals()
        plan_mod.clear(self.sandbox.root, self.session.id)
        self.refresh_plan()
        self.transcript.reset()
        self.call_later(self.push, ArtBlock(
            self._banner_text(), reflow=self._banner_text))

    async def switch_session(self, session_id: str, *, initial: bool = False) -> None:
        """Replace the active session and redraw its saved conversation."""
        self.clear_prompt_suggestion()
        if session_id == self.session.id and not initial:
            self.say("already in that session")
            return
        if self.turn and not self.turn.done():
            self.say("still working - press esc first", "warn")
            return
        from .core import background
        holder = background.active(session_id)
        if holder is not None and holder.pid != os.getpid():
            where = ("open in another terminal" if holder.attached else
                     f"running in the background; bring it back from a shell with {invocation()} --resume {session_id}")
            self.say(f"that session is {where}", "warn")
            return
        previous = self.session
        splash = self.query_one(StartupSplash)
        splash.start()
        await asyncio.sleep(0)
        try:
            with ThreadPoolExecutor(max_workers=1) as loader:
                resumed = await asyncio.get_running_loop().run_in_executor(
                    loader, Session.resume, session_id)
        except EireneError as exc:
            splash.finish()
            self.say(exc.user_message(), "warn")
            return
        except Exception:
            splash.finish()
            raise
        try:
            hub = self._web_hub()
            if hub is not None and not initial:
                hub.mirror({"t": "navigate", "session": resumed.id})
            previous.close()
            self.session = resumed
            self.agent.session = resumed
            paths.use_session_temp(self.sandbox.root, resumed.id)
            self.agent.always.clear()
            self.agent.usage = UsageTotals()
            self._titled = bool(resumed.name)
            self.refresh_plan()
            self.transcript.reset()
            await self.push(ArtBlock(self._banner_text(), reflow=self._banner_text))
            await self.replay_transcript()
            self._restore_turn_note()
            self.name_the_tab()
        finally:
            splash.finish()
