"""Persistent config at ~/.local/share/eirene/config.json.

On disk the file is grouped into sections you can find things in (connection, agent,
context, interface, extensions, system). In memory every setting is one flat key, so the
rest of Eirene reads ``config.get("max_steps")``-style names that never change. Both the
old flat file and the sectioned one load, and a save always writes the sectioned layout.
"""

from __future__ import annotations

import json
import os
import shutil
import tempfile
from pathlib import Path
from typing import Any

from .errors import ConfigError
from . import paths, safe_json

CONFIG_VERSION = 6

DEFAULTS: dict[str, Any] = {
    "version": CONFIG_VERSION,
    "provider": None,
    "model": None,
    "mode": "manual",
    "theme": "default",
    "seasonal_effects": True,
    "providers": {},
    "trusted_workspaces": [],
    "skills": {},
    "shell_timeout": 120,
    "max_iterations": 0,
    "max_output_bytes": 200_000,
    "max_attachment_bytes": 20_000_000,
    "request_timeout": 300,
    "retry_attempts": 12,
    "notifications": False,
    "max_tokens": 16384,
    "context_warning": 0,
    "log_level": "INFO",
    "log_max_bytes": 2_000_000,
    "log_backups": 3,
    "execution_isolation": "auto",
    "permissions": "sandboxed",
    "prompt_suggest": False,
    "recap": True,
    "fast_mode": False,
    "isolate_network": True,
    "plugins": {},
    "hooks": {},
    "mcp_servers": {},
    "mcp_enabled": {},
    "auto_compact": True,
    # Local models (Ollama, llama.cpp): "auto" measures the machine; or compact, balanced, full.
    "local_tier": "auto",
    "model_context_limits": {},
    "model_costs": {},
    "reduce_motion": False,
    "companion": False,
    "accessible_icons": False,
    # auto/eirene: Eirene handles the mouse (also over SSH); terminal: the terminal does.
    "mouse": "auto",
    "credential_store": "file",
    "search_api": {},
    "check_updates": True,
    "editor": "",
}

VALID_MODES = {"auto", "manual", "accept", "plan"}
VALID_MOUSE = {"auto", "eirene", "terminal"}
VALID_LOG_LEVELS = {"DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"}
INTEGER_LIMITS = {
    "shell_timeout": (1, 86_400),
    "max_iterations": (0, 10_000),
    "max_output_bytes": (1_024, 100_000_000),
    "max_attachment_bytes": (1, 1_000_000_000),
    "request_timeout": (1, 86_400),
    "retry_attempts": (1, 100),
    "max_tokens": (512, 393_216),
    "context_warning": (0, 10_000_000),
    "log_max_bytes": (10_000, 100_000_000),
    "log_backups": (0, 20),
}


# The file's layout: section -> (name in the file, name inside Eirene). Order is the order
# a reader sees. A few names are clearer on disk than they were as flat keys.
LAYOUT: dict[str, list[tuple[str, str]]] = {
    "connection": [
        ("provider", "provider"), ("model", "model"), ("providers", "providers"),
        ("request_timeout", "request_timeout"), ("retry_attempts", "retry_attempts"),
        ("credential_store", "credential_store"),
    ],
    "agent": [
        ("mode", "mode"), ("max_steps", "max_iterations"), ("reply_tokens", "max_tokens"),
        ("command_timeout", "shell_timeout"), ("max_output_bytes", "max_output_bytes"),
        ("max_attachment_bytes", "max_attachment_bytes"), ("fast_mode", "fast_mode"),
        ("isolate_network", "isolate_network"), ("trusted_workspaces", "trusted_workspaces"),
    ],
    "context": [
        ("auto_compact", "auto_compact"), ("compact_at", "context_warning"),
        ("window_limits", "model_context_limits"), ("local_profile", "local_tier"),
        ("costs", "model_costs"),
    ],
    "interface": [
        ("theme", "theme"), ("seasonal_effects", "seasonal_effects"),
        ("reduce_motion", "reduce_motion"), ("accessible_icons", "accessible_icons"),
        ("mouse", "mouse"), ("companion", "companion"), ("notifications", "notifications"),
        ("prompt_suggest", "prompt_suggest"), ("recap", "recap"), ("editor", "editor"),
    ],
    "extensions": [
        ("skills", "skills"), ("plugins", "plugins"), ("plugin_trust", "plugin_trust"),
        ("hooks", "hooks"), ("mcp_servers", "mcp_servers"), ("mcp_enabled", "mcp_enabled"),
        ("search_api", "search_api"),
    ],
    "system": [
        ("check_updates", "check_updates"), ("log_level", "log_level"),
        ("log_max_bytes", "log_max_bytes"), ("log_backups", "log_backups"),
    ],
}
# Settings that are decided at start-up and never read back from the file.
NOT_SAVED = {"permissions", "execution_isolation", "container_image"}
# Connections that no longer exist; their saved entries are dropped rather than carried along.
RETIRED_PROVIDERS = {"claude-code", "chatgpt-subscription"}
_RENAMES = {disk: inner for items in LAYOUT.values() for disk, inner in items if disk != inner}
_INNER_TO_DISK = {inner: (section, disk) for section, items in LAYOUT.items() for disk, inner in items}


