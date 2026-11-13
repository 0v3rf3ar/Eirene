"""Archive and installer contracts without accessing GitHub or the user's home."""
from __future__ import annotations

import hashlib
import json
import importlib.util
import os
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('package_release', ROOT / 'scripts/package_release.py')
packager = importlib.util.module_from_spec(spec)
spec.loader.exec_module(packager)


def checksum_entry(archive):
    return f'{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n'


def test_ci_archive_can_skip_smoke(tmp_path, monkeypatch):
    dist = tmp_path / 'dist'
    dist.mkdir()
    (dist / 'eirene.exe').write_bytes(b'Windows binary fixture')
    output = tmp_path / 'release'
    monkeypatch.syspath_prepend(str(ROOT / 'scripts'))
    monkeypatch.setattr(packager, 'check_host', lambda target: None)
    def smoke(*args):
        pytest.fail('CI requested packaging without archive smoke checks')
    monkeypatch.setattr(packager, 'smoke_archive', smoke)
    monkeypatch.setattr(sys, 'argv', ['package_release.py', '--target', 'windows-amd64',
                                    '--dist', str(dist), '--output', str(output), '--skip-smoke'])
    packager.main()
    archives = list(output.glob('*.zip'))
    assert len(archives) == 1
    with zipfile.ZipFile(archives[0]) as bundle:
        assert bundle.read('eirene.exe') == b'Windows binary fixture'


@pytest.mark.parametrize('target', packager.TARGETS)
def test_release_archives_preserve_binary_and_license(target, tmp_path):
    binary = tmp_path / 'binary'
    binary.write_bytes(b'release binary\x00\xff')
    archive = packager.package(target, binary, tmp_path / 'release', '0.1.7b1')
    label = {'linux-amd64': 'Linux-amd64', 'linux-arm64': 'Linux-arm64',
             'linux-musl-amd64': 'Linux-musl-amd64', 'linux-musl-arm64': 'Linux-musl-arm64',
             'macos-silicon': 'MacOS-silicon', 'windows-amd64': 'Windows-amd64'}[target]
    extension = 'zip' if target == 'windows-amd64' else 'tar.gz'
    assert archive.name == f'eirene-{label}-0.1.7b1.{extension}'
    if target == 'windows-amd64':
        with zipfile.ZipFile(archive) as bundle:
            assert set(bundle.namelist()) == {'eirene.exe', 'LICENSE', 'NOTICE'}
            assert bundle.read('eirene.exe') == binary.read_bytes()
            assert bundle.getinfo('eirene.exe').compress_type == zipfile.ZIP_DEFLATED
    else:
        with tarfile.open(archive) as bundle:
            assert set(bundle.getnames()) == {'eirene', 'LICENSE', 'NOTICE'}
            assert bundle.getmember('eirene').mode == 0o755
            assert bundle.extractfile('eirene').read() == binary.read_bytes()
    assert list(archive.parent.iterdir()) == [archive]


def test_musl_and_glibc_builds_need_their_own_libc(monkeypatch):
    monkeypatch.setattr(packager.platform, 'system', lambda: 'Linux')
    monkeypatch.setattr(packager.platform, 'machine', lambda: 'x86_64')
    for musl, target, ok in ((True, 'linux-musl-amd64', True), (False, 'linux-musl-amd64', False),
                             (True, 'linux-amd64', False), (False, 'linux-amd64', True)):
        monkeypatch.setattr(packager.Path, 'glob',
                            lambda self, pattern, musl=musl: iter([self] if musl else []))
        if ok:
            packager.check_host(target)
        else:
            with pytest.raises(SystemExit):
                packager.check_host(target)


