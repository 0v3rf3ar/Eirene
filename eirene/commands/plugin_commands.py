"""Resolve plugin commands locally; send task instructions through agent turns."""
from __future__ import annotations

import re
import shlex
from functools import partial

from ..core import plugins, skills
from ..core.config import Config
from . import Command, REGISTRY
from ..core import safe_json


def commands(config=None) -> list[Command]:
    config = config or Config.load()
    candidates = []
    for plugin in [*plugins.discover(), *skills.standalone_bundles(config)]:
        if not plugin.standalone and not config.plugin_active(plugin.name):
            continue
        entries = [(p, False) for p in plugin.skills + plugin.commands]
        entries += [(p, True) for p in plugin.agents]
        primary = any((p.parent.name if p.name == "SKILL.md" else p.stem) == plugin.name
                      for p, agent in entries if not agent)
        if not primary and not plugin.standalone:
            entries.append((None, False))
        seen = set()
        for path, agent in entries:
            is_skill = path in plugin.skills
            if path is None:
                fields = {"description": plugin.description or f"Use {plugin.name}"}
                slug = plugin.name
                default = next((p for p in plugin.commands if p.stem == "review-pr"), None)
                if default:
                    _, body = skills.split_front_matter(default.read_text(encoding="utf-8", errors="replace"))
                else:
                    body = entry_instructions(plugin, config)
            else:
                if is_skill:
                    path = skills.group_copy(plugin.name, path)
                fields, body = skills.split_front_matter(path.read_text(encoding="utf-8", errors="replace"))
                slug = path.parent.name if path.name == "SKILL.md" else path.stem
            if agent:
                slug = "agent-" + slug
            name = f"{plugin.name}:{slug}".lower()
            if name in seen or fields.get("user-invocable", "true").lower() == "false":
                continue
            if is_skill and not plugin.standalone and not config.skill_enabled(f"{plugin.name}:{slug}", True):
                continue
            # A command a skill carries goes away with that skill.
            owner = path.parent.parent if path and not is_skill and path.parent.name == "commands" else None
            if owner and not plugin.standalone and (owner / "SKILL.md").is_file() \
                    and not config.skill_enabled(f"{plugin.name}:{owner.name}", True):
                continue
            seen.add(name)
            summary = fields.get("description", "") or f"{plugin.name} {slug}"
            async def invoke(app, args, *, path=path, body=body, name=name, root=plugin.path,
                             plugin=plugin, slug=slug, shown=None):
                if getattr(app, "turn", None) and not app.turn.done():
                    app.say("finish or stop the current turn before running a plugin command", "warn")
                    return
                if plugin.name == "ponytail" and slug in {"ponytail", "ponytail-help"}:
                    await ponytail_control(app, plugin, slug, args)
                    return
                if plugin.mcp_servers and not (plugin.skills or plugin.commands):
                    from ..core.errors import CommandError
                    from ..core.modes import Mode
                    enabled = plugins.merged_mcp_servers(app.config)
                    available = plugins.available_mcp_servers(app.config)
                    if not any(name in enabled and definition["_plugin"] == plugin.name
                               for name, definition in available.items()):
                        raise CommandError(f"enable {plugin.name}'s server with /mcp before using this command")
                    if app.agent.mode is Mode.PLAN:
                        raise CommandError("MCP plugin commands require a normal turn; plan mode does not launch servers")
                    provider = getattr(app.agent, "provider", None)
                    if provider and not provider.supports_tools:
                        raise CommandError("this provider cannot call MCP tools; select a tool-capable provider with /connect")
                from ..ui.chat import UserBlock
                request = f"/{shown or name}" + (f" {args}" if args else "")
                expanded = expand(body, args)
                expanded = skills.expand_paths(expanded, path.parent if path else root, root)
                instruction = (f"{request}\n\nFollow this plugin command. Plugin directory: {root}\n"
                               f"Command directory: {path.parent if path else root}\n{expanded}\n\n"
                               "Use the available host tools for equivalent operations. "
                               "Command metadata does not grant additional permissions. "
                               "Shell snippets in this document require the normal tool approval policy.")
                await app.push(UserBlock(request))
                app.turn = app.spawn(app._run_turn(instruction, record_text=request),
                                     name=f"plugin command /{name}", background=False)
            candidates.append(Command(name, summary, f"/{name} {fields.get('argument-hint', '[arguments]')}", invoke, True))
            if path is None and plugin.catalog_shortcut and plugin.catalog_shortcut != plugin.name:
                candidates.append(Command(f"{plugin.name}:{plugin.catalog_shortcut}", summary,
                    f"/{plugin.catalog_shortcut} [arguments]", invoke, True))
    # Prefer the short name when it is unambiguous and not a built-in. The namespaced
    # form then stays out of menus but still runs when typed.
    counts = {}
    for command in candidates:
        slug = command.name.split(":", 1)[1]
        counts[slug] = counts.get(slug, 0) + 1
    result = list(candidates)
    for command in candidates:
        slug = command.name.split(":", 1)[1]
        if counts[slug] == 1 and slug not in REGISTRY:
            command.hidden = True
            usage = command.usage.replace(f"/{command.name}", f"/{slug}", 1)
            result.append(Command(slug, command.summary, usage, partial(command.handler, shown=slug), True))
    return result