def flatten(raw: dict[str, Any]) -> tuple[dict[str, Any], dict[str, str]]:
    """Read either layout into flat settings. Also returns which section each unknown key sat in."""
    flat: dict[str, Any] = {}
    origins: dict[str, str] = {}
    for section, body in raw.items():
        if section in LAYOUT and isinstance(body, dict):
            for name, value in body.items():
                inner = _RENAMES.get(name, name)
                flat[inner] = value
                if inner not in _INNER_TO_DISK:
                    origins[inner] = section
    # A setting written outside its section is a hand edit (Eirene never saves one there),
    # so it wins over the section's value and moves into place at the next save.
    for key, value in raw.items():
        if key not in LAYOUT:
            flat[_RENAMES.get(key, key)] = value
    return flat, origins


def _saved_providers(providers: Any) -> Any:
    """Connections worth keeping: not empty placeholders, not ones that no longer exist."""
    if not isinstance(providers, dict):
        return providers
    return {name: entry for name, entry in providers.items()
            if name not in RETIRED_PROVIDERS and not (isinstance(entry, dict) and not entry)}


def nest(flat: dict[str, Any], origins: dict[str, str] | None = None) -> dict[str, Any]:
    """The sectioned layout written to disk."""
    origins = origins or {}
    flat = {**flat, "providers": _saved_providers(flat.get("providers"))} if "providers" in flat else flat
    out: dict[str, Any] = {"version": CONFIG_VERSION}
    placed = {"version"} | NOT_SAVED
    for section, items in LAYOUT.items():
        body: dict[str, Any] = {}
        for disk, inner in items:
            if inner in flat:
                body[disk] = flat[inner]
                placed.add(inner)
        for inner, home in origins.items():
            if home == section and inner in flat and inner not in placed:
                body[inner] = flat[inner]
                placed.add(inner)
        out[section] = body
    for key, value in flat.items():
        if key not in placed:
            out[key] = value
    return out


def is_legacy(raw: dict[str, Any]) -> bool:
    """A file from before the sectioned layout: real settings, none of them in a section."""
    if not raw or any(isinstance(raw.get(section), dict) for section in LAYOUT):
        return False
    return any(key != "version" for key in raw)