@pytest.fixture
def installer(tmp_path):
    if os.name == 'nt':
        pytest.skip('Bash installer is exercised on Linux and macOS')
    home = tmp_path / 'home'
    home.mkdir()
    tools = tmp_path / 'tools'
    tools.mkdir()
    fixture = tmp_path / 'fixture'
    fixture.mkdir()
    binary = fixture / 'binary'
    binary.write_text('#!/bin/sh\nprintf "Eirene fixture\\n"\n')
    for target in ('linux-amd64', 'linux-arm64', 'macos-silicon'):
        for version in ('1.2.3', '2.3.4', '0.1.7b1'):
            packager.package(target, binary, fixture, version)
    (fixture / 'SHA256SUMS').write_text(''.join(checksum_entry(p) for p in sorted(fixture.glob('*.tar.gz'))))
    (tools / 'uname').write_text('#!/bin/sh\nif [ "$1" = -s ]; then echo "$TEST_OS"; else echo "$TEST_CPU"; fi\n')
    (tools / 'sysctl').write_text('#!/bin/sh\necho "${TEST_SILICON:-0}"\n')
    (tools / 'curl').write_text(f'#!{sys.executable}\n' + '''import os, sys, shutil, json
from urllib.parse import parse_qs, urlsplit
from pathlib import Path
args = sys.argv[1:]
url = args[-1]
with open(os.environ['TEST_LOG'], 'a') as stream: stream.write(url + '\\n' + ' '.join(args) + '\\n')
if '/releases?per_page=' in url:
    pages = json.loads(os.environ.get('TEST_RELEASE_PAGES', '{}'))
    page = parse_qs(urlsplit(url).query)['page'][0]
    print(pages.get(page, os.environ.get('TEST_RELEASES', '[]')))
elif url.endswith('/releases/latest'):
    print('https://github.com/0v3rf3ar/Eirene/releases/tag/v1.2.3', end='')
elif '--head' in args:
    size = (Path(os.environ['TEST_FIXTURE']) / url.rsplit('/', 1)[-1]).stat().st_size
    print('HTTP/2 302')
    print('location: https://objects.example/x')
    print()
    print('HTTP/2 200')
    print(f'content-length: {size}')
else:
    if os.environ.get('TEST_FAIL_DOWNLOAD'): sys.exit(22)
    destination = args[args.index('--output') + 1]
    shutil.copyfile(Path(os.environ['TEST_FIXTURE']) / url.rsplit('/', 1)[-1], destination)
''')
    for file in tools.iterdir():
        file.chmod(0o755)
    env = {**os.environ, 'HOME': str(home), 'SHELL': '/bin/bash',
           'PATH': str(tools) + os.pathsep + os.environ['PATH'],
           'TEST_OS': 'Linux', 'TEST_CPU': 'x86_64', 'TEST_FIXTURE': str(fixture),
           'TEST_LOG': str(tmp_path / 'requests.log'), 'EIRENE_NO_PATH': '1',
           'EIRENE_VERSION': 'latest', 'EIRENE_INSTALL_DIR': str(home / 'path with spaces')}
    def run(*arguments, **overrides):
        return subprocess.run(['bash', str(ROOT / 'install.sh'), *arguments], env={**env, **overrides},
                              text=True, capture_output=True, timeout=15)
    return run, env, fixture


@pytest.mark.parametrize('system,cpu,target', [('Linux', 'x86_64', 'Linux-amd64'),
    ('Linux', 'aarch64', 'Linux-arm64'), ('Darwin', 'arm64', 'MacOS-silicon')])
def test_installer_detects_host_and_installs_executable(installer, system, cpu, target):
    run, env, _ = installer
    result = run(TEST_OS=system, TEST_CPU=cpu)
    assert result.returncode == 0, result.stderr
    binary = Path(env['EIRENE_INSTALL_DIR']) / 'eirene'
    assert os.access(binary, os.X_OK)
    assert subprocess.check_output([str(binary), '--version'], text=True).strip() == 'Eirene fixture'
    requests = Path(env['TEST_LOG']).read_text()
    assert f'/v1.2.3/eirene-{target}-1.2.3.tar.gz' in requests
    assert '/v1.2.3/SHA256SUMS' in requests
    assert '[ok] SHA-256 verified' in result.stdout


