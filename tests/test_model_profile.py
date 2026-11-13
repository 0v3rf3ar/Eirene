"""Per-model operating notes."""

from __future__ import annotations

import pytest

from eirene.core import model_profile as mp
from eirene.providers.base import Done, TextDelta
from test_agent import Script, build, drive


@pytest.mark.parametrize("provider,model,expected", [
    ("anthropic", "claude-sonnet-4-5-20250929", mp.CLAUDE),
    ("custom-anthropic", "claude-opus-4-1", mp.CLAUDE),
    ("omniroute", "anthropic/claude-haiku-4-5", mp.CLAUDE),
    ("chatgpt", "gpt-5", mp.GPT),
    ("chatgpt-plan", "gpt-5-codex", mp.GPT),
    ("chatgpt", "o4-mini", mp.GPT),
    ("custom-openai", "openai/gpt-4.1", mp.GPT),
    ("groq", "openai/gpt-oss-120b", mp.OPEN),
    ("ollama", "gpt-oss:20b", mp.OPEN),
    ("gemini", "gemini-2.5-pro", mp.GEMINI),
    ("omniroute", "google/gemini-2.5-flash", mp.GEMINI),
    ("deepseek", "deepseek-v4-pro", mp.DEEPSEEK),
    ("ollama", "deepseek-v3.1:671b", mp.DEEPSEEK),
    ("kimi", "kimi-k2-turbo-preview", mp.KIMI),
    ("ollama", "kimi-k2:1t", mp.KIMI),
    ("ollama-local", "qwen3-coder:30b", mp.OPEN),
    ("llamacpp", "anything.gguf", mp.OPEN),
    ("groq", "llama-3.3-70b-versatile", mp.OPEN),
    ("omniroute", "auto/coding", mp.GENERIC),
    ("custom-openai", "mystery-model", mp.GENERIC),
])
def test_family_prefers_the_model_id_over_the_provider(provider, model, expected):
    assert mp.family(provider, model) == expected


def test_notes_are_short_and_stable_per_family():
    for provider, model in [("anthropic", "claude-sonnet-4-5"), ("chatgpt", "gpt-5"),
                            ("gemini", "gemini-2.5-pro"), ("deepseek", "deepseek-v4-pro"),
                            ("kimi", "kimi-k2"), ("ollama", "qwen3-coder")]:
        text = mp.notes(provider, model)
        assert text.startswith("Model notes (")
        assert len(text) < 2500, "notes cost tokens on every request"
        assert text == mp.notes(provider, model), "must not vary between turns"
    assert mp.notes("custom-openai", "mystery-model") == ""


def test_variants_within_a_family():
    assert "small verifiable steps" in mp.notes("anthropic", "claude-haiku-4-5")
    assert "small verifiable steps" not in mp.notes("anthropic", "claude-opus-4-1")
    assert "Reason privately" in mp.notes("chatgpt", "o3")
    assert "Reason privately" not in mp.notes("chatgpt", "gpt-5")
    assert "reasoning is private" in mp.notes("deepseek", "deepseek-v4-pro")


@pytest.mark.parametrize("provider,model,marker", [
    ("anthropic", "claude-sonnet-4-5", "Keep working until everything"),
    ("deepseek", "deepseek-v4-pro", "complete, valid JSON"),
    ("gemini", "gemini-2.5-pro", "Retry a transient tool error"),
])
async def test_the_active_model_shapes_the_system_prompt(workdir, provider, model, marker):
    script = Script([TextDelta("ok"), Done("stop")])
    runner = build(workdir, script)
    runner.use(script, provider, model)
    await drive(runner)
    assert marker in script.systems[0]
    assert script.systems[0].count("Model notes (") == 1


async def test_an_unknown_model_gets_the_plain_prompt(workdir):
    script = Script([TextDelta("ok"), Done("stop")])
    runner = build(workdir, script)
    await drive(runner)
    assert "Model notes (" not in script.systems[0]


async def test_small_local_profiles_keep_their_short_prompt(workdir):
    from eirene.providers.local_profile import LocalProfile
    script = Script([TextDelta("ok"), Done("stop")])
    script.profile = LocalProfile("compact", 3, 8, 4, 0)
    runner = build(workdir, script)
    runner.use(script, "ollama-local", "qwen3:3b")
    assert runner._model_notes() == ""
    script.profile = LocalProfile("full", 30, 64, 16, 24)
    assert "Model notes (open)" in runner._model_notes()