class Config:
    """Loaded config with atomic saves."""

    def __init__(self, data: dict[str, Any], path: Path, origins: dict[str, str] | None = None):
        self.data = data
        self.path = path
        self._origins = origins or {}
        # Set when this start regrouped an older file, so the interface can say so once.
        self.upgraded_from = ""

    # loading

    @classmethod
    def load(cls, path: Path | None = None) -> "Config":
        path = path or paths.config_file()
        raw = _read(path)
        flat, origins = flatten(raw)
        config = cls(_merge_defaults(flat), path, origins)
        if is_legacy(raw):
            config._upgrade_file(raw)
        return config

    def _upgrade_file(self, raw: dict[str, Any]) -> None:
        """First start after an update: keep the old file beside the new one, then rewrite it sectioned."""
        backup = self.path.with_name(f"{self.path.stem}.pre-v{CONFIG_VERSION}{self.path.suffix}")
        try:
            if not backup.exists():
                shutil.copy2(self.path, backup)
            self.save()
            self.upgraded_from = backup.name
        except OSError:
            pass  # the settings still load; the file is rewritten at the next save

    def reload(self) -> str:
        """Pick up edits made to the file; on bad JSON keep the live settings and say why."""
        try:
            data = safe_json.loads(self.path.read_text(encoding="utf-8") or "{}")
        except OSError as exc:
            return f"cannot read {self.path}: {exc}"
        except RecursionError:
            return f"{self.path} is nested too deeply to read"
        except ValueError as exc:
            return f"{self.path} is not valid JSON ({exc})"
        if not isinstance(data, dict):
            return f"{self.path} must contain a JSON object"
        permissions = self.data.get("permissions")
        flat, self._origins = flatten(data)
        self.data = _merge_defaults(flat)
        # Full access is process-local and is never read back from the file.
        if permissions is not None:
            self.data["permissions"] = permissions
        return ""

    def save(self) -> None:
        # Full access is an explicit process-local choice, never a startup default.
        _atomic_write(self.path, nest(self.data, self._origins))

    # generic access

    def get(self, key: str, default: Any = None) -> Any:
        return self.data.get(key, default)

    def set(self, key: str, value: Any) -> None:
        self.data[key] = value

    # provider credentials

    def provider_config(self, name: str) -> dict[str, Any]:
        return self.data.setdefault("providers", {}).setdefault(name, {})

    def model_context_limit(self, provider: str, model: str) -> int:
        """Provider-specific model limits take precedence over shared limits."""
        entry = self.get("providers", {}).get(provider, {})
        entry = entry if isinstance(entry, dict) else {}
        scoped = entry.get("window_limits") or entry.get("model_context_limits") or {}
        shared = self.get("model_context_limits", {})
        for limits in (scoped, shared):
            value = limits.get(model) if isinstance(limits, dict) else None
            if isinstance(value, int) and not isinstance(value, bool) and value > 0:
                return value
        value = entry.get("window") or entry.get("context_limit")
        if isinstance(value, int) and not isinstance(value, bool) and value > 0:
            return value
        return 0

    def set_provider(self, name: str, *, api_key: str | None = None,
                     base_url: str | None = None, model: str | None = None) -> None:
        entry = self.provider_config(name)
        if api_key is not None:
            if self.get("credential_store") == "keyring" and api_key:
                from . import credentials
                credentials.set(name, api_key)
                entry.pop("api_key", None)
                entry["api_key_ref"] = "keyring"
            else:
                entry["api_key"] = api_key
                entry.pop("api_key_ref", None)
        if base_url is not None:
            entry["base_url"] = base_url
        if model is not None:
            entry["model"] = model

    def forget_provider(self, name: str) -> bool:
        entry = self.data.get("providers", {}).pop(name, None)
        if isinstance(entry, dict) and entry.get("api_key_ref") == "keyring":
            from . import credentials
            credentials.delete(name)
        return entry is not None

    def api_key(self, name: str) -> str | None:
        env = os.environ.get(f"EIRENE_{name.upper()}_API_KEY")
        if env:
            return env
        entry = self.provider_config(name)
        if entry.get("api_key_ref") == "keyring":
            from . import credentials
            return credentials.get(name)
        key = entry.get("api_key")
        return key or None

    def base_url(self, name: str) -> str | None:
        return self.provider_config(name).get("base_url") or None

    def configured_providers(self) -> list[str]:
        return sorted(self.data.get("providers", {}))

    def search_api_key(self) -> str | None:
        entry = self.get("search_api", {})
        if not isinstance(entry, dict) or entry.get("provider") != "tavily":
            return None
        if entry.get("api_key_ref") == "keyring":
            from . import credentials
            return credentials.get("search:tavily")
        key = entry.get("api_key")
        return key if isinstance(key, str) and key else None

    def set_search_api(self, key: str) -> None:
        entry = {"provider": "tavily"}
        if self.get("credential_store") == "keyring":
            from . import credentials
            credentials.set("search:tavily", key)
            entry["api_key_ref"] = "keyring"
        else:
            entry["api_key"] = key
        self.set("search_api", entry)

    def forget_search_api(self) -> None:
        entry = self.get("search_api", {})
        if isinstance(entry, dict) and entry.get("api_key_ref") == "keyring":
            from . import credentials
            credentials.delete("search:tavily")
        self.set("search_api", {})

    # active selection

    @property
    def provider(self) -> str | None:
        return self.data.get("provider")

    @provider.setter
    def provider(self, name: str | None) -> None:
        self.data["provider"] = name

    @property
    def model(self) -> str | None:
        return self.data.get("model")

    @model.setter
    def model(self, name: str | None) -> None:
        self.data["model"] = name

    @property
    def mode(self) -> str:
        return self.data.get("mode", "manual")

    @mode.setter
    def mode(self, value: str) -> None:
        self.data["mode"] = value

    # skills

    def skill_enabled(self, name: str, default: bool = True) -> bool:
        return bool(self.data.setdefault("skills", {}).get(name, default))

    def set_skill(self, name: str, enabled: bool) -> None:
        self.data.setdefault("skills", {})[name] = bool(enabled)

    def plugin_enabled(self, name: str, default: bool = True) -> bool:
        return bool(self.data.setdefault("plugins", {}).get(name, default))

    def plugin_trusted(self, name: str) -> bool:
        return self.data.setdefault("plugin_trust", {}).get(name) is True

    def plugin_active(self, name: str) -> bool:
        """Trust is for a whole plugin: nothing of it works without it."""
        return self.plugin_trusted(name) and self.plugin_enabled(name)

    def set_plugin(self, name: str, enabled: bool) -> None:
        self.data.setdefault("plugins", {})[name] = bool(enabled)