def test_installer_detects_apple_silicon_through_rosetta(installer):
    run, _, _ = installer
    assert run(TEST_OS='Darwin', TEST_CPU='x86_64', TEST_SILICON='1').returncode == 0


@pytest.mark.parametrize('kind', ['archive', 'download'])
def test_installer_failure_preserves_existing_binary(installer, kind):
    run, env, fixture = installer
    assert run().returncode == 0
    binary = Path(env['EIRENE_INSTALL_DIR']) / 'eirene'
    original = binary.read_bytes()
    if kind == 'archive':
        (fixture / 'eirene-Linux-amd64-1.2.3.tar.gz').write_bytes(b'broken archive')
        result = run()
        assert 'checksum mismatch' in result.stderr
    else:
        result = run(TEST_FAIL_DOWNLOAD='1')
    assert result.returncode != 0
    assert binary.read_bytes() == original


@pytest.mark.parametrize('version', ['v2.3.4', 'v0.1.7b1'])
def test_installer_pinned_version_and_path_update_are_repeatable(installer, version):
    run, env, _ = installer
    for _ in range(2):
        result = run(EIRENE_VERSION=version, EIRENE_NO_PATH='0')
        assert result.returncode == 0, result.stderr
    profile = (Path(env['HOME']) / '.bashrc').read_text()
    assert profile.count('# Eirene') == 1
    assert '/releases/latest' not in Path(env['TEST_LOG']).read_text()


@pytest.mark.parametrize('system,cpu', [('Linux', 'riscv64'), ('Darwin', 'x86_64'), ('FreeBSD', 'amd64'), ('MINGW64_NT', 'x86_64')])
def test_unsupported_hosts_fail_before_downloading(installer, system, cpu):
    run, env, _ = installer
    result = run(TEST_OS=system, TEST_CPU=cpu, TEST_SILICON='0')
    assert result.returncode != 0
    assert not Path(env['TEST_LOG']).exists()


@pytest.mark.parametrize('shell,system,expected', [
    ('/bin/bash', 'Linux', ['.bashrc', '.profile']),
    ('/bin/bash', 'Darwin', ['.bashrc', '.bash_profile']),
    ('/bin/zsh', 'Darwin', ['.zshrc', '.zprofile']),
    ('/bin/sh', 'Linux', ['.profile']),
    ('/bin/fish', 'Linux', ['.config/fish/conf.d/eirene.fish']),
])
def test_installer_persists_path_for_the_users_shell(installer, shell, system, expected):
    run, env, _ = installer
    # Already in this process's PATH does not mean future shells have it.
    result = run(SHELL=shell, TEST_OS=system, TEST_CPU='arm64', EIRENE_NO_PATH='0',
                 PATH=env['EIRENE_INSTALL_DIR'] + os.pathsep + env['PATH'],
                 XDG_CONFIG_HOME=str(Path(env['HOME']) / '.config'), ZDOTDIR=env['HOME'])
    assert result.returncode == 0, result.stderr
    for name in expected:
        assert '# Eirene' in (Path(env['HOME']) / name).read_text()
    assert '[ok] PATH set in' in result.stdout
    # This process already had the directory on PATH, so it can run eirene directly.
    assert result.stdout.rstrip().endswith('Run: eirene')


@pytest.mark.parametrize('profile', ['.bash_profile', '.bash_login', '.profile'])
def test_installer_preserves_and_backs_up_existing_login_profile(installer, profile):
    run, env, _ = installer
    path = Path(env['HOME']) / profile
    original = '# user settings\nexport MY_SETTING=kept\n'
    path.write_text(original)
    for _ in range(2):
        result = run(EIRENE_NO_PATH='0')
        assert result.returncode == 0, result.stderr
    assert path.read_text().startswith(original)
    backups = list(path.parent.glob(profile + '.eirene-backup.*'))
    assert len(backups) == 1
    assert backups[0].read_text() == original
    assert path.read_text().count('# Eirene') == 1