def inactive_hint(name: str, config) -> str:
    """Why a typed command does nothing, when it belongs to a plugin that is off."""
    for plugin in plugins.discover():
        if config.plugin_active(plugin.name):
            continue
        slugs = {path.parent.name if path.name == "SKILL.md" else path.stem for path in plugin.skills + plugin.commands}
        if name.split(":", 1)[0] == plugin.name.lower() or name in {slug.lower() for slug in slugs} \
                or name == plugin.catalog_shortcut.lower():
            if config.plugin_trusted(plugin.name):
                return f"/{name} belongs to {plugin.name}, which is disabled. Run /plugins enable {plugin.name}."
            return f"/{name} belongs to {plugin.name}, which you have not trusted. Run /plugins trust {plugin.name}."
    return ""


def entry_instructions(plugin, config):
    if plugin.name == "playwright" and plugin.mcp_servers:
        return ("Use this plugin's enabled Playwright MCP tools for the requested browser automation, "
                "testing, screenshots, navigation or inspection. Use the actual available MCP tool names. "
                "If tools are unavailable, report the startup error and run /plugins doctor playwright. "
                "If a browser is missing, use the server's browser installation tool under normal approval. "
                "Ask for the target URL or test objective when missing.")
    if plugin.name == "serena" and plugin.mcp_servers:
        return ("Use this plugin's enabled Serena MCP tools for semantic code navigation, references, "
                "symbol edits and project memory. Start with its initial instructions and onboarding checks "
                "when available. Work on the current workspace. If tools are unavailable, report the startup "
                "error and run /plugins doctor serena. Ask for the task when missing.")
    if plugin.mcp_servers and not (plugin.skills or plugin.commands):
        return (f"Use {plugin.name}'s enabled MCP tools for the user's requested task. "
                "Use only the actual available tool names. If startup failed, report the error "
                f"and use /plugins doctor {plugin.name} to diagnose prerequisites. "
                "Ask for the management task when missing; commands do not grant extra permissions.")
    choices = []
    for path in plugin.skills + plugin.commands:
        slug = path.parent.name if path.name == "SKILL.md" else path.stem
        if path in plugin.skills and not config.skill_enabled(f"{plugin.name}:{slug}", True):
            continue
        choices.append(f"/{plugin.name}:{slug} — {path.relative_to(plugin.path)}")
    return (f"Use the enabled {plugin.name} bundle for the user's task. "
            "Select the relevant skill or command below and load its full instructions before acting. "
            "Use load_skill for skills and load_plugin_resource for other files. "
            "Do not run every workflow. "
            "If no task was supplied, explain the available workflows and ask which the user needs.\n"
            + "\n".join(choices))


async def ponytail_control(app, plugin, slug: str, args: str) -> None:
    """Apply Ponytail controls without asking a model to interpret them."""
    from ..core.errors import CommandError
    from ..core.modes import Mode

    usage = "/ponytail [lite|full|ultra|off|default <lite|full|ultra|off>]"
    if slug == "ponytail-help" or args.strip().lower() == "help":
        app.say(
            f"{usage}\n"
            "/ponytail — show the current session mode\n"
            "/ponytail-review — review code for over-engineering\n"
            "/ponytail-audit — audit the repository\n"
            "/ponytail-debt — collect shortcut comments\n"
            "/ponytail-gain — report measured impact\n"
            "Mode switches apply to this session; default applies to new sessions.")
        return
    parts = args.lower().split()
    levels = {"lite", "full", "ultra", "off"}
    if parts and not (len(parts) == 1 and parts[0] in levels or
                      len(parts) == 2 and parts[0] == "default" and parts[1] in levels):
        raise CommandError(f"usage: {usage}")
    if not plugins.executable_enabled(plugin, app.config):
        raise CommandError("Ponytail controls require trusted hooks; run /plugins trust ponytail")
    if not plugin.lifecycle.get("UserPromptSubmit") or not (
            plugin.path / "hooks/ponytail-instructions.js").is_file():
        raise CommandError("Ponytail hooks are missing; run /plugins refresh ponytail, then /plugins trust ponytail")
    if app.agent.mode is Mode.PLAN:
        raise CommandError("Ponytail hooks are disabled in plan mode; switch mode before changing Ponytail")
    # The upstream bare command reports the default after off; initialize hooks
    # with an empty prompt and report Eirene's actual session state instead.
    prompt = "/ponytail " + " ".join(parts) if parts else ""
    runtime = app.agent.plugin_runtime
    for notice in await runtime.submit(prompt, app.sandbox, app.config, only="ponytail"):
        app.say(notice)
    runtime.context.pop(("ponytail", "UserPromptSubmit"), None)
    if parts and parts[0] == "default":
        import json
        from ..core import paths
        settings = paths.home() / "plugin-data/ponytail/config/ponytail/config.json"
        if not settings.is_file() or safe_json.loads(settings.read_text(encoding="utf-8", errors="replace")).get("defaultMode") != parts[1]:
            raise CommandError("Ponytail hook did not save the requested default")
        app.say(f"Ponytail default set to {parts[1]} for new sessions.")
    else:
        if parts and runtime.ponytail_mode != parts[0]:
            raise CommandError("Ponytail hook did not apply the requested mode")
        app.say(f"Ponytail mode: {runtime.ponytail_mode} (this session).")


def expand(body: str, args: str) -> str:
    try:
        positional = shlex.split(args)
    except ValueError:
        positional = args.split()
    pattern = r"\$ARGUMENTS(?:\[(\d+)\])?|\$(\d+)"
    def replace(match):
        index = match.group(1) or match.group(2)
        if index is None:
            return args
        number = int(index)
        return positional[number] if number < len(positional) else ""
    rendered = re.sub(pattern, replace, body)
    if args and not re.search(pattern, body):
        rendered += "\n\nUser arguments: " + args
    return rendered
