"""Portable command and lifecycle behavior, independent of the selected model."""
import json
import subprocess
import asyncio
from types import SimpleNamespace
from pathlib import Path

import pytest

from eirene.commands import commands, dispatch, lookup
from eirene.commands.plugin_commands import expand
from eirene.core import paths, plugins
from eirene.core.agent import Agent, Answer
from eirene.core.config import Config
from eirene.core.plugin_install import install
from eirene.core.plugin_runtime import PluginRuntime, parse_output
from eirene.core.session import Session
from eirene.core.errors import ToolError
from eirene.core.modes import Mode
from eirene.providers.base import Done, TextDelta


def bundle(tmp_path, name="demo"):
    root = tmp_path / name
    (root / '.claude-plugin').mkdir(parents=True)
    (root / '.claude-plugin/plugin.json').write_text(json.dumps({"name": name, "version": "4.0.0"}))
    (root / 'commands').mkdir()
    (root / 'commands/review.md').write_text('---\ndescription: Review carefully\n---\nInspect $ARGUMENTS; first $0.')
    (root / 'hooks').mkdir()
    (root / 'hooks/hooks.json').write_text(json.dumps({"hooks": {
        "SessionStart": [{"matcher": "startup", "hooks": [{"type": "command", "command": 'echo start'}]}],
        "UserPromptSubmit": [{"hooks": [{"type": "command", "command": 'echo prompt'}]}],
        "SubagentStart": [{"hooks": [{"type": "command", "command": 'echo agent'}]}],
    }}))
    (root / '.mcp.json').write_text(json.dumps({"mcpServers": {"docs": {
        "command": "node", "args": ["${CLAUDE_PLUGIN_ROOT}/server.js"]}}}))
    return root


def test_import_commands_hooks_mcp_and_report_limits(tmp_path, config):
    assert install(str(bundle(tmp_path))) == ("demo", 0)
    plugin = plugins.discover()[0]
    assert len(plugin.commands) == 1
    assert set(plugin.lifecycle) == {"SessionStart", "UserPromptSubmit"}
    assert any('SubagentStart' in w for w in plugin.warnings)
    assert plugins.merged_mcp_servers(config) == {}
    config.set('plugin_trust', {'demo': True})
    server = plugins.merged_mcp_servers(config)['demo__docs']
    assert server['command'] == ['node', str(plugin.path / 'server.js')]
    assert server['read_paths'] == [str(plugin.path)]


@pytest.mark.usefixtures("trusted_plugins")
def test_alias_collisions_and_disabled_plugins(tmp_path, config):
    install(str(bundle(tmp_path)))
    assert lookup('review').name == 'review'  # built-in wins
    assert lookup('demo:review').summary == 'Review carefully'
    app = SimpleNamespace(config=config)
    config.set_plugin('demo', False)
    assert lookup('demo:review', app) is None
    assert not any(c.name.startswith('demo:') for c in commands(app))


@pytest.mark.usefixtures("trusted_plugins")
async def test_menus_show_only_the_short_name_when_it_is_unambiguous(tmp_path, config):
    install(str(bundle(tmp_path)))
    app = SimpleNamespace(config=config)
    names = {c.name for c in commands(app)}
    assert 'demo:review' in names  # the built-in /review keeps the namespaced form visible
    short = next(c for c in commands(app) if c.name == 'demo')
    assert short.usage.startswith('/demo ')
    assert 'demo:demo' not in names
    assert lookup('demo:demo', app) is not None  # still runs when typed


def test_expansion_is_literal_and_supports_positional_arguments():
    assert expand('$0 $ARGUMENTS[1] $ARGUMENTS', '"one two" three') == 'one two three "one two" three'
    assert expand('Review this', 'file.py') == 'Review this\n\nUser arguments: file.py'
    assert expand('$ARGUMENTS', '$0 $(touch nope)') == '$0 $(touch nope)'


@pytest.mark.usefixtures("trusted_plugins")
async def test_dispatch_sends_expanded_command_through_normal_turn(tmp_path, config):
    install(str(bundle(tmp_path)))
    received = []
    async def push(block):
        pass
    async def run_turn(text, **kwargs):
        received.append((text, kwargs))
    app = SimpleNamespace(config=config, turn=None, push=push, _run_turn=run_turn, say=lambda *a: None,
                          spawn=lambda coroutine, **kwargs: asyncio.ensure_future(coroutine))
    await dispatch(app, '/demo:review src/main.py')
    await app.turn
    assert 'Inspect src/main.py; first src/main.py.' in received[0][0]
    assert received[0][1]['record_text'] == '/demo:review src/main.py'