def test_installer_quotes_paths_and_sourcing_does_not_duplicate_path(installer):
    run, env, _ = installer
    directory = str(Path(env['HOME']) / "space ' quote $dollar `backtick` \\ backslash")
    result = run(EIRENE_INSTALL_DIR=directory, EIRENE_NO_PATH='0', SHELL='/bin/sh')
    assert result.returncode == 0, result.stderr
    profile = str(Path(env['HOME']) / '.profile')
    sourced = subprocess.run(['sh', '-c', '. "$1"; . "$1"; printf "%s" "$PATH"', 'sh', profile],
                             env=env, capture_output=True, text=True, check=True)
    assert sourced.stdout.split(os.pathsep).count(directory) == 1


def test_installer_respects_zdotdir(installer):
    run, env, _ = installer
    directory = Path(env['HOME']) / 'zsh settings'
    result = run(EIRENE_NO_PATH='0', SHELL='/bin/zsh', ZDOTDIR=str(directory))
    assert result.returncode == 0, result.stderr
    assert (directory / '.zshrc').exists()
    assert (directory / '.zprofile').exists()
    assert not (Path(env['HOME']) / '.zshrc').exists()


def test_profile_failure_keeps_installed_binary_and_prints_recovery(installer):
    run, env, _ = installer
    (Path(env['HOME']) / '.bashrc').mkdir()
    result = run(EIRENE_NO_PATH='0')
    assert result.returncode == 0, result.stderr
    assert 'PATH could not be saved' in result.stderr
    assert (Path(env['EIRENE_INSTALL_DIR']) / 'eirene').exists()
    assert 'Run it with: ' in result.stdout
    assert 'Open a new terminal' not in result.stdout


def test_path_opt_out_does_not_touch_profiles(installer):
    run, env, _ = installer
    result = run()
    assert result.returncode == 0, result.stderr
    assert not (Path(env['HOME']) / '.bashrc').exists()
    assert 'PATH setup skipped' in result.stdout


def test_bad_executable_leaves_previous_installation_intact(installer):
    run, env, fixture = installer
    assert run().returncode == 0
    installed = Path(env['EIRENE_INSTALL_DIR']) / 'eirene'
    original = installed.read_bytes()
    bad = fixture / 'broken'
    bad.write_text('#!/bin/sh\nexit 42\n')
    archive = packager.package('linux-amd64', bad, fixture, '1.2.3')
    (fixture / 'SHA256SUMS').write_text(checksum_entry(archive))
    result = run()
    assert result.returncode != 0
    assert 'could not run' in result.stderr
    assert installed.read_bytes() == original
    assert not list(installed.parent.glob('.eirene.*'))


def test_download_failure_explains_recovery(installer):
    run, _, _ = installer
    result = run(TEST_FAIL_DOWNLOAD='1')
    assert result.returncode != 0
    assert 'downloading' in result.stderr
    assert 'not been replaced' in result.stderr


def test_invalid_path_fails_before_download(installer):
    run, env, _ = installer
    result = run(EIRENE_INSTALL_DIR=env['HOME'] + '/bad:path')
    assert result.returncode != 0
    assert not Path(env['TEST_LOG']).exists()


def test_installer_configures_multiple_detected_shells(installer):
    run, env, _ = installer
    tools = Path(env['PATH'].split(os.pathsep)[0])
    for shell in ('zsh', 'fish', 'ksh', 'csh', 'tcsh', 'pwsh', 'nu'):
        executable = tools / shell
        executable.write_text('#!/bin/sh\nexit 0\n')
        executable.chmod(0o755)
    overrides = dict(EIRENE_NO_PATH='0', SHELL='/bin/bash',
                     ZDOTDIR=env['HOME'], XDG_CONFIG_HOME=str(Path(env['HOME']) / '.config'))
    for _ in range(2):
        result = run(**overrides)
        assert result.returncode == 0, result.stderr
    for name in ('.bashrc', '.profile', '.zshrc', '.zprofile', '.kshrc',
                 '.cshrc', '.tcshrc', '.config/fish/conf.d/eirene.fish',
                 '.config/powershell/profile.ps1', '.config/nushell/env.nu'):
        text = (Path(env['HOME']) / name).read_text()
        assert text.count('# Eirene') == 1, name
        assert env['EIRENE_INSTALL_DIR'] in text, name
    assert '(checked in ~/.bashrc)' in result.stdout