def _read(path: Path) -> dict[str, Any]:
    if not path.exists():
        return {}
    try:
        raw = path.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        # Not UTF-8 (a damaged or wrongly saved file): keep a copy, then read what can be read.
        _quarantine(path)
        try:
            raw = path.read_bytes().decode("utf-8", errors="replace")
        except OSError as exc:
            raise ConfigError(f"cannot read config: {exc}") from exc
    except OSError as exc:
        raise ConfigError(f"cannot read config: {exc}") from exc
    if not raw.strip():
        return {}
    try:
        data = safe_json.loads(raw)
    except (json.JSONDecodeError, ValueError):
        _quarantine(path)
        return {}
    if not isinstance(data, dict):
        _quarantine(path)
        return {}
    return data


def _quarantine(path: Path) -> None:
    """Move unreadable config aside."""
    try:
        shutil.copy2(path, path.with_suffix(".json.bak"))
    except OSError:
        pass


def _merge_defaults(data: dict[str, Any]) -> dict[str, Any]:
    data = _migrate(data)
    merged = json.loads(json.dumps(DEFAULTS))
    for key, value in data.items():
        merged[key] = value
    _coerce(merged)
    merged["version"] = CONFIG_VERSION
    if not isinstance(merged.get("providers"), dict):
        merged["providers"] = {}
    if not isinstance(merged.get("skills"), dict):
        merged["skills"] = {}
    for key in ("plugins", "hooks", "mcp_servers", "mcp_enabled", "model_context_limits", "model_costs", "search_api"):
        if not isinstance(merged.get(key), dict):
            merged[key] = {}
    merged["auto_compact"] = bool(merged.get("auto_compact", False))
    merged["reduce_motion"] = bool(merged.get("reduce_motion", False))
    merged["recap"] = bool(merged.get("recap", True))
    merged["fast_mode"] = bool(merged.get("fast_mode", False))
    merged["companion"] = bool(merged.get("companion", False))
    merged["accessible_icons"] = bool(merged.get("accessible_icons", False))
    if merged.get("mouse") not in VALID_MOUSE:
        merged["mouse"] = "auto"
    merged["seasonal_effects"] = bool(merged.get("seasonal_effects", True))
    if merged.get("mode") == "tools":
        merged["mode"] = "accept"  # Its name before it was shortened.
    if merged.get("mode") not in VALID_MODES:
        merged["mode"] = "manual"
    level = str(merged.get("log_level", "INFO")).upper()
    merged["log_level"] = level if level in VALID_LOG_LEVELS else "INFO"
    merged["execution_isolation"] = "auto"
    merged["permissions"] = "sandboxed"
    merged.pop("container_image", None)
    store = str(merged.get("credential_store", "file")).lower()
    merged["credential_store"] = store if store in {"file", "keyring"} else "file"
    merged["isolate_network"] = bool(merged.get("isolate_network", False))
    for key, (minimum, maximum) in INTEGER_LIMITS.items():
        fallback = int(DEFAULTS[key])
        try:
            value = int(merged.get(key, fallback))
        except (TypeError, ValueError):
            value = fallback
        merged[key] = max(minimum, min(value, maximum))
    return merged