@pytest.mark.usefixtures("trusted_plugins")
async def test_short_command_shows_its_short_name_in_the_chat(tmp_path, config):
    install(str(bundle(tmp_path)))
    shown, received = [], []
    async def push(block):
        shown.append(block)
    async def run_turn(text, **kwargs):
        received.append((text, kwargs))
    app = SimpleNamespace(config=config, turn=None, push=push, _run_turn=run_turn, say=lambda *a: None,
                          spawn=lambda coroutine, **kwargs: asyncio.ensure_future(coroutine))
    await dispatch(app, '/demo go')
    await app.turn
    assert received[0][1]['record_text'] == '/demo go'
    assert received[0][0].startswith('/demo go\n')


async def test_lifecycle_trust_plan_start_once_stdin_and_disable(tmp_path, config, box, monkeypatch):
    install(str(bundle(tmp_path)))
    calls = []
    async def run(command, cwd, **kwargs):
        calls.append((command, kwargs))
        payload = json.loads(kwargs['input_text'])
        return SimpleNamespace(ok=True, output=json.dumps({'hookSpecificOutput': {
            'additionalContext': payload['hook_event_name'] + ':' + payload['prompt']}}))
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    runtime = PluginRuntime('session-1')
    await runtime.submit('one', box, config)
    assert not calls
    config.set('plugin_trust', {'demo': True})
    await runtime.submit('plan', box, config, plan=True)
    assert not calls
    await runtime.submit('one', box, config)
    await runtime.submit('two', box, config)
    assert [c[0] for c in calls] == ['echo start', 'echo prompt', 'echo prompt']
    assert calls[0][1]['env']['PLUGIN_DATA'].endswith('demo/session-1')
    assert 'UserPromptSubmit:two' in runtime.block(config)
    config.set_plugin('demo', False)
    assert runtime.block(config) == ''
    await runtime.submit('three', box, config)
    assert len(calls) == 3


async def test_command_body_and_hook_context_reach_provider(tmp_path, config, box, monkeypatch):
    root = bundle(tmp_path)
    (root / '.mcp.json').unlink()
    install(str(root))
    config.set('plugin_trust', {'demo': True})
    async def run(*args, **kwargs):
        return SimpleNamespace(ok=True, output='Keep changes minimal.')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    class Provider:
        supports_tools = True
        async def stream(self, messages, model, **kwargs):
            assert 'Keep changes minimal.' in kwargs['system']
            assert 'Expanded instruction to inspect the diff.' in kwargs['system']
            assert messages[-1]['content'] == '/demo:review'
            yield TextDelta('done')
            yield Done('stop')
    agent = Agent(Session.create(box.root), config, box)
    agent.use(Provider(), 'fake', 'model')
    events = [e async for e in agent.run('Expanded instruction to inspect the diff.', record_text='/demo:review')]
    assert any(isinstance(e, Answer) for e in events)
    await agent.close()


def test_hook_block_and_output_contract():
    assert parse_output('{"hookSpecificOutput":{"additionalContext":"rules"},"systemMessage":"active"}') == ('rules', 'active')
    with pytest.raises(ToolError, match='stop here'):
        parse_output('{"decision":"block","reason":"stop here"}')


def test_malformed_hook_output_is_reported_rather_than_fatal():
    assert parse_output('{"hookSpecificOutput":"nonsense"}') == ('', 'ignored malformed hookSpecificOutput')


def _failing_plugin(tmp_path, config, name='demo'):
    install(str(bundle(tmp_path, name)))
    config.set('plugin_trust', {name: True})