def test_installer_sources_bashrc_with_normal_interactive_guard(installer):
    run, env, _ = installer
    marker = Path(env['HOME']) / 'sourced'
    profile = Path(env['HOME']) / '.bashrc'
    profile.write_text('case $- in *i*) ;; *) return ;; esac\nprintf sourced > "$HOME/sourced"\n')
    result = run(EIRENE_NO_PATH='0')
    assert result.returncode == 0, result.stderr
    assert marker.read_text() == 'sourced'
    assert '(checked in ~/.bashrc)' in result.stdout


@pytest.mark.parametrize('exit_code', [0, 9])
def test_bash_startup_failure_does_not_claim_shell_is_ready(installer, exit_code):
    run, env, _ = installer
    (Path(env['HOME']) / '.bashrc').write_text(f'exit {exit_code}\n')
    result = run(EIRENE_NO_PATH='0')
    assert result.returncode == 0, result.stderr
    assert 'Bash startup verification failed' in result.stderr
    assert 'Open a new terminal' not in result.stdout
    assert 'Run it with: ' in result.stdout
    assert (Path(env['EIRENE_INSTALL_DIR']) / 'eirene').exists()


def test_staged_help_failure_preserves_existing_binary(installer):
    run, env, fixture = installer
    assert run().returncode == 0
    installed = Path(env['EIRENE_INSTALL_DIR']) / 'eirene'
    original = installed.read_bytes()
    bad = fixture / 'broken-help'
    bad.write_text('#!/bin/sh\nif [ "$1" = --help ]; then exit 7; fi\necho version\n')
    archive = packager.package('linux-amd64', bad, fixture, '1.2.3')
    (fixture / 'SHA256SUMS').write_text(checksum_entry(archive))
    result = run()
    assert result.returncode != 0
    assert 'failed --help' in result.stderr
    assert installed.read_bytes() == original


def test_shell_configuration_mode_does_not_download_or_replace_binary(installer):
    run, env, _ = installer
    assert run().returncode == 0
    binary = Path(env['EIRENE_INSTALL_DIR']) / 'eirene'
    original = binary.read_bytes()
    request_log = Path(env['TEST_LOG'])
    original_requests = request_log.read_text()
    result = subprocess.run(['bash', str(ROOT / 'install.sh'), '--configure-shells'],
                            env={**env, 'EIRENE_NO_PATH': '0'}, capture_output=True,
                            text=True, timeout=20)
    assert result.returncode == 0, result.stderr
    assert binary.read_bytes() == original
    assert request_log.read_text() == original_requests
    assert (Path(env['HOME']) / '.bashrc').exists()


def test_redirected_installer_has_readable_steps_and_no_escape_codes(installer):
    run, _, _ = installer
    result = run(NO_COLOR='1')
    assert result.returncode == 0, result.stderr
    assert [line.split(' ', 1)[0] for line in result.stdout.splitlines()[1:5]] == ['[ok]'] * 4
    assert '\x1b' not in result.stdout + result.stderr
    assert '[ok] SHA-256 verified' in result.stdout
    assert '[ok] Installed ' in result.stdout
    assert 'Eirene fixture is installed.' in result.stdout
    assert all(not line.startswith(' ') for line in result.stdout.splitlines())


