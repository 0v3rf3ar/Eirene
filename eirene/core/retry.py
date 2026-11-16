"""When a failed provider request is tried again, and how long to wait first.

One policy object answers both questions, so the agent's loop and a provider's own
quick second attempt cannot drift apart.
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

from .errors import ProviderError


@dataclass(frozen=True)
class Policy:
    attempts: int                                   # total tries, the first included
    first_delay: float = 1.0
    max_delay: float = 60.0
    # Which errors qualify; by default, the ones the provider marked retryable.
    when: Callable[[ProviderError], bool] | None = None

    def wait(self, exc: ProviderError, attempt: int, *, produced: bool = False) -> float | None:
        """Seconds to wait before trying again after `attempt` failed, or None to give up.

        Never after output has been produced: repeating the request would repeat it.
        A provider's own Retry-After wins over the doubling delay.
        """
        if produced or attempt >= self.attempts:
            return None
        if not (self.when(exc) if self.when is not None else exc.retryable):
            return None
        if exc.retry_after is not None:
            return max(0.0, float(exc.retry_after))
        return min(self.first_delay * 2 ** max(0, attempt - 1), self.max_delay)