@pytest.mark.parametrize('outcome', [
    SimpleNamespace(ok=False, exit_code=None, output='', summary=lambda: 'timed out after 15s and was killed'),
    SimpleNamespace(ok=False, exit_code=1, output='', summary=lambda: 'exit 1\nEPERM'),
    ToolError('Windows command executable is unavailable: node'),
    PermissionError('Access is denied'),
], ids=['timeout', 'crash', 'cannot-start', 'os-error'])
async def test_a_broken_hook_of_any_plugin_never_stops_the_turn(tmp_path, config, box, monkeypatch, outcome):
    _failing_plugin(tmp_path, config)
    calls = []
    async def run(command, cwd, **kwargs):
        calls.append(command)
        if isinstance(outcome, Exception):
            raise outcome
        return outcome
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    runtime = PluginRuntime('broken')
    notices = await runtime.submit('hello', box, config)
    assert len(notices) == 2 and all('demo:' in n and 'skipped for this session' in n for n in notices)
    # A hook that costs its whole timeout must not cost it again on every prompt.
    assert len(calls) == 2
    assert await runtime.submit('again', box, config) == [] and len(calls) == 2


async def test_a_failed_hook_can_recover_when_asked_for_by_name(tmp_path, config, box, monkeypatch):
    _failing_plugin(tmp_path, config)
    results = [SimpleNamespace(ok=False, exit_code=1, output='', summary=lambda: 'exit 1')] * 2
    async def run(command, cwd, **kwargs):
        return results.pop() if results else SimpleNamespace(ok=True, exit_code=0, output='recovered')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    runtime = PluginRuntime('recovers')
    await runtime.submit('hello', box, config)
    assert runtime.failed
    assert await runtime.submit('retry', box, config, only='demo') == []
    assert not runtime.failed and 'recovered' in runtime.block(config)


@pytest.mark.parametrize('output, match', [('{"decision":"block","reason":"stop here"}', 'stop here'),
                                           ('{"continue":false,"stopReason":"policy"}', 'policy')])
async def test_a_hook_that_decides_to_block_still_blocks(tmp_path, config, box, monkeypatch, output, match):
    _failing_plugin(tmp_path, config)
    async def run(command, cwd, **kwargs):
        return SimpleNamespace(ok=True, exit_code=0, output=output)
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    with pytest.raises(ToolError, match=match):
        await PluginRuntime('blocks').submit('hello', box, config)


async def test_exit_2_blocks_a_prompt_but_not_a_session_start(tmp_path, config, box, monkeypatch):
    _failing_plugin(tmp_path, config)
    async def run(command, cwd, **kwargs):
        return SimpleNamespace(ok=False, exit_code=2, output='', summary=lambda: 'exit 2\nno secrets please')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    runtime = PluginRuntime('exit2')
    with pytest.raises(ToolError, match='(?s)demo blocked this prompt.*no secrets'):
        await runtime.submit('hello', box, config)
    assert ('demo', 'SessionStart') in runtime.failed




async def test_a_failing_ponytail_rule_load_does_not_stop_the_turn(tmp_path, config, box, monkeypatch):
    root = bundle(tmp_path, 'ponytail')
    (root / 'hooks/ponytail-instructions.js').write_text('// fixture')
    install(str(root))
    config.set('plugin_trust', {'ponytail': True})
    rule_loads = []
    async def run(command, cwd, **kwargs):
        if kwargs.get('argv'):
            rule_loads.append(command)
            return SimpleNamespace(ok=False, exit_code=None, output='', summary=lambda: 'timed out')
        (Path(kwargs['env']['PLUGIN_DATA']) / '.ponytail-active').write_text('full')
        return SimpleNamespace(ok=True, exit_code=0, output='')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    runtime = PluginRuntime('rules')
    assert any('rules hook skipped' in n for n in await runtime.submit('hi', box, config))
    assert await runtime.submit('hi', box, config) == [] and len(rule_loads) == 1


@pytest.mark.parametrize('field', ['skills', 'commands', 'hooks', 'mcpServers'])
def test_declared_paths_cannot_escape(tmp_path, field):
    root = bundle(tmp_path)
    (root / '.claude-plugin/plugin.json').write_text(json.dumps({'name': 'demo', field: '../outside'}))
    with pytest.raises(ValueError, match='leaves its directory'):
        install(str(root))
    assert not (paths.plugins_dir() / 'demo').exists()


