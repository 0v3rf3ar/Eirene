"""One answer to "try again?" and "after how long?"."""

from eirene.core.errors import AuthError, ConnectionFailed, ProviderError, RateLimitError
from eirene.core.retry import Policy


def test_only_retryable_errors_before_any_output_within_the_attempts():
    policy = Policy(3)
    down = ConnectionFailed("api.example")
    assert policy.wait(down, 1) == 1.0 and policy.wait(down, 2) == 2.0
    assert policy.wait(down, 3) is None, "the last attempt is not followed by another"
    assert policy.wait(down, 1, produced=True) is None, "never repeat a request that already answered"
    assert policy.wait(AuthError(), 1) is None
    assert policy.wait(ProviderError("bad request"), 1) is None


def test_delay_doubles_to_a_ceiling_and_the_provider_can_name_its_own():
    policy = Policy(20, first_delay=1.0, max_delay=60.0)
    down = ConnectionFailed("api.example")
    assert [policy.wait(down, attempt) for attempt in range(1, 9)] == [1, 2, 4, 8, 16, 32, 60, 60]
    assert policy.wait(RateLimitError(retry_after=7), 5) == 7.0
    assert policy.wait(RateLimitError(retry_after=-3), 1) == 0.0
    assert policy.wait(RateLimitError(), 1) == 1.0


def test_a_narrower_rule_can_replace_the_retryable_flag():
    policy = Policy(2, first_delay=0.0, when=lambda exc: "glitch" in str(exc))
    assert policy.wait(ProviderError("tls glitch"), 1) == 0.0
    assert policy.wait(ConnectionFailed("api.example"), 1) is None
    assert policy.wait(ProviderError("tls glitch"), 2) is None


def test_final_failures_say_what_to_do_next_and_retry_notices_do_not():
    down = ConnectionFailed("api.example", "timed out")
    assert str(down) == "cannot reach api.example (timed out)"
    assert down.user_message().startswith("cannot reach api.example (timed out). Check your network")
    assert "/connect" in AuthError().user_message()
    from eirene.core.errors import ModelNotFound
    assert ModelNotFound("m").user_message() == "model 'm' not available. Choose one the provider offers with /model."
    assert ProviderError("plain").user_message() == "plain"
