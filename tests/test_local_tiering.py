"""Local model tiers follow measured speed, with a manual override."""

from __future__ import annotations

import json

import pytest

from eirene.core.config import Config
from eirene.providers import local_speed, registry
from eirene.providers.local_profile import (LocalProfile, PREFILL_BUDGET_SECONDS, TIER_PROMPT_TOKENS,
                                            Speed, capability_tier, hardware_tier, speed_tier)
from eirene.providers.llamacpp import LlamaCpp
from eirene.providers.ollama import Ollama


@pytest.fixture(autouse=True)
def home(eirene_home):
    return eirene_home


def machine(params=30.0, ram=64.0, threads=16, vram=24.0, **kwargs):
    return LocalProfile("full", params, ram, threads, vram, **kwargs)


# the three questions

@pytest.mark.parametrize("params,expected", [(None, "full"), (3, "compact"), (4.5, "compact"),
                                             (8, "balanced"), (10, "balanced"), (32, "full")])
def test_what_the_model_can_follow_depends_on_its_size(params, expected):
    assert capability_tier(params) == expected


def test_the_hardware_guess_is_unchanged_for_machines_never_measured():
    assert hardware_tier(8, 8, 0, True) == "compact"
    assert hardware_tier(64, 2, 24, True) == "compact"
    assert hardware_tier(32, 16, 0, False) == "compact"
    assert hardware_tier(16, 8, 0, True) == "balanced"
    assert hardware_tier(64, 16, 24, True) == "full"


@pytest.mark.parametrize("prefill,decode,expected", [
    (5000, 60, "full"), (400, 20, "full"),
    (300, 20, "balanced"),        # 7000 tokens would take 23 s to read
    (200, 20, "balanced"), (100, 20, "compact"),
    (5000, 5, "balanced"),         # reads fast, but writes too slowly for a rich tier
    (5000, 2, "compact"),
    (0, 0, "balanced"),            # nothing measured: the guess stands
])
def test_measured_speed_picks_the_richest_tier_that_fits(prefill, decode, expected):
    assert speed_tier(Speed(prefill, decode), "balanced") == expected


def test_the_prefill_budget_is_what_decides():
    needed = TIER_PROMPT_TOKENS["full"] / PREFILL_BUDGET_SECONDS
    assert speed_tier(Speed(needed + 1, 50), "compact") == "full"
    assert speed_tier(Speed(needed - 20, 50), "compact") == "balanced"


# two machines with the same memory

def test_a_slow_machine_with_lots_of_ram_is_not_given_a_rich_prompt():
    big_but_slow = machine(ram=512, vram=0).tuned(Speed(40, 4))
    assert big_but_slow.tier == "compact" and big_but_slow.source == "measured on this machine"


def test_a_fast_machine_with_little_ram_is_not_held_back_by_the_guess():
    small_but_fast = machine(params=None, ram=8, threads=8, vram=0)
    assert small_but_fast.tuned().tier == "compact", "the guess alone says compact"
    assert small_but_fast.tuned(Speed(3000, 80)).tier == "full"


def test_a_small_model_never_gets_a_prompt_it_cannot_follow_however_fast_the_machine():
    assert machine(params=3).tuned(Speed(9000, 200)).tier == "compact"
    assert machine(params=8).tuned(Speed(9000, 200)).tier == "balanced"


def test_the_override_beats_everything():
    fast = machine().tuned(Speed(9000, 200), "compact")
    slow = machine(params=3).tuned(Speed(10, 1), "full")
    assert fast.tier == "compact" and slow.tier == "full" and slow.source == "set in config"
    assert machine().tuned(Speed(10, 1), "nonsense").forced == ""


def test_a_big_memory_pool_earns_a_bigger_window():
    assert machine(ram=32, vram=0).tuned(forced="full").context_tokens == 32_768
    assert machine(ram=64, vram=0).tuned(forced="full").context_tokens == 65_536
    assert machine(ram=512, vram=256).tuned(forced="full").context_tokens == 131_072
    assert machine().tuned(forced="compact").context_tokens == 4096


# measuring

def test_samples_are_smoothed_saved_and_ignored_when_too_small():
    first = local_speed.record("ollama-local", "m", prefill_tokens=2000, prefill_seconds=10,
                               decode_tokens=100, decode_seconds=5)
    assert first == Speed(200, 20)
    second = local_speed.record("ollama-local", "m", prefill_tokens=2000, prefill_seconds=5)
    assert second.prefill_tps == pytest.approx(300) and second.decode_tps == 20
    assert local_speed.load("ollama-local", "m") == second
    # A handful of tokens says nothing about speed.
    assert local_speed.record("ollama-local", "m", prefill_tokens=40, prefill_seconds=0.001) == second
    assert local_speed.load("ollama-local", "other") == Speed()


def test_a_damaged_speed_file_is_ignored(eirene_home):
    (eirene_home / "local-speed.json").write_text("{not json")
    assert local_speed.load("ollama-local", "m") == Speed()
    assert local_speed.record("ollama-local", "m", prefill_tokens=1000, prefill_seconds=2).prefill_tps == 500
    assert json.loads((eirene_home / "local-speed.json").read_text())