@pytest.mark.parametrize('system', ['Linux', 'Darwin'])
@pytest.mark.parametrize('job_control', [False, True])
def test_slow_bash_profile_has_portable_deadline_and_stops_children(installer, system, job_control):
    import time

    run, env, _ = installer
    profile = Path(env['HOME']) / '.bashrc'
    profile.write_text(('set -m\n' if job_control else '') +
                       'sh -c \'trap "" TERM; echo $$ > "$HOME/profile-child.pid"; sleep 30\'\n')
    # The portable watchdog must work even with no usable timeout utility.
    tools = Path(env['PATH'].split(os.pathsep)[0])
    timeout = tools / 'timeout'
    timeout.write_text('#!/bin/sh\nexit 99\n')
    timeout.chmod(0o755)
    started = time.monotonic()
    result = run(EIRENE_NO_PATH='0', TEST_OS=system, TEST_CPU='arm64')
    assert time.monotonic() - started < 8
    assert result.returncode == 0, result.stderr
    assert 'Bash startup exceeded 4 seconds' in result.stderr
    assert 'Run it with: ' in result.stdout
    assert 'Open a new terminal' not in result.stdout
    pid = (Path(env['HOME']) / 'profile-child.pid').read_text().strip()
    state = subprocess.run(['ps', '-o', 'stat=', '-p', pid], capture_output=True, text=True)
    assert not state.stdout.strip() or state.stdout.strip().startswith('Z')


def test_watchdog_finishes_cleanup_when_profile_shell_exits_on_term(installer, tmp_path):
    import signal
    import time

    run, env, _ = installer
    home = Path(env['HOME'])
    (home / '.bashrc').write_text(
        'sh -c \'trap "" TERM; echo $$ > "$HOME/profile-child.pid"; '
        'echo $PPID > "$HOME/profile-parent.pid"; sleep 30\'\n')
    # Reproduce macOS's early shell exit even when this test runs on Linux.
    # The watchdog's group TERM still reaches the resistant child, but the
    # group leader is forced to exit before the delayed group KILL.
    environment = tmp_path / 'early-exit.bash'
    environment.write_text('''
kill() {
    builtin kill "$@"
    status=$?
    if [[ "$1" == -TERM && -f "$HOME/profile-parent.pid" ]]; then
        parent=$(cat "$HOME/profile-parent.pid")
        if [[ "${3:-}" == "-$parent" ]]; then
            builtin kill -KILL "$parent" 2>/dev/null
        fi
    fi
    return "$status"
}
''')
    try:
        started = time.monotonic()
        result = run(EIRENE_NO_PATH='0', BASH_ENV=str(environment))
        assert time.monotonic() - started < 8
        assert result.returncode == 0, result.stderr
        assert 'Bash startup exceeded 4 seconds' in result.stderr
        pid = (home / 'profile-child.pid').read_text().strip()
        state = subprocess.run(['ps', '-o', 'stat=', '-p', pid], capture_output=True, text=True)
        assert not state.stdout.strip() or state.stdout.strip().startswith('Z')
    finally:
        parent_file = home / 'profile-parent.pid'
        if parent_file.exists():
            try:
                os.killpg(int(parent_file.read_text().strip()), signal.SIGKILL)
            except ProcessLookupError:
                pass


def test_installer_runs_only_three_executable_checks(installer):
    run, env, fixture = installer
    binary = fixture / 'counted'
    binary.write_text('#!/bin/sh\nprintf "%s\\n" "$1" >> "$HOME/binary-checks"\necho fixture\n')
    archive = packager.package('linux-amd64', binary, fixture, '1.2.3')
    (fixture / 'SHA256SUMS').write_text(checksum_entry(archive))
    result = run(EIRENE_NO_PATH='0')
    assert result.returncode == 0, result.stderr
    assert (Path(env['HOME']) / 'binary-checks').read_text().splitlines() == [
        '--version', '--help', '--version']


