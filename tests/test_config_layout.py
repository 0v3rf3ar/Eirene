"""config.json is grouped into sections, and old flat files are upgraded in place."""

from __future__ import annotations

import json

import pytest

from eirene.core import paths
from eirene.core.config import CONFIG_VERSION, DEFAULTS, LAYOUT, NOT_SAVED, Config, flatten, nest

SECTIONS = ["connection", "agent", "context", "interface", "extensions", "system"]


def on_disk() -> dict:
    return json.loads(paths.config_file().read_text(encoding="utf-8"))


def old_file() -> dict:
    """A realistic file from before the sectioned layout."""
    return {
        "version": 5, "provider": "deepseek", "model": "deepseek-v4-pro", "mode": "auto",
        "theme": "dracula", "providers": {"deepseek": {"api_key": "sk-secret-123", "model": "deepseek-v4-pro"},
                                          "llamacpp": {"base_url": "http://box:8080/v1", "local_tier": "full"}},
        "trusted_workspaces": ["/home/me/project"], "shell_timeout": 300, "max_iterations": 40,
        "max_tokens": 8192, "context_warning": 90_000, "model_context_limits": {"my-model": 64_000},
        "model_costs": {"my-model": {"input_per_million": 1.0}}, "local_tier": "balanced",
        "mcp_servers": {"docs": {"command": ["node", "docs.js"]}}, "mcp_enabled": {"docs": True},
        "plugin_trust": {"demo": True}, "skills": {"x": False}, "hooks": {"before_tool": ["echo hi"]},
        "execution_isolation": "auto", "permissions": "sandboxed", "something_new": {"keep": "me"},
    }


# what is written

def test_a_saved_file_is_grouped_into_sections_and_nothing_else():
    config = Config.load()
    config.save()
    body = on_disk()
    assert list(body) == ["version", *SECTIONS]
    assert body["version"] == CONFIG_VERSION == 6
    for section in SECTIONS:
        assert isinstance(body[section], dict) and body[section], section


def test_every_setting_has_one_place_and_nothing_is_lost_or_duplicated():
    placed = [inner for items in LAYOUT.values() for _, inner in items]
    assert len(placed) == len(set(placed))
    unplaced = set(DEFAULTS) - set(placed) - NOT_SAVED - {"version"}
    assert not unplaced, f"settings with no section: {sorted(unplaced)}"
    disk = [name for items in LAYOUT.values() for name, _ in items]
    assert len(disk) == len(set(disk)), "a name in the file must be unique"


def test_the_file_uses_the_clearer_names_and_inside_eirene_nothing_changes():
    config = Config.load()
    config.set("max_iterations", 12)
    config.set("context_warning", 90_000)
    config.save()
    body = on_disk()
    assert body["agent"]["max_steps"] == 12 and "max_iterations" not in body["agent"]
    assert body["context"]["compact_at"] == 90_000
    assert "context_warning" not in json.dumps(body)
    assert Config.load().get("max_iterations") == 12 and Config.load().get("context_warning") == 90_000


def test_process_only_settings_are_never_written():
    config = Config.load()
    config.set("permissions", "full-access")
    config.save()
    text = paths.config_file().read_text()
    assert "permissions" not in text and "execution_isolation" not in text
    assert Config.load().get("permissions") == "sandboxed"


def test_a_round_trip_changes_nothing():
    config = Config.load()
    config.set("theme", "nord")
    config.save()
    first = paths.config_file().read_text()
    again = Config.load()
    assert again.data == config.data
    again.save()
    assert paths.config_file().read_text() == first


def test_a_new_install_writes_no_file_until_something_is_saved():
    Config.load()
    assert not paths.config_file().exists()


# upgrading an old file

def test_an_old_flat_file_is_rewritten_sectioned_with_everything_kept(eirene_home):
    original = old_file()
    paths.config_file().write_text(json.dumps(original, indent=2))
    config = Config.load()
    body = on_disk()
    assert list(body)[:7] == ["version", *SECTIONS] and body["version"] == 6
    assert body["connection"]["provider"] == "deepseek" and body["connection"]["model"] == "deepseek-v4-pro"
    assert body["connection"]["providers"]["deepseek"]["api_key"] == "sk-secret-123"
    assert body["connection"]["providers"]["llamacpp"]["local_tier"] == "full"
    assert body["agent"]["mode"] == "auto" and body["agent"]["command_timeout"] == 300
    assert body["agent"]["max_steps"] == 40 and body["agent"]["reply_tokens"] == 8192
    assert body["agent"]["trusted_workspaces"] == ["/home/me/project"]
    assert body["context"]["compact_at"] == 90_000 and body["context"]["window_limits"] == {"my-model": 64_000}
    assert body["context"]["local_profile"] == "balanced" and "costs" in body["context"]
    assert body["interface"]["theme"] == "dracula"
    assert body["extensions"]["mcp_servers"]["docs"]["command"] == ["node", "docs.js"]
    assert body["extensions"]["plugin_trust"] == {"demo": True} and body["extensions"]["skills"] == {"x": False}
    assert body["extensions"]["hooks"] == {"before_tool": ["echo hi"]}
    assert body["something_new"] == {"keep": "me"}, "keys Eirene does not know are kept"
    # In memory nothing was renamed.
    assert config.get("shell_timeout") == 300 and config.get("max_iterations") == 40
    assert config.get("model_context_limits") == {"my-model": 64_000}


def test_the_old_file_is_kept_beside_the_new_one(eirene_home):
    original = old_file()
    paths.config_file().write_text(json.dumps(original, indent=2))
    Config.load()
    backup = eirene_home / "config.pre-v6.json"
    assert backup.exists() and json.loads(backup.read_text()) == original


