"""Private structured runtime logging."""

from __future__ import annotations

import json
import logging
import logging.handlers
import os
import platform
import sys
import time
from pathlib import Path
from typing import Any

from . import paths

LOGGER_NAME = "eirene"
_configured: Path | None = None


class JsonFormatter(logging.Formatter):
    """One compact JSON object per event, suitable for diagnostics."""

    _standard = set(logging.makeLogRecord({}).__dict__) | {"message", "asctime"}

    def format(self, record: logging.LogRecord) -> str:
        body: dict[str, Any] = {
            "ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(record.created)),
            "level": record.levelname,
            "event": record.getMessage(),
            "logger": record.name,
        }
        for key, value in record.__dict__.items():
            if key not in self._standard and not key.startswith("_"):
                try:
                    json.dumps(value)
                    body[key] = value
                except (TypeError, ValueError):
                    body[key] = repr(value)
        if record.exc_info:
            body["exception"] = self.formatException(record.exc_info)
        return json.dumps(body, ensure_ascii=False, separators=(",", ":"))


def configure(config) -> logging.Logger:
    """Configure the application logger once for the active data directory."""
    global _configured
    target = paths.runtime_log()
    logger = logging.getLogger(LOGGER_NAME)
    if _configured == target and logger.handlers:
        return logger
    root = logging.getLogger()
    for stale in list(logger.handlers):
        stale.close()
        logger.removeHandler(stale)
        root.removeHandler(stale)
    handler: logging.Handler
    try:
        paths.ensure_tree()
        handler = logging.handlers.RotatingFileHandler(
            target, maxBytes=_setting(config, "log_max_bytes", 2_000_000),
            backupCount=_setting(config, "log_backups", 3), encoding="utf-8")
    except OSError:
        # A read-only or full disk costs the log, never the session.
        handler = logging.NullHandler()
    if os.name != "nt":
        try:
            target.chmod(0o600)
        except OSError:
            pass
    handler.setFormatter(JsonFormatter())
    logger.addHandler(handler)
    # Libraries log through the root logger. With no handler there, Python prints
    # their warnings to stderr, which is the terminal Eirene is drawing on.
    root.addHandler(handler)
    level = "DEBUG" if os.environ.get("EIRENE_DEBUG") else str(config.get("log_level", "INFO"))
    try:
        logger.setLevel(level.upper())
    except ValueError:
        # An unknown level in the config file must not stop the app from starting.
        logger.setLevel(logging.INFO)
    logger.propagate = False
    _configured = target
    logger.info("runtime.started", extra={"python": platform.python_version(),
                                           "platform": sys.platform})
    return logger


def ignored(where: str) -> None:
    """Record, at debug level, an exception that is deliberately not acted on.

    Call it from inside the except block. Swallowing an error is sometimes right; doing it
    without a trace makes the day it matters impossible to diagnose.
    """
    try:
        logging.getLogger(LOGGER_NAME).debug("ignored: %s", where, exc_info=True)
    except Exception:  # noqa: BLE001, S110 - a note about an ignored error must not raise one
        pass


def get() -> logging.Logger:
    return logging.getLogger(LOGGER_NAME)


def _setting(config, key: str, default: int) -> int:
    try:
        return max(0, int(config.get(key, default)))
    except (TypeError, ValueError):
        return default
