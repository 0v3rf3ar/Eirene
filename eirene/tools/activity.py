"""Notifications when the set of live commands changes."""

from __future__ import annotations

from collections.abc import Callable


_listeners: set[Callable[[], None]] = set()


def subscribe(listener: Callable[[], None]) -> None:
    _listeners.add(listener)


def unsubscribe(listener: Callable[[], None]) -> None:
    _listeners.discard(listener)


def changed() -> None:
    for listener in tuple(_listeners):
        try:
            listener()
        except Exception:  # noqa: BLE001 - one listener's bug must not stop the others
            from ..core.logging import ignored
            ignored("activity listener")