def test_upgrading_happens_once_and_never_overwrites_the_backup(eirene_home):
    paths.config_file().write_text(json.dumps(old_file()))
    Config.load()
    upgraded = paths.config_file().read_text()
    backup = (eirene_home / "config.pre-v6.json").read_text()
    Config.load()
    assert paths.config_file().read_text() == upgraded
    # If a second old-style file ever appears, the first backup is not lost.
    paths.config_file().write_text(json.dumps({"version": 5, "theme": "nord"}))
    Config.load()
    assert (eirene_home / "config.pre-v6.json").read_text() == backup


@pytest.mark.parametrize("version", [1, 2, 3, 4, 5])
def test_every_older_version_still_migrates_its_settings_then_regroups(version):
    paths.config_file().write_text(json.dumps({"version": version, "context_warning": 60000, "theme": "nord"}))
    config = Config.load()
    # The old fixed 60,000 default was retired in version 4; a later file keeps what it says.
    assert config.get("context_warning") == (0 if version < 4 else 60000)
    assert config.get("theme") == "nord"
    assert on_disk()["interface"]["theme"] == "nord" and on_disk()["version"] == 6


def test_a_read_only_folder_does_not_stop_the_old_file_from_loading(eirene_home, monkeypatch):
    paths.config_file().write_text(json.dumps({"version": 5, "theme": "nord"}))
    monkeypatch.setattr(Config, "save", lambda self: (_ for _ in ()).throw(OSError("read-only")))
    assert Config.load().get("theme") == "nord"


# editing by hand

def test_hand_edits_in_either_style_are_understood():
    paths.config_file().write_text(json.dumps({
        "version": 6,
        "agent": {"max_iterations": 7, "command_timeout": 45},     # an old name inside a section
        "context": {"window_limits": {"m": 50_000}},
        "theme": "monokai",                                         # a flat key outside any section
        "max_steps": 9,                                             # a new name outside any section
    }))
    config = Config.load()
    assert config.get("theme") == "monokai"
    assert config.get("max_iterations") == 9, "a key outside its section is the hand edit, so it wins"
    assert config.get("shell_timeout") == 45
    assert config.get("model_context_limits") == {"m": 50_000}
    config.save()
    body = on_disk()
    assert body["interface"]["theme"] == "monokai" and body["agent"]["max_steps"] == 9
    assert "theme" not in {key for key in body if key not in SECTIONS + ["version"]}


def test_unknown_keys_stay_where_they_were_put():
    paths.config_file().write_text(json.dumps({
        "version": 6, "interface": {"theme": "nord", "my_note": "hi"}, "extra": [1, 2]}))
    Config.load().save()
    body = on_disk()
    assert body["interface"]["my_note"] == "hi" and body["extra"] == [1, 2]


def test_a_section_that_is_not_an_object_is_ignored_not_fatal():
    paths.config_file().write_text(json.dumps({"version": 6, "interface": "oops", "agent": {"mode": "plan"}}))
    config = Config.load()
    assert config.get("theme") == "default" and config.get("mode") == "plan"


def test_reload_reads_the_sectioned_file_too():
    config = Config.load()
    config.save()
    body = on_disk()
    body["interface"]["theme"] = "nord"
    paths.config_file().write_text(json.dumps(body))
    assert config.reload() == "" and config.get("theme") == "nord"


def test_flatten_and_nest_are_inverses_for_every_known_setting():
    flat = {inner: object() for items in LAYOUT.values() for _, inner in items}
    back, origins = flatten(nest(flat))
    assert back == flat | {"version": CONFIG_VERSION} and origins == {}


def test_a_connection_can_use_the_new_names_for_its_own_limits():
    config = Config.load()
    config.provider_config("ollama-local").update({"window_limits": {"m": 40_000}, "window": 90_000,
                                                   "local_profile": "balanced"})
    assert config.model_context_limit("ollama-local", "m") == 40_000
    assert config.model_context_limit("ollama-local", "other") == 90_000
    from eirene.providers import registry
    assert registry.local_tier("ollama-local", config) == "balanced"
    old = Config.load()
    old.provider_config("p").update({"model_context_limits": {"m": 30_000}, "context_limit": 60_000})
    assert old.model_context_limit("p", "m") == 30_000 and old.model_context_limit("p", "x") == 60_000


def test_empty_placeholder_connections_and_retired_ones_are_not_saved():
    paths.config_file().write_text(json.dumps({
        "version": 5, "providers": {"anthropic": {}, "kimi": {}, "claude-code": {"model": "sonnet"},
                                    "chatgpt-subscription": {}, "deepseek": {"api_key": "sk-x"}}}))
    Config.load()
    assert on_disk()["connection"]["providers"] == {"deepseek": {"api_key": "sk-x"}}
    config = Config.load()
    config.provider_config("groq")           # reading a connection must not leave a stub behind
    config.save()
    assert "groq" not in on_disk()["connection"]["providers"]
    config.provider_config("groq")["model"] = "openai/gpt-oss-120b"
    config.save()
    assert on_disk()["connection"]["providers"]["groq"] == {"model": "openai/gpt-oss-120b"}


async def test_the_app_says_once_that_the_file_was_regrouped(workdir):
    from test_tui import blocks, start
    from eirene.ui.chat import NoticeBlock
    paths.config_file().write_text(json.dumps({"version": 5, "theme": "default"}))
    app, pilot, context = await start(workdir)
    try:
        await pilot.pause()
        assert app.config.upgraded_from == "config.pre-v6.json"
        assert any("regrouped" in str(block._Static__content) for block in blocks(app, NoticeBlock))
    finally:
        await context.__aexit__(None, None, None)
    fresh = Config.load()
    assert fresh.upgraded_from == "", "a file already regrouped is not announced again"