async def test_ponytail_replaces_startup_rules_on_mode_change(tmp_path, config, box, monkeypatch):
    root = bundle(tmp_path, 'ponytail')
    (root / 'hooks/ponytail-instructions.js').write_text('// fixture: rule generator')
    install(str(root))
    config.set('plugin_trust', {'ponytail': True})
    async def run(command, cwd, **kwargs):
        env = kwargs['env']
        if 'EIRENE_PONYTAIL_MODE' in env:
            return SimpleNamespace(ok=True, output='Rules for ' + env['EIRENE_PONYTAIL_MODE'])
        state = Path(env['PLUGIN_DATA']) / '.ponytail-active'
        payload = json.loads(kwargs['input_text'])
        if payload['hook_event_name'] == 'SessionStart':
            state.write_text('full')
        if payload['prompt'] == '/ponytail ultra':
            state.write_text('ultra')
        elif payload['prompt'] == '/ponytail off':
            state.unlink(missing_ok=True)
        return SimpleNamespace(ok=True, output='startup full rules')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    runtime = PluginRuntime('mode-test')
    await runtime.submit('build', box, config)
    assert runtime.ponytail_mode == 'full'
    await runtime.submit('/ponytail ultra', box, config)
    assert runtime.context['ponytail', 'SessionStart'] == 'Rules for ultra'
    await runtime.submit('/ponytail off', box, config)
    assert 'Rules for' not in runtime.context['ponytail', 'SessionStart']
    assert runtime.ponytail_mode == 'off'


def ponytail_app(tmp_path, config, box):
    root = bundle(tmp_path, 'ponytail')
    for slug in ('ponytail', 'ponytail-help'):
        directory = root / 'skills' / slug
        directory.mkdir(parents=True)
        (directory / 'SKILL.md').write_text('---\ndescription: Ponytail control\n---\nInstructions')
    (root / 'hooks/ponytail-instructions.js').write_text('// fixture')
    install(str(root))
    messages = []
    async def forbidden(*args, **kwargs):
        pytest.fail('local plugin controls must not start an AI turn')
    return SimpleNamespace(config=config, sandbox=box, turn=None,
        agent=SimpleNamespace(mode=Mode.AUTO, plugin_runtime=PluginRuntime('controls')),
        push=forbidden, _run_turn=forbidden, say=lambda *args: messages.append(args)), messages


@pytest.mark.parametrize('command', ['ponytail', 'ponytail:ponytail'])
async def test_ponytail_controls_are_local_and_persist_rules(tmp_path, config, box, monkeypatch, command):
    app, messages = ponytail_app(tmp_path, config, box)
    config.set('plugin_trust', {'ponytail': True})
    calls = []
    async def run(command, cwd, **kwargs):
        env = kwargs['env']
        if 'EIRENE_PONYTAIL_MODE' in env:
            return SimpleNamespace(ok=True, output='Rules for ' + env['EIRENE_PONYTAIL_MODE'])
        payload = json.loads(kwargs['input_text'])
        calls.append(payload)
        state = Path(env['PLUGIN_DATA']) / '.ponytail-active'
        if payload['hook_event_name'] == 'SessionStart':
            state.write_text('full')
        parts = payload['prompt'].split()
        if len(parts) == 3 and parts[1] == 'default':
            settings = Path(env['XDG_CONFIG_HOME']) / 'ponytail/config.json'
            settings.parent.mkdir(exist_ok=True)
            settings.write_text(json.dumps({'defaultMode': parts[2]}))
        elif len(parts) == 2:
            if parts[1] == 'off':
                state.unlink(missing_ok=True)
            else:
                state.write_text(parts[1])
        return SimpleNamespace(ok=True, output='mode confirmation')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    await dispatch(app, f'/{command}\tULTRA')
    assert app.turn is None
    assert app.agent.plugin_runtime.ponytail_mode == 'ultra'
    assert 'Rules for ultra' in app.agent.plugin_runtime.block(config)
    await dispatch(app, f'/{command} default lite')
    assert 'default set to lite' in messages[-1][0]
    assert app.agent.plugin_runtime.ponytail_mode == 'ultra'
    await dispatch(app, f'/{command} off')
    await dispatch(app, f'/{command}')
    assert 'Ponytail mode: off' in messages[-1][0]
    assert 'Rules for' not in app.agent.plugin_runtime.block(config)
    assert ('ponytail', 'UserPromptSubmit') not in app.agent.plugin_runtime.context
    assert sum(c['hook_event_name'] == 'SessionStart' for c in calls) == 1


