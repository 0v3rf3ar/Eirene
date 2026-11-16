"""What a slash command may ask of the application it runs in.

Three hosts run the same commands: the terminal application, the web interface and headless
runs. A command written against this surface works in all three; anything else it reaches
for (a widget, the screen) ties it to the terminal, and tests/test_command_host.py lists
those commands by name.
"""

from __future__ import annotations

import asyncio
from typing import Any, Coroutine, Protocol


class CommandHost(Protocol):
    config: Any
    agent: Any
    sandbox: Any
    session: Any
    turn: Any                       # the running turn, or something falsy/done when idle
    theme: str

    # Saying things. Content is plain text or a Rich renderable, never a widget.
    def say(self, text: str, kind: str = "info", *, markdown: bool = False) -> None: ...
    async def show(self, content: Any) -> None:
        """A block of output in the conversation (a table, a plan)."""
    async def echo_user(self, text: str) -> None:
        """Show text as if the user had typed it, before a turn runs on it."""
    def popup(self, content: Any) -> None:
        """Reference material beside the conversation, not part of it."""

    # Asking.
    async def ask_choice(self, title: str, options: list, **kwargs: Any) -> str | None: ...
    async def ask_tabs(self, title: str, tabs: list, **kwargs: Any) -> tuple[int, str | None]: ...
    async def ask_text(self, label: str, secret: bool = False) -> str | None: ...

    # Doing.
    def spawn(self, coroutine: Coroutine, *, name: str, background: bool = True) -> asyncio.Task: ...
    async def switch_session(self, session_id: str, **kwargs: Any) -> None: ...
    def refresh_mode_line(self) -> None: ...
    def settle_status(self) -> None:
        """A command that drove the status line itself is finished with it."""
    def _save_config(self) -> None: ...
    async def _run_turn(self, text: str, **kwargs: Any) -> None: ...


MEMBERS = frozenset(CommandHost.__annotations__) | {
    name for name, value in vars(CommandHost).items() if callable(value) and not name.startswith("__")}
