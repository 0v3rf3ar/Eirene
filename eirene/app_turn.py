"""Running one turn: the agent's events become transcript blocks.

A part of the terminal application (eirene/app.py), which mixes this class in.
"""

from __future__ import annotations

import asyncio
from datetime import datetime

from textual.css.query import NoMatches

from .core import agent as agent_mod
from .core import notify, questions
from .core import plans as plan_mod
from .core.errors import EireneError
from .core.usage import Usage as UsageTotals
from .ui import art
from .ui.chat import (AnswerBlock, ChangeBlock, CommandBlock,
                      NoticeBlock, ToolBlock)
from .ui.diff_panel import DiffPanel
from .ui.status import clock_label, elapsed_label
from .ui.compaction import CompactionProgress


SHELL_TOOLS = ("run_command", "start_process", "poll_process", "Bash", "BashOutput", "KillShell")
PLAN_TOOLS = frozenset({"plan", "plan_update", "plan_set_status", "plan_clear"})
# Polling tools only refresh an earlier card; they never get one of their own.
HIDDEN_TOOLS = frozenset({"poll_process", "read_output"})


class TurnRunner:
    async def _run_turn(self, text: str, *, record_text: str | None = None,
                        attachments: list[dict] | None = None,
                        files: list[dict] | None = None, shown: str | None = None) -> None:
        self.clear_prompt_suggestion()
        web = self._web_hub()
        if web is not None:
            web.mirror_begin(shown or record_text or text, [item.get("name", "") for item in files or []])
        if self._recap_task is not None and not self._recap_task.done():
            # Don't compete with the new turn for the provider (local models).
            self._recap_task.cancel()
        self.status.start(art.session_spinner(self.session.id))
        self.companion.start_turn()
        self.mark_busy(True)
        answer: AnswerBlock | None = None
        reply_text = ""
        turn_completed = False
        cancelled = False
        cards: dict[str, ToolBlock] = {}
        attachment_cards: dict[str, ToolBlock] = {}
        compaction: CompactionProgress | None = None
        try:
            options = {"attachments": attachments} if attachments else {}
            if files:
                options["files"] = files
            async for event in self.agent.run(text, record_text=record_text, **options):
                web = self._web_hub()
                if web is not None:
                    web.mirror_event(event)
                self._activity = self._describe_activity(event, self._activity)
                if isinstance(event, (agent_mod.ToolStarted, agent_mod.ToolPreview,
                                      agent_mod.ToolFinished)) and event.name in HIDDEN_TOOLS:
                    continue
                if isinstance(event, agent_mod.Answer):
                    if event.text:
                        self.status.mark_activity()
                    reply_text += event.text
                    if answer is None:
                        answer = await self.push(AnswerBlock(), live=True)
                    answer.feed(event.text)
                elif isinstance(event, agent_mod.Thought):
                    self.status.set_phase("reasoning")
                elif isinstance(event, agent_mod.Phase):
                    self.status.set_phase(event.name)
                elif isinstance(event, agent_mod.Tokens):
                    self.status.set_tokens(event.input_tokens, event.output_tokens)
                elif isinstance(event, agent_mod.ContextCompaction):
                    self.status.set_phase("compacting context")
                    if event.stage == "complete":
                        if compaction is not None:
                            await compaction.remove()
                            compaction = None
                    else:
                        if compaction is None:
                            compaction = await self.show_compaction(event.stage)
                        compaction.set_stage(event.stage)
                elif isinstance(event, agent_mod.PlanChanged):
                    if event.steps:
                        objective = self.session.name or "Complete the current request"
                        plan_mod.update(self.sandbox.root, objective, event.steps,
                                        event.explanation, self.session.id)
                    else:
                        plan_mod.clear(self.sandbox.root, self.session.id)
                    self.refresh_plan()
                elif isinstance(event, agent_mod.ToolPreview):
                    self.clear_prompt_suggestion()
                    answer = None
                    cards[event.id] = await self.push(
                        ChangeBlock(event.label, event.diff,
                                    self._change_action(event.label)), live=True)
                elif isinstance(event, agent_mod.ToolStarted):
                    self.status.start_tool(event.id, event.kind)
                    self.companion.refresh_companion()
                    self.clear_prompt_suggestion()
                    answer = None
                    if event.attachment_id and event.attachment_id in attachment_cards:
                        card = attachment_cards[event.attachment_id]
                        cards[event.id] = card
                        card.finished = False
                        card.is_error = False
                        card.output = ""
                        card.result = ""
                        card.flush()
                    if event.name not in PLAN_TOOLS and event.id not in cards:
                        block = self._tool_card(event.name, event.label)
                        cards[event.id] = await self.push(block, live=True)
                        if event.attachment_id:
                            attachment_cards[event.attachment_id] = block
                elif isinstance(event, agent_mod.ToolOutput):
                    if event.chunk:
                        self.status.mark_activity()
                    card = cards.get(event.id)
                    if card:
                        card.feed(event.chunk)
                        if event.artifact_id:
                            card.artifact_id = event.artifact_id
                elif isinstance(event, agent_mod.ToolFinished):
                    self.status.finish_tool(event.id)
                    if event.reused:
                        continue
                    if event.name in PLAN_TOOLS:
                        self.refresh_plan()
                        continue
                    card = cards.get(event.id)
                    if card is None:
                        card = await self.push(self._tool_card(event.name, event.label))
                    card.finish(event.result, event.is_error, card.seconds + event.seconds)
                    card.artifact_id = event.artifact_id
                    card.flush()
                    self.query_one(DiffPanel).reload()
                elif isinstance(event, agent_mod.Notice):
                    if event.transient:
                        if event.phase in {"reconnecting", "waiting for response"}:
                            self.status.set_connection_wait()
                        else:
                            self.status.set_phase(event.phase)
                        continue
                    answer = None
                    await self.push(NoticeBlock(event.text))
                elif isinstance(event, agent_mod.Failed):
                    answer = None
                    await self.push(NoticeBlock(self._friendly_failure(event.text)))
                elif isinstance(event, agent_mod.TurnDone):
                    self.transcript.settle()
                    self._show_turn_note(event)
                    self.companion.finish_turn(
                        event.status == "completed" and questions.wants_an_answer(reply_text))
                    self._announce_done(event, answer)
                    self._name_the_session(record_text or text, answer)
                    self._offer_choices(answer)
                    if event.status == "completed":
                        turn_completed = True
                        self._last_suggestion_exchange = (self.session.id, record_text or text, reply_text)
                        self._offer_prompt_suggestion(record_text or text, reply_text)
                        self._offer_recap()
        except asyncio.CancelledError:
            cancelled = True
            try:
                self.transcript.settle()
                self.status.stop("stopped")
                self.companion.finish_turn(False)
                await self.push(NoticeBlock("stopped", "warn"))
            except NoMatches:
                pass
            raise
        finally:
            web = self._web_hub()
            if web is not None:
                web.mirror_end(cancelled=cancelled)
            if compaction is not None:
                await compaction.remove()
            if not turn_completed:
                self.clear_prompt_suggestion()
            self.mark_busy(False)
            try:
                if self.status.active:
                    self.status.stop()
                self.transcript.settle()
                self._note_fast_fallback()
                self.prompt.focus()
            except NoMatches:
                pass

    def _note_fast_fallback(self) -> None:
        """Say once when fast limits pushed this session back to standard speed."""
        state = self.agent.fast_state()
        if state == "cooling" and self._fast_state != "cooling":
            self.say("fast mode limit reached · continuing at standard speed; "
                     "fast resumes on its own after a short cooldown", "warn")
        self._fast_state = state
        self.refresh_mode_line()

    @staticmethod
    def _friendly_failure(detail: str) -> str:
        lowered = detail.lower()
        if "context" in lowered or "budget" in lowered:
            return "Your progress is saved. This model needs a shorter request or a larger context setting to continue."
        if any(word in lowered for word in ("connection", "unreachable", "timed out", "offline")):
            # Keep the cause: "which host, and why" is what tells a typo from an outage.
            return ("I couldn’t reach the model. Your progress is saved; reconnect and continue "
                    f"when it’s available.\n{detail}")
        # Configuration and permission failures still need their actionable reason.
        return detail

    def _tool_card(self, name: str, label: str) -> ToolBlock:
        """The transcript card for one tool call."""
        if name in SHELL_TOOLS:
            return CommandBlock(name, label)
        # Profile-driven providers summarise their own searches in the answer.
        return ToolBlock(name, label, hide_output=name == "web_search" and
                         getattr(self.agent.provider, "profile", None) is not None)

    def _change_action(self, label: str) -> str:
        """Create or Update, from what is on disk."""
        try:
            return "Update" if self.sandbox.resolve(label).exists() else "Create"
        except EireneError:
            return "Update"

    def _announce_done(self, event: agent_mod.TurnDone, answer) -> None:
        """Tell the desktop the turn is over."""
        if not self.config.get("notifications", False):
            return
        body = " ".join(getattr(answer, "buffer", "").split())[:140] if answer else ""
        if not body and event.seconds < 1 and not event.usage.total:
            return
        title = self.session.name or self.sandbox.root.name or "eirene"
        notify.send(title, body or f"done in {event.seconds:.0f}s")

    def _turn_note(self, event: agent_mod.TurnDone, now: datetime | None = None) -> str:
        moment = now or (datetime.fromtimestamp(event.finished) if event.finished else datetime.now())
        finished = clock_label(moment)
        if event.finished and moment.date() != datetime.now().date():
            finished = f"{moment:%b} {moment.day}, {finished}"
        if event.status != "completed":
            return f"{event.status} · {elapsed_label(event.seconds)} · {finished}"
        if event.seconds < 1 and not event.usage.total:
            return ""
        # Seeded so a resumed session shows the verb it showed live.
        verb = art.done_verb(int(event.finished) if event.finished else None)
        parts = [f"{verb} for {elapsed_label(event.seconds)}"]
        if event.usage.output_tokens:
            parts.append(f"{art.icon('tokens')} {event.usage.output_tokens} tokens")
        parts.append(finished)
        return " · ".join(parts)

    def _show_turn_note(self, event: agent_mod.TurnDone) -> None:
        self.status.stop(self._turn_note(event),
                         "done" if event.status == "completed" else "dot")

    def _restore_turn_note(self) -> None:
        """Show a resumed session's last turn; logs older than the timings have none."""
        turn = self.session.last_turn
        if not turn or "seconds" not in turn:
            self.status.stop()
            return
        self._show_turn_note(agent_mod.TurnDone(
            float(turn["seconds"]), 0.0, UsageTotals(output_tokens=int(turn.get("output_tokens") or 0)),
            str(turn.get("status") or "completed"), float(turn.get("ts") or 0)))