def _coerce(merged: dict[str, Any]) -> None:
    """A setting of the wrong type is a damaged or hand-edited file: use the default for it.

    Everything below the loader may then rely on the types in DEFAULTS.
    """
    for key, default in DEFAULTS.items():
        value = merged.get(key, default)
        if default is None:
            fine = value is None or isinstance(value, str)
        elif isinstance(default, bool):
            if isinstance(value, (int, float)) and not isinstance(value, bool) and value == value:
                merged[key] = value = bool(value)             # 0 and 1 have always meant off and on
            fine = isinstance(value, bool)
        elif isinstance(default, int):
            if isinstance(value, float) and value == value and abs(value) < 1e15 and value == int(value):
                value, merged[key] = int(value), int(value)
            fine = isinstance(value, int) and not isinstance(value, bool)
        else:
            fine = isinstance(value, type(default))
        if not fine:
            merged[key] = json.loads(json.dumps(default))
    for key in ("plugin_trust",):
        if not isinstance(merged.get(key), dict):
            merged[key] = {}
    # Collections of records: keep the well-formed entries, drop the rest.
    for key in ("providers", "mcp_servers"):
        merged[key] = {str(name): entry for name, entry in merged[key].items() if isinstance(entry, dict)}
    merged["trusted_workspaces"] = [item for item in merged["trusted_workspaces"] if isinstance(item, str)]


def _migrate(data: dict[str, Any]) -> dict[str, Any]:
    """Return a migrated copy; old config files are never mutated in place."""
    migrated = dict(data)
    try:
        version = int(migrated.get("version", 1))
    except (TypeError, ValueError):
        version = 1
    if version < 2:
        # Version 2 introduced diagnostics/logging settings. Defaults supply
        # their values, so the migration only needs to advance the schema.
        version = 2
    if version < 3:
        # Old releases persisted unsafe defaults even when never selected.
        if migrated.get("execution_isolation", "none") == "none":
            migrated["execution_isolation"] = "auto"
        migrated["isolate_network"] = True
        migrated["auto_compact"] = True
        version = 3
    if version < 4:
        # Replace the old fixed default with model-aware budgeting. Custom
        # thresholds remain intact; users can explicitly restore 60000 in v4.
        if migrated.get("context_warning") == 60000:
            migrated["context_warning"] = 0
        version = 4
    if version < 5:
        # Earlier builds enabled the companion implicitly. Require a fresh opt-in.
        migrated["companion"] = False
        version = 5
    if version < 6:
        # Version 6 is the sectioned layout. Nothing changes in the settings themselves: the
        # file is regrouped when it is saved, and loading reads either form.
        version = 6
    migrated["version"] = min(max(version, 1), CONFIG_VERSION)
    return migrated


def _atomic_write(path: Path, data: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    paths._tighten(path.parent)
    payload = json.dumps(data, indent=2, ensure_ascii=False)
    fd, tmp = tempfile.mkstemp(dir=str(path.parent), prefix=".config-", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        if os.name != "nt":
            os.chmod(tmp, 0o600)
        os.replace(tmp, path)
    except OSError as exc:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise ConfigError(f"cannot write config: {exc}") from exc