@pytest.mark.parametrize('args', ['ultra', 'default lite', 'nonsense', 'default review', 'ultra extra'])
async def test_ponytail_control_errors_stay_local(tmp_path, config, box, monkeypatch, args):
    app, messages = ponytail_app(tmp_path, config, box)
    async def forbidden(*args, **kwargs):
        pytest.fail('invalid or untrusted controls must not execute hooks')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', forbidden)
    await dispatch(app, '/ponytail ' + args)
    assert messages[-1][1] == 'warn'
    assert app.turn is None


@pytest.mark.usefixtures("trusted_plugins")
async def test_ponytail_help_and_plan_controls_do_not_call_provider(tmp_path, config, box, monkeypatch):
    app, messages = ponytail_app(tmp_path, config, box)
    async def forbidden(*args, **kwargs):
        pytest.fail('help and plan controls must not execute hooks')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', forbidden)
    await dispatch(app, '/ponytail-help')
    assert '/ponytail-review' in messages[-1][0]
    config.set('plugin_trust', {'ponytail': True})
    app.agent.mode = Mode.PLAN
    await dispatch(app, '/ponytail off')
    assert 'disabled in plan mode' in messages[-1][0]
    config.set_plugin('ponytail', False)
    await dispatch(app, '/ponytail ultra')
    assert '/plugins enable ponytail' in messages[-1][0]


async def test_local_controls_run_only_the_selected_plugin_hooks(tmp_path, config, box, monkeypatch):
    install(str(bundle(tmp_path)))
    ponytail_app(tmp_path, config, box)
    config.set('plugin_trust', {'ponytail': True, 'demo': True})
    called = []
    async def run(command, cwd, **kwargs):
        called.append(kwargs['env']['PLUGIN_ROOT'])
        return SimpleNamespace(ok=True, output='')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    runtime = PluginRuntime('selected')
    runtime.context['demo', 'SessionStart'] = 'Existing demo rules'
    await runtime.submit('/ponytail off', box, config, only='ponytail')
    assert all(path.endswith('/ponytail') for path in called)
    assert runtime.context['demo', 'SessionStart'] == 'Existing demo rules'


async def test_composer_routes_ponytail_control_without_an_ai_turn(tmp_path, config, box, monkeypatch):
    from eirene.app import Eirene
    from eirene.ui.composer import Prompt

    ponytail_app(tmp_path, config, box)
    app = Eirene(box.root)
    app.config.set('plugin_trust', {'ponytail': True})
    async def forbidden(*args, **kwargs):
        pytest.fail('composer started an AI turn for a mode switch')
    async def submit(prompt, sandbox, config, **kwargs):
        assert prompt == '/ponytail ultra'
        assert kwargs == {'only': 'ponytail'}
        app.agent.plugin_runtime.ponytail_mode = 'ultra'
        return []
    monkeypatch.setattr(app, '_run_turn', forbidden)
    monkeypatch.setattr(app.agent.plugin_runtime, 'submit', submit)
    async with app.run_test(size=(100, 32)) as pilot:
        await pilot.pause()
        await app.on_prompt_sent(Prompt.Sent('/ponytail ultra'))
        await app.command
        assert app.turn is None
        assert app.agent.plugin_runtime.ponytail_mode == 'ultra'


async def test_refresh_migrates_legacy_import_without_overwriting_resources(tmp_path, config):
    from eirene.commands.plugins import run
    root = bundle(tmp_path)
    install(str(root))
    installed = paths.plugins_dir() / 'demo'
    (installed / '.eirene-plugin.json').unlink()
    (installed / 'plugin.json').write_text(json.dumps({'version': 1, 'name': 'demo', 'skills': []}))
    config.set('plugin_trust', {'demo': True})
    app = SimpleNamespace(config=config, turn=None, say=lambda *a: None,
                          _save_config=lambda: None,
                          agent=SimpleNamespace(reload_skills=lambda: None))
    await run(app, 'refresh demo')
    plugin = plugins.discover()[0]
    assert len(plugin.commands) == 1
    assert plugin.lifecycle['SessionStart']
    assert not plugins.executable_enabled(plugin, config)
    assert (installed / 'commands/review.md').read_text() == (root / 'commands/review.md').read_text()


