"""Per-model operating notes appended to the system prompt.

Models fail in different ways in an agent loop: one stops after announcing a
plan, one malforms tool arguments, one adds work nobody asked for. The base
prompt stays the same for all of them; this adds a short block for the family
the active model belongs to, drawn from each vendor's published prompting
guidance for agentic and tool-calling use.

A family is chosen from the model id first, because gateways and local servers
serve any model, and from the provider only when the id says nothing. The notes
depend only on provider and model, so the system prompt stays stable between
turns and prompt caching keeps working.
"""

from __future__ import annotations

import re

CLAUDE = "claude"
GPT = "gpt"
GEMINI = "gemini"
DEEPSEEK = "deepseek"
KIMI = "kimi"
OPEN = "open"
GENERIC = "generic"

# Providers whose catalog is a single vendor's models.
_PROVIDER_FAMILY = {
    "anthropic": CLAUDE,
    "chatgpt": GPT,
    "chatgpt-plan": GPT,
    "gemini": GEMINI,
    "deepseek": DEEPSEEK,
    "kimi": KIMI,
    # Hosts of open-weight models.
    "ollama": OPEN,
    "ollama-local": OPEN,
    "llamacpp": OPEN,
    "groq": OPEN,
}

_OPEN_MODELS = re.compile(
    r"gpt-oss|llama|qwen|mistral|mixtral|codestral|devstral|glm|minimax|gemma|phi-?\d|"
    r"granite|yi-|command-r|nemotron|olmo|hermes|smollm|starcoder|seed-oss")
_GPT_MODELS = re.compile(r"^(?:gpt-|chatgpt|codex|o\d(?:$|-)|o\d+-)")
_VENDOR_PREFIX = re.compile(r"^(?:[a-z0-9_.-]+/)+")


def _bare(model: str) -> str:
    """The model id without a vendor or routing prefix ("openai/gpt-5")."""
    return _VENDOR_PREFIX.sub("", (model or "").strip().lower())


def family(provider: str, model: str) -> str:
    """Which family of notes fits this provider and model."""
    full = (model or "").strip().lower()
    name = _bare(model)
    if "claude" in name or name.startswith(("opus", "sonnet", "haiku")):
        return CLAUDE
    if "deepseek" in name:
        return DEEPSEEK
    if "kimi" in name or "moonshot" in name:
        return KIMI
    if "gemini" in name:
        return GEMINI
    if "gpt-oss" in full or _OPEN_MODELS.search(name):
        return OPEN
    if _GPT_MODELS.match(name):
        return GPT
    return _PROVIDER_FAMILY.get((provider or "").strip().lower(), GENERIC)


_CLAUDE = """\
- Keep working until everything the user asked for is done and checked. Stop to ask only when you cannot go on without them or before a risky step; never end a turn with a summary that announces a next step you could take now.
- When the requested work is done and verified, stop and report. Do not add features, tests, files, docs or refactors that were not asked for; mention them at the end instead. No speculative abstractions or flexibility nobody requested.
- Never state anything about code you have not opened. Fix root causes; never special-case tests or hard-code expected values.
- Call independent tools together in one turn. Use the exact tool and parameter names from the schema.
- On long work, say in one short sentence what you found and what comes next between tool calls; stay silent on quick work."""

_CLAUDE_SMALL = _CLAUDE + """
- Work in small verifiable steps: reread the exact range before each edit and run the narrowest check after it."""

_GPT = """\
- Persist until the request is fully resolved before yielding. Do not hand back a plan, or a question you can answer by reading; when an assumption is needed, state it in one line and proceed.
- Gather context in one parallel batch, then act as soon as you can name the change. Trace only the symbols you will modify or rely on, and search again only when verification fails or a new unknown appears.
- For multi-step work, give a one-sentence restatement of the goal and a one- or two-sentence plan before the first tool call, then one line every few tool calls. No filler acknowledgements.
- Use Eirene's file, search and edit tools instead of shell equivalents. Use edit_files for a change that spans several places or files. Keep code out of replies; name the paths.
- If project instructions conflict with these notes, follow the project instructions."""

_GPT_REASONING = _GPT + """
- Reason privately; do not narrate step-by-step thinking in the reply."""

_GEMINI = """\
- Treat state-changing actions (edits, commands, processes) with more caution than lookups: confirm the target and scope from evidence first. Lookups may proceed with sensible defaults.
- Retry a transient tool error at most twice. For any other error change the arguments or the approach; never repeat the same call.
- Rely on the repository and tool output, not memory, for anything about this project, and say plainly when information is missing. Use web_search for anything newer than your training data.
- Plan briefly, execute, then validate: run the narrowest real check before reporting.
- Answer directly without narrating tool use. If two attempts at a step fail, stop and report what you tried instead of looping."""

_DISCIPLINE = """\
- Every tool call must be complete, valid JSON that matches the schema: all required parameters, correct types, no extra keys, exact paths. Make one call per need; never re-issue a call that already succeeded.
- Keep going until the task is finished. After exploring or planning, make the next tool call in the same turn instead of ending with a description of what you will do. End a turn without a tool call only when the work is done, blocked, or needs the user.
- Before edit_file or edit_files, read the exact region you will change and copy old_string from it verbatim, indentation included. If a match fails, reread and retry with fresh context; never guess. Use edit_files when one change spans several places or files so it lands as a whole.
- Read each range once and keep what you learned; do not reread unchanged files or paste tool output back into the reply.
- Verify with the project's own test or build command before reporting done, and report only what the output shows."""

_DEEPSEEK = _DISCIPLINE + """
- Your reasoning is private. Keep the visible reply short and factual."""

_NOTES = {
    CLAUDE: _CLAUDE,
    GPT: _GPT,
    GEMINI: _GEMINI,
    DEEPSEEK: _DEEPSEEK,
    KIMI: _DISCIPLINE,
    OPEN: _DISCIPLINE,
}


def notes(provider: str, model: str) -> str:
    """The operating notes for this provider and model, or an empty string."""
    kind = family(provider, model)
    name = _bare(model)
    if kind == CLAUDE and "haiku" in name:
        text = _CLAUDE_SMALL
    elif kind == GPT and re.match(r"^o\d", name):
        text = _GPT_REASONING
    else:
        text = _NOTES.get(kind, "")
    if not text:
        return ""
    return f"Model notes ({kind}):\n{text}"
