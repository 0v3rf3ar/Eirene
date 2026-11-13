"""Terminal-safe text shared by tool output and display paths."""
from __future__ import annotations

import re
import unicodedata

_SEQUENCES = re.compile(
    r"(?:\x1b\]|\x9d)[^\x07\x1b]*(?:\x07|\x1b\\|$)"
    r"|\x1b[PX^_].*?(?:\x1b\\|$)"
    r"|(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]"
    r"|\x1b[@-_]", re.DOTALL)


_TEXT_ICONS = {
    "⏸": "Ⅱ", "⏹": "■", "⚡": "↯", "⚠": "!", "⚙": "⌘",
    "☑": "≡", "☷": "≡", "↗": "→", "🌐": "ᯤ",
}


def terminal_icon(glyph: str) -> str:
    """Use ordinary text glyphs, without depending on terminal emoji fonts."""
    glyph = glyph.replace("\ufe0e", "").replace("\ufe0f", "")
    return "".join(_TEXT_ICONS.get(char, char) for char in glyph)


_SURROGATES = re.compile("[\ud800-\udfff]")


def scrub(text):
    """Replace lone surrogates, which cannot be written as UTF-8 or sent in a request.

    They come from a model's invalid JSON escapes and from file names that are not valid
    UTF-8 (Python decodes those bytes to surrogates). Other values pass through.
    """
    return _SURROGATES.sub("\ufffd", text) if isinstance(text, str) else text


def scrub_deep(value):
    """scrub() for every string inside nested lists and dicts, keys included."""
    if isinstance(value, str):
        return _SURROGATES.sub("\ufffd", value)
    if isinstance(value, dict):
        return {scrub(key): scrub_deep(item) for key, item in value.items()}
    if isinstance(value, list):
        return [scrub_deep(item) for item in value]
    if isinstance(value, tuple):
        return tuple(scrub_deep(item) for item in value)
    return value


def safe_text(text: str, *, tabs: bool = True) -> str:
    """Strip terminal commands, binary controls, surrogates and bidi controls."""
    text = _SEQUENCES.sub("", str(text or ""))
    allowed = "\n\t" if tabs else "\n"
    return "".join(char for char in text if char in allowed or
                   unicodedata.category(char) not in {"Cc", "Cs"} and
                   char not in "\u202a\u202b\u202c\u202d\u202e\u2066\u2067\u2068\u2069")