def test_terminal_installer_displays_portrait_and_requests_live_progress(installer):
    if os.name == 'nt':
        pytest.skip('POSIX terminal test')
    import errno
    import pty
    import select
    import time

    _, env, _ = installer
    master, slave = pty.openpty()
    process = subprocess.Popen(['bash', str(ROOT / 'install.sh')],
                               env={**env, 'TERM': 'xterm-256color', 'COLUMNS': '80'},
                               stdin=subprocess.DEVNULL, stdout=slave, stderr=slave)
    os.close(slave)
    output = bytearray()
    deadline = time.monotonic() + 20
    try:
        while time.monotonic() < deadline:
            ready, _, _ = select.select([master], [], [], 0.1)
            if not ready:
                continue
            try:
                chunk = os.read(master, 65536)
            except OSError as exc:
                if exc.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            output.extend(chunk)
        assert process.wait(timeout=2) == 0, output.decode()
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        os.close(master)
    import re
    text = re.sub(r'\x1b\[[0-9;]*m', '', output.decode())
    assert '⠻⣷' in text
    assert 'E I R E N E' in text
    assert '✓ SHA-256 verified' in text and 'is installed.' in text
    # The bar is drawn from the size the server reports, not curl's own meter.
    assert '--head' in Path(env['TEST_LOG']).read_text()
    assert '--progress-bar' not in Path(env['TEST_LOG']).read_text()
    assert '\x1b[?25h' in output.decode()


@pytest.mark.parametrize('arguments,version', [(['edge'], 'latest'), (['--edge'], 'v1.2.3'), ([], 'edge')])
def test_edge_installs_newest_published_prerelease(installer, arguments, version):
    run, env, _ = installer
    releases = [
        dict(tag_name='v2.3.4', prerelease=False, draft=False, published_at='2026-10-17T00:00:00Z'),
        dict(tag_name='v99b1', prerelease=True, draft=True, published_at='2026-10-18T00:00:00Z'),
        dict(tag_name='v1.0b1', prerelease=True, draft=False, published_at='2026-10-14T00:00:00Z',
             assets=[dict(name='nested {asset}', published_at='2026-10-19T00:00:00Z')]),
        dict(tag_name='v0.1.7b1', prerelease=True, draft=False, published_at='2026-10-16T00:00:00Z',
             body='A quote " and a brace } should not affect parsing.'),
    ]
    result = run(*arguments, EIRENE_VERSION=version, TEST_RELEASES=json.dumps(releases))
    assert result.returncode == 0, result.stderr
    requests = Path(env['TEST_LOG']).read_text()
    assert '/v0.1.7b1/eirene-Linux-amd64-0.1.7b1.tar.gz' in requests
    assert '--connect-timeout 30 --max-time 600' in requests
    assert '/releases/latest' not in requests


def test_edge_without_prereleases_preserves_existing_install(installer):
    run, env, _ = installer
    assert run().returncode == 0
    binary = Path(env['EIRENE_INSTALL_DIR']) / 'eirene'
    original = binary.read_bytes()
    result = run('edge', TEST_RELEASES='[]')
    assert result.returncode != 0
    assert 'no published unstable release' in result.stderr
    assert binary.read_bytes() == original


def test_installer_rejects_unknown_arguments(installer):
    result = installer[0]('--typo')
    assert result.returncode != 0
    assert 'unknown argument' in result.stderr


def test_edge_checks_later_release_pages(installer):
    run, env, _ = installer
    first_page = [dict(tag_name=f'v1.0.{i}', prerelease=False, draft=False) for i in range(100)]
    second_page = [dict(tag_name='v0.1.7b1', prerelease=True, draft=False,
                        published_at='2026-10-16T00:00:00Z')]
    pages = {'1': json.dumps(first_page, indent=2), '2': json.dumps(second_page, indent=2)}
    result = run('edge', TEST_RELEASE_PAGES=json.dumps(pages))
    assert result.returncode == 0, result.stderr
    requests = Path(env['TEST_LOG']).read_text()
    assert 'per_page=100&page=2' in requests
    assert '/v0.1.7b1/eirene-Linux-amd64-0.1.7b1.tar.gz' in requests