def test_root_manifest_is_preserved_for_refresh(tmp_path, config):
    root = tmp_path / 'universal'
    root.mkdir()
    (root / 'custom-hooks.json').write_text(json.dumps({'hooks': {'SessionStart': [
        {'hooks': [{'type': 'command', 'command': 'echo hello'}]}]}}))
    original = json.dumps({'name': 'universal', 'version': '2.1.0', 'hooks': './custom-hooks.json'})
    (root / 'plugin.json').write_text(original)
    install(str(root))
    installed = paths.plugins_dir() / 'universal'
    assert (installed / 'plugin.json').read_text() == original
    from eirene.core.plugin_manifest import normalize
    assert normalize(installed, 'universal')['lifecycle']['SessionStart'][0]['command'] == 'echo hello'


def test_manifest_hooks_may_list_several_files(tmp_path):
    root = tmp_path / 'listed'
    (root / 'hooks').mkdir(parents=True)
    (root / 'hooks/a.json').write_text(json.dumps({'hooks': {'SessionStart': [
        {'hooks': [{'type': 'command', 'command': 'echo start'}]}]}}))
    (root / 'hooks/b.json').write_text(json.dumps({'hooks': {'UserPromptSubmit': [
        {'hooks': [{'type': 'command', 'command': 'echo prompt'}]}]}}))
    (root / 'plugin.json').write_text(json.dumps({'name': 'listed', 'hooks': ['./hooks/a.json', './hooks/b.json']}))
    from eirene.core.plugin_manifest import normalize
    lifecycle = normalize(root, 'listed')['lifecycle']
    assert lifecycle['SessionStart'][0]['command'] == 'echo start'
    assert lifecycle['UserPromptSubmit'][0]['command'] == 'echo prompt'


@pytest.mark.parametrize('manifest', ['.agent-plugin/plugin.json', '.github/plugin/plugin.json', 'plugin.json'])
def test_portable_manifest_and_root_mcp_file(tmp_path, config, manifest):
    root = tmp_path / 'portable'
    path = root / manifest
    path.parent.mkdir(parents=True)
    path.write_text(json.dumps({'name': 'portable', 'version': '1.2.0'}))
    (root / 'mcp.json').write_text(json.dumps({'mcpServers': {
        'browser': {'type': 'stdio', 'command': 'npx', 'args': ['@playwright/mcp@latest']}}}))
    assert install(str(root)) == ('portable', 0)
    plugin = plugins.discover()[0]
    assert plugin.mcp_servers['browser']['command'] == ['npx', '@playwright/mcp@latest']
    assert plugins.merged_mcp_servers(config) == {}
    config.set('plugin_trust', {'portable': True})
    assert 'portable__browser' in plugins.merged_mcp_servers(config)


@pytest.mark.parametrize("system", ["nt", "posix"])
async def test_hooks_use_cmd_on_windows_and_node_runs_without_a_shell(tmp_path, config, box, monkeypatch, system):
    root = bundle(tmp_path, 'ponytail')
    (root / 'hooks/hooks.json').write_text(json.dumps({"hooks": {"SessionStart": [{"hooks": [
        {"type": "command", "command": '"${CLAUDE_PLUGIN_ROOT}/hooks/run-hook.cmd" session-start'}]}]}}))
    (root / 'hooks/ponytail-instructions.js').write_text('// fixture: rule generator')
    install(str(root))
    config.set('plugin_trust', {'ponytail': True})
    calls = []
    async def run(command, cwd, **kwargs):
        calls.append((command, kwargs))
        if kwargs.get('argv'):
            return SimpleNamespace(ok=True, output='Rules for full')
        (Path(kwargs['env']['PLUGIN_DATA']) / '.ponytail-active').write_text('full')
        return SimpleNamespace(ok=True, output='')
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.run', run)
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.IS_WINDOWS', system == "nt")
    await PluginRuntime('windows-hooks').submit('build', box, config)
    (hook, hook_args), (_, rules_args) = calls
    if system == "nt":
        # PowerShell, Windows' default shell, expands neither %VAR% nor a quoted .cmd call.
        assert hook == '"%CLAUDE_PLUGIN_ROOT%/hooks/run-hook.cmd" session-start'
        assert hook_args['shell_name'] == 'cmd'
    else:
        assert hook.startswith('"${CLAUDE_PLUGIN_ROOT}') and hook_args['shell_name'] == 'auto'
    assert rules_args['argv'][1:2] == ['-e'] and 'node' in rules_args['argv'][0]


