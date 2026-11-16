"""What follows an answer: a session title, a recap, a suggested next prompt, choices.

A part of the terminal application (eirene/app.py), which mixes this class in.
"""

from __future__ import annotations

import asyncio

from textual.css.query import NoMatches

from .core import questions
from .core import recap as recap_mod
from .core.modes import Mode
from .core.session import clean_title
from .tools import registry as tool_registry
from .ui.chat import (RecapBlock,
                      UserBlock)



class AfterTurn:
    def _name_the_session(self, request: str, answer) -> None:
        """Let the model name a fresh session."""
        if self._titled or not self.session.saved or not self.agent.ready:
            return
        self._titled = True
        reply = getattr(answer, "buffer", "") or ""
        self.spawn(self._ask_for_a_title(request, reply), name="session title")

    async def _ask_for_a_title(self, request: str, reply: str) -> None:
        try:
            raw = await self.agent.title(request, reply)
        except asyncio.CancelledError:
            raise
        except Exception:  # noqa: BLE001 - a missing title is cosmetic
            self.runtime_logger.warning("session.title_failed", exc_info=True)
            return
        title = clean_title(raw)
        if not title or not self.session.saved:
            return
        self.session.rename(title)
        self.name_the_tab()

    def _offer_recap(self) -> None:
        """Measure once the finished turn is laid out, then maybe recap."""
        session, turn = self.session, self.turn
        self.call_after_refresh(self._maybe_recap, session, turn)

    def _transcript_height(self) -> tuple[int, int]:
        """Rendered transcript height and the visible screen height, in rows."""
        return self.transcript.virtual_size.height, self.transcript.size.height

    def _maybe_recap(self, session, turn) -> None:
        """Show a short recap once the chat has grown by a couple of screens."""
        if (not self.config.get("recap", True) or not self.agent.ready
                or session is not self.session or self.turn is not turn):
            return
        if self._recap_task is not None and not self._recap_task.done():
            return
        try:
            height, screen = self._transcript_height()
        except NoMatches:
            return
        tracker = self._recaps.setdefault(session.id, recap_mod.Tracker())
        if not tracker.due(height, screen):
            return

        async def generate():
            try:
                text = await asyncio.wait_for(self.agent.recap(), 120)
            except asyncio.CancelledError:
                raise
            except Exception:  # noqa: BLE001 - a recap is optional
                self.runtime_logger.warning("recap.failed", exc_info=True)
                text = ""
            # Never interleave with a newer turn's output or another session;
            # a later completed turn retries since the mark did not move.
            if session is not self.session or self.turn is not turn:
                return
            # A failed or unusable reply waits for more growth instead of
            # costing a request after every turn.
            tracker.shown(height)
            if text and self.config.get("recap", True):
                await self.push(RecapBlock(text))

        self._recap_task = self.spawn(generate(), name="session recap")

    def clear_prompt_suggestion(self) -> None:
        self._suggestion_generation += 1
        if self._suggestion_task is not None and not self._suggestion_task.done():
            self._suggestion_task.cancel()
        self._suggestion_task = None
        try:
            self.prompt.prompt_suggestion = ""
        except NoMatches:
            pass  # The input is already gone while the app shuts down.

    def _set_suggestion_status(self, text: str) -> None:
        self._suggestion_status = text

    def set_prompt_suggestions(self, enabled: bool) -> None:
        self.config.set("prompt_suggest", enabled)
        self.config.save()
        self.clear_prompt_suggestion()
        self._set_suggestion_status("Waiting for a completed reply" if enabled else "Disabled")
        if not enabled or (self.turn and not self.turn.done()):
            return
        exchange = self._last_suggestion_exchange
        if exchange and exchange[0] == self.session.id:
            self._offer_prompt_suggestion(exchange[1], exchange[2])
            return
        # Enabling after a reply (including a resumed session) should work now,
        # not require the user to send another prompt first.
        request = reply = ""
        for message in self.session.messages:
            if message.get("role") == "user":
                request, reply = str(message.get("content") or ""), ""
            elif message.get("role") == "assistant" and message.get("content"):
                reply = str(message["content"])
        if request and reply:
            self._offer_prompt_suggestion(request, reply)

    def _offer_prompt_suggestion(self, request: str, answer) -> None:
        if not self.config.get("prompt_suggest", False):
            return
        if not self.agent.ready:
            self._set_suggestion_status("Connect a provider first (/connect)")
            return
        reply = answer if isinstance(answer, str) else getattr(answer, "buffer", "") or ""
        if not reply.strip():
            self._set_suggestion_status("Waiting for a completed reply")
            return
        self.clear_prompt_suggestion()
        if questions.options_from(reply):
            self._set_suggestion_status("Skipped · the reply already offers choices")
            return
        generation = self._suggestion_generation
        session = self.session
        self._set_suggestion_status("Generating…")
        async def generate():
            try:
                suggestion = await asyncio.wait_for(self.agent.suggest_prompt(request, reply), 120)
                if (generation != self._suggestion_generation
                        or session is not self.session or self.prompt.text
                        or not self.config.get("prompt_suggest", False)):
                    return
                if not suggestion:
                    self._set_suggestion_status("No suggestion returned; switch off/on to retry")
                    return
                # Don't discard a valid suggestion just because a choice UI is
                # momentarily open. New input/turns cancel this task instead.
                while self.picker.waiting or self.permission.waiting:
                    await asyncio.sleep(0.1)
                self.prompt.prompt_suggestion = suggestion
                self._set_suggestion_status("Ready · Tab or → to accept")
            except asyncio.CancelledError:
                raise
            except Exception as exc:  # noqa: BLE001 - suggestions are optional
                self.runtime_logger.warning("suggestion.failed", exc_info=True)
                detail = "Request timed out" if isinstance(exc, asyncio.TimeoutError) else "Provider request failed"
                self._set_suggestion_status(detail + "; switch off/on to retry")
        self._suggestion_task = self.spawn(generate(), name="prompt suggestion")

    def _offer_choices(self, answer) -> None:
        """A question in prose still becomes a choice."""
        if self.agent.mode is Mode.AUTO:
            return
        body = getattr(answer, "buffer", "") or ""
        if not body.strip() or not questions.wants_an_answer(body):
            return
        self.spawn(self._choices_for(body), name="answer choices")

    async def _choices_for(self, body: str) -> None:
        options = questions.options_from(body)
        if not options and self.agent.ready:
            try:
                options = await self.agent.options_for(body)
            except asyncio.CancelledError:
                raise
            except Exception:  # noqa: BLE001 - choices are a convenience
                self.runtime_logger.warning("choices.failed", exc_info=True)
                options = []
        if len(options) < 2:
            return
        if self.turn and not self.turn.done():
            return
        self.clear_prompt_suggestion()
        chosen = await self._choose(questions.question_from(body), options)
        if not chosen or chosen == tool_registry.CHAT_OPTION:
            return
        await self.push(UserBlock(chosen))
        self.turn = self.spawn(self._run_turn(chosen), name="turn", background=False)