def test_ollama_learns_from_its_own_timings_and_says_when_the_tier_moves():
    provider = Ollama(name="ollama-local", base_url="http://localhost:11434")
    provider.profile = machine(params=None, ram=32, threads=8, vram=0).tuned()
    assert provider.profile.tier == "compact"
    provider.observe_speed("m", prefill_tokens=3000, prefill_seconds=3, decode_tokens=200, decode_seconds=5)
    assert provider.profile.tier == "full"
    note = provider.take_profile_note()
    assert "compact -> full" in note and "measured" in note and "local_profile" in note
    assert provider.take_profile_note() == "", "the notice is shown once"
    provider.observe_speed("m", prefill_tokens=3000, prefill_seconds=3)
    assert provider.take_profile_note() == "", "no change, no notice"


def test_llamacpp_reads_the_servers_timings_chunk():
    provider = LlamaCpp(None, "http://localhost:8080/v1", local_tier="")
    provider.profile = machine(params=None).tuned()
    provider.observe_chunk("model", {"choices": [], "timings": {
        "prompt_n": 3000, "prompt_ms": 30000, "predicted_n": 100, "predicted_ms": 50000}})
    assert provider.profile.prefill_tps == pytest.approx(100) and provider.profile.decode_tps == pytest.approx(2)
    assert provider.profile.tier == "compact"
    provider.observe_chunk("model", {"choices": []})   # a chunk without timings changes nothing
    provider.observe_chunk("model", {"timings": {"prompt_n": "x"}})


def test_a_forced_tier_is_never_changed_by_measurement_and_gives_no_notice():
    provider = Ollama(name="ollama-local", base_url="http://localhost:11434", local_tier="full")
    provider.observe_speed("m", prefill_tokens=3000, prefill_seconds=300)
    assert provider.profile.tier == "full" and provider.take_profile_note() == ""


# the setting

def test_local_tier_setting_global_and_per_provider(config):
    assert registry.local_tier("ollama-local", config) == ""
    config.set("local_tier", "balanced")
    assert registry.local_tier("ollama-local", config) == "balanced"
    config.provider_config("llamacpp")["local_tier"] = "full"
    assert registry.local_tier("llamacpp", config) == "full"
    assert registry.local_tier("ollama-local", config) == "balanced"
    config.set("local_tier", "turbo")
    assert registry.local_tier("ollama-local", config) == ""
    assert Config.load().get("local_tier") in ("auto", "turbo", "balanced")


def test_the_providers_are_built_with_the_override(config):
    config.set("local_tier", "compact")
    local = registry.build("ollama-local", config)
    assert local.profile.tier == "compact" and local.profile.forced == "compact"
    server = registry.build("llamacpp", config, base_url="http://localhost:8080/v1")
    assert server.profile.forced == "compact"


async def test_the_configured_limit_is_the_window_ollama_asks_for(monkeypatch):
    provider = Ollama(name="ollama-local", base_url="http://localhost:11434")
    big = machine(ram=64, vram=0)
    monkeypatch.setattr(LocalProfile, "detect", classmethod(lambda cls, model="": big))
    provider.profile = big.tuned(forced="full")

    async def details(model):
        return {"context_length": 262_144, "parameter_size": "30B"}
    monkeypatch.setattr(provider, "_details", details)
    assert await provider.prepare_context("m") == 65_536
    provider.set_context_limits(100_000)
    assert await provider.prepare_context("m") == 100_000
    provider.set_context_limits(1_000_000)
    assert await provider.prepare_context("m") == 262_144, "never above what the model has"


async def test_the_agent_shows_the_tier_change_once(workdir):
    from eirene.providers.base import Done, TextDelta
    from test_agent import Script, build, drive
    from eirene.core.agent import Notice

    script = Script([TextDelta("ok"), Done("stop")], [TextDelta("ok"), Done("stop")])
    notes = ["local model profile: compact -> full (measured on this machine)", ""]
    script.take_profile_note = lambda: notes.pop(0) if notes else ""
    runner = build(workdir, script)
    first = [e.text for e in await drive(runner) if isinstance(e, Notice)]
    second = [e.text for e in await drive(runner, "again") if isinstance(e, Notice)]
    assert any("compact -> full" in text for text in first)
    assert not any("compact -> full" in text for text in second)


def test_ollama_cached_prompt_tokens_do_not_count_as_fast_reading():
    """Checked against a live Ollama: prompt_eval_count includes cached tokens."""
    from eirene.providers.ollama import _evaluated_tokens
    live = {"prompt_eval_count": 19, "prompt_eval_cached_count": 14}
    assert _evaluated_tokens(live) == 5
    assert _evaluated_tokens({"prompt_eval_count": 3000}) == 3000, "older servers send no cached count"
    assert _evaluated_tokens({"prompt_eval_count": 10, "prompt_eval_cached_count": 50}) == 0
    provider = Ollama(name="ollama-local", base_url="http://localhost:11434")
    provider.profile = machine(params=None, ram=32, threads=8, vram=0).tuned()
    chunk = {"prompt_eval_count": 3000, "prompt_eval_cached_count": 2900}
    provider.observe_speed("m", prefill_tokens=_evaluated_tokens(chunk), prefill_seconds=0.001)
    assert provider.profile.prefill_tps == 0, "a cache hit must not look like a fast machine"