async def test_windows_sandbox_runs_mcp_in_the_appcontainer_runtime(monkeypatch, box):
    from eirene.core.mcp import MCPManager
    monkeypatch.setattr('eirene.core.mcp.WINDOWS', True)
    calls = []

    async def start(argv, root, cwd, **kwargs):
        calls.append((argv, root, cwd, kwargs))
        raise ToolError("contained start reached")

    monkeypatch.setattr('eirene.tools.windows_runtime.start', start)
    spawned = []

    async def host(*args, **kwargs):
        spawned.append(args)

    monkeypatch.setattr('asyncio.create_subprocess_exec', host)
    manager = MCPManager({"docs": {"command": ["node", "server.js"], "_isolation": "auto",
                                   "read_paths": ["/opt/docs"], "env": {"TOKEN": "x"}}}, box.root)
    try:
        await manager.ensure()
        assert any("contained start reached" in error for error in manager.errors)
        assert not spawned, "sandboxed MCP must never fall back to host execution"
        (argv, root, cwd, kwargs) = calls[0]
        assert argv[-1] == "server.js" and root == box.root
        assert kwargs["streams"] and kwargs["network"] is False
        assert kwargs["read_paths"] == ["/opt/docs"] and kwargs["env"] == {"TOKEN": "x"}
    finally:
        await manager.close()


def test_hooks_can_reach_interpreters_outside_system_folders(tmp_path, monkeypatch):
    from eirene.core.plugin_runtime import interpreter, tool_dirs
    home_node = tmp_path / ".nvm/versions/node/v22/bin"
    home_node.mkdir(parents=True)
    (home_node / "node").write_text("")
    monkeypatch.setattr('eirene.core.plugin_runtime.shell.IS_WINDOWS', False)
    monkeypatch.setattr('eirene.core.plugin_runtime.which',
                        lambda name: str(home_node / name) if name == "node" else
                        ("/usr/bin/" + name if name == "bash" else None))
    assert tool_dirs(interpreter('node -e "require(1)"')) == [str(home_node.resolve())]
    assert tool_dirs(interpreter("bash hooks/start")) == []          # Already visible in the sandbox.
    assert interpreter('"${CLAUDE_PLUGIN_ROOT}/hooks/run-hook.cmd" x') is None  # A bundle path.
    assert interpreter('node "unterminated') is None


def test_hook_interpreters_resolve_through_version_manager_links_and_shims(tmp_path, monkeypatch):
    """fnm puts a symlinked folder on PATH and asdf a shim script; the sandbox sees neither."""
    from eirene.core import plugin_runtime
    real = tmp_path / "fnm/node-versions/v26/installation/bin"
    real.mkdir(parents=True)
    (real / "node").write_text("\x7fELF")
    linked = tmp_path / "fnm_multishells/123"
    linked.parent.mkdir()
    linked.symlink_to(real.parent)
    monkeypatch.setattr(plugin_runtime.shell, "IS_WINDOWS", False)
    monkeypatch.setattr(plugin_runtime, "which", lambda name: str(linked / "bin" / name))
    assert plugin_runtime.interpreter("node -e x") == (real / "node").resolve()

    shims = tmp_path / "asdf/shims"
    shims.mkdir(parents=True)
    (shims / "node").write_text("#!/bin/sh\nexec asdf exec node \"$@\"\n")
    monkeypatch.setattr(plugin_runtime, "which", lambda name: str(shims / name))
    asked = []
    def run(argv, **kwargs):
        asked.append(argv)
        return subprocess.CompletedProcess(argv, 0, str(real / "node"), "")
    monkeypatch.setattr(plugin_runtime.subprocess, "run", run)
    plugin_runtime._interpreters.clear()
    assert plugin_runtime.interpreter("node -e x") == (real / "node").resolve()
    assert plugin_runtime.interpreter("node -e y") == (real / "node").resolve()
    assert len(asked) == 1 and asked[0][1] == "-e", "the shim is asked once for its real binary"
