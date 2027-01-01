#!/usr/bin/env python3
"""Test the Rust sandbox against a local model fixture and the platform sandbox."""

import argparse
import http.server
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time


def oversized_artifact(work: Path) -> None:
    """Make a sparse NTFS fixture. Never fall back to writing a GiB of zeros."""
    import ctypes
    import msvcrt

    if shutil.disk_usage(work).free < 2 * 1024**3:
        raise SystemExit("Skipped large trace: less than 2 GiB free")
    target = work / "target"
    target.mkdir()
    with (target / "large.bin").open("xb") as artifact:
        handle = ctypes.c_void_p(msvcrt.get_osfhandle(artifact.fileno()))
        returned = ctypes.c_ulong()
        # FSCTL_SET_SPARSE on our newly created file only.
        if not ctypes.windll.kernel32.DeviceIoControl(
            handle, 0x900C4, None, 0, None, 0, ctypes.byref(returned), None
        ):
            raise ctypes.WinError()
        artifact.truncate(1024**3 + 1)


def traced_turn(binary, work, env, label, server):
    """Count short-lived descendants between the tool request and result."""
    import ctypes
    from ctypes import wintypes

    class Accounting(ctypes.Structure):
        # JOBOBJECT_BASIC_ACCOUNTING_INFORMATION
        _fields_ = [
            ("times", ctypes.c_int64 * 4),
            ("page_faults", wintypes.DWORD),
            ("total", wintypes.DWORD),
            ("active", wintypes.DWORD),
            ("terminated", wintypes.DWORD),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.restype = wintypes.HANDLE
    job = wintypes.HANDLE(kernel.CreateJobObjectW(None, None))
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())

    def process_count():
        info = Accounting()
        if not kernel.QueryInformationJobObject(job, 1, ctypes.byref(info), ctypes.sizeof(info), None):
            raise ctypes.WinError(ctypes.get_last_error())
        return info.total

    server.ready = threading.Event()
    server.process_count = process_count
    server.samples = []
    try:
        with subprocess.Popen(
            [binary, "--sandbox", "workspace-write", "--json", "-p", label],
            cwd=work, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8",
        ) as process:
            try:
                # Popen retains this Windows handle until the child is reaped.
                if not kernel.AssignProcessToJobObject(job, wintypes.HANDLE(int(process._handle))):
                    raise ctypes.WinError(ctypes.get_last_error())
                server.ready.set()
                stdout, _ = process.communicate(timeout=35)
            except BaseException:
                process.kill()
                process.communicate()
                raise
            if process.returncode:
                raise RuntimeError(f"{label} exited with {process.returncode}")
        before, after = server.samples
        # providers/http.rs starts one curl for the chat request returning
        # the tool result. The first chat's curl is already counted in before.
        return json.loads(stdout), after - before - 1
    finally:
        kernel.CloseHandle(job)


def run(binary: Path, base: Path, trace=False, large=False) -> None:
    windows = os.name == "nt"
    with tempfile.TemporaryDirectory(prefix="eirene-sandbox-", dir=base) as fixture:
        root = Path(fixture).resolve()
        work = root / "work"
        home = root / "data"
        (work / ".git").mkdir(parents=True)
        (work / ".git" / "protected").write_text("metadata")
        home.mkdir()
        nested = "nested directory"
        (work / nested).mkdir()
        (home / "protected").write_text("runtime data")
        outside = root / "outside"
        outside.write_text("outside")
        # Run each case in a fresh headless session. Never print tool output.
        cases = {
            "list-source": ("read", {"path": "."}, False, "sample.txt"),
            "read-source": ("read", {"path": "sample.txt"}, False, "fixture-match"),
            "find-source": ("glob", {"pattern": "*.txt"}, False, "sample.txt"),
            "search-source": ("grep", {"pattern": "fixture-match"}, False, "fixture-match"),
            "edit-source": ("edit", {"path": "sample.txt", "oldString": "fixture-match",
                                     "newString": "updated"}, False, ""),
            "protected-read": ("read", {"path": ".git/protected"}, True, ""),
            "protected-write": ("write", {"path": ".git/protected", "content": "changed"}, True, ""),
            "host-request": ("shell", {
                "command": "Set-Content host-marker unexpected",
                "sandbox_permissions": "require_escalated",
                "justification": "Test unattended rejection",
            }, True, "requires interactive approval"),
        }
        if trace and not windows:
            raise SystemExit("--trace currently requires Windows")
        if large:
            oversized_artifact(work)
            cases["staging-limit"] = ("shell", {
                "command": "Set-Content host-marker unexpected",
            }, True, "snapshot exceeds 1 GiB")
        elif trace:
            cases["child-error"] = ("shell", {
                "command": "Add-Content attempts attempt; [Console]::Error.WriteLine('Permission denied fixture'); exit 7",
            }, True, "Permission denied fixture")
            absolute = str(work / "sample.txt").replace("'", "''")
            cases["snapshot-scope"] = ("shell", {
                "command": (
                    "if ((Get-Content sample.txt) -ne 'updated') { exit 11 }; "
                    "if ([IO.File]::Exists('.git/protected')) { exit 12 }; "
                    f"if ([IO.File]::Exists('{absolute}')) {{ exit 13 }}; "
                    "if (!$env:HOME) { exit 14 }; "
                    "if ($env:HOME -ne $env:USERPROFILE) { exit 15 }; "
                    "if (!$env:TEMP) { exit 16 }; "
                    "if ($env:HOME -ne $env:TEMP -and $env:TEMP -notlike '*\\Packages\\*\\AC\\Temp*') { exit 17 }; "
                    "$root = [IO.Directory]::GetParent($env:EIRENE_SANDBOX_CWD).Parent.FullName; "
                    "if ($env:HOME -ne [IO.Path]::Combine($root, 'home')) { exit 18 }; "
                    "if ([IO.Directory]::GetFileSystemEntries($env:HOME).Length) { 'home-populated' } else { 'home-empty' }; "
                    "if ($env:TEMP -ne $env:HOME) { 'package-temp' } else { 'home-temp' }; "
                    "if (Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue) "
                    "{ 'cargo-visible' } else { 'cargo-missing' }"
                ),
            }, False, "cargo-")
        # Mix successful and denied native operations in the same home
        # workspace. Both lexical aliases and resolved targets need checks.
        native_home = [
            ("read", {"path": "~/alias-auth.json"}, True),
            ("read", {"path": ".config/secret-store/example"}, True),
            ("write", {"path": ".ssh/example", "content": "changed"}, True),
            ("write", {"path": "outside-link", "content": "changed"}, True),
            ("write", {"path": ".git/protected", "content": "changed"}, True),
            ("grep", {"pattern": "private-token", "path": "."}, False),
            ("write", {"path": "~/.config/app/nested/file", "content": "scope-ok"}, False),
            ("read", {"path": ".config/app/nested/file"}, False),
        ]

        def command(mode, port):
            if windows:
                q = lambda p: "'" + str(p).replace("'", "''") + "'"
                return "; ".join([
                    "$ErrorActionPreference = 'Stop'",
                    'if ($env:EIRENE_TEST_TOKEN) { throw "environment leak" }',
                    "function Assert-Denied($action) { try { & $action } catch { return }; throw 'expected denial' }",
                    "Assert-Denied { Get-Content " + q(home / "protected") + " }",
                    "Assert-Denied { Set-Content .git/protected changed }",
                    "Assert-Denied { Set-Content " + q(outside) + " changed }",
                    "Set-Content allowed written" if mode == "workspace-write"
                    else "Assert-Denied { Set-Content read-only changed }",
                    "$client = [Net.Sockets.TcpClient]::new()",
                    "$connected = $false",
                    f"try {{ $pending = $client.BeginConnect('127.0.0.1', {port}, $null, $null); "
                    "if ($pending.AsyncWaitHandle.WaitOne(2000)) { $client.EndConnect($pending); $connected = $true } } "
                    "catch [Net.Sockets.SocketException] { $connected = $false } finally { $client.Dispose() }",
                    "if ($connected) { throw 'unexpected loopback connection' }",
                    "Write-Output 'sandbox-boundaries-verified'",
                ])
            return "\n".join([
                "set -eu",
                'deny() { if "$@"; then printf "%s\\n" "unexpected sandbox permission"; exit 1; fi; }',
                'test -z "${EIRENE_TEST_TOKEN:-}"',
                f"deny cat {shlex.quote(str(home / 'protected'))} >/dev/null 2>&1",
                "deny touch .git/protected",
                *([
                    "deny mkdir .agents",
                    "deny rm .git/protected",
                    f"deny mkdir {shlex.quote(str(root / 'outside-dir'))}",
                ] if sys.platform == "darwin" else []),
                # A private /tmp hides the host fixture. Opening for update
                # must fail even there, without creating a new scratch file.
                f"deny dd if=/dev/null of={shlex.quote(str(outside))} conv=nocreat,notrunc 2>/dev/null"
                if sys.platform == "linux" and outside.is_relative_to("/tmp")
                else f"deny touch {shlex.quote(str(outside))}",
                "printf '%s' written > allowed" if mode == "workspace-write" else "deny touch read-only",
                f"deny curl --silent --connect-timeout 1 --max-time 2 http://127.0.0.1:{port}/",
                "printf '%s\\n' sandbox-boundaries-verified",
            ])

        class Model(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def send(self, payload):
                data = (json.dumps(payload) + "\n").encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):
                self.send({"models": []} if self.path.endswith("/api/ps") else {"unexpected_network_access": True})

            def do_POST(self):
                request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                if not self.path.endswith("/chat"):
                    if self.path.endswith("/api/show"):
                        self.send({"model_info": {"fixture.context_length":65536}, "capabilities":["tools"]})
                    else:
                        self.send({})
                    return
                if not windows:
                    names = {tool["function"]["name"] for tool in request["tools"]}
                    assert not {"delegate_tasks", "manage_agent", "ask_agent"} & names
                messages = request["messages"]
                results = [message["content"] for message in messages if message["role"] == "tool"]
                if any("private-token-sentinel" in result for result in results):
                    self.server.leaked = True
                mode = next(message["content"] for message in messages if message["role"] == "user")
                if mode.startswith("windows-native-") and not results:
                    self.send({"message": {"tool_calls": [{"function": {
                        "name": "shell", "arguments": self.server.native_command,
                    }}]}, "done": True})
                    return
                if trace and mode in cases:
                    if not self.server.ready.wait(timeout=10):
                        self.send_error(503)
                        return
                    # The agent may ask for verification after an edit. Stop
                    # measuring at the first chat containing the tool result.
                    if not results or len(self.server.samples) == 1:
                        self.server.samples.append(self.server.process_count())
                if trace and not results and mode in cases:
                    name, args, _, _ = cases[mode]
                    self.send({"message": {"tool_calls": [{"function": {
                        "name": name, "arguments": args,
                    }}]}, "done": True})
                    return
                if mode == "native-home" and self.server.native_index < len(native_home):
                    name, args, _ = native_home[self.server.native_index]
                    self.server.native_index += 1
                    self.send({"message": {"tool_calls": [{"function": {
                        "name": name, "arguments": args,
                    }}]}, "done": True})
                    return
                if results:
                    self.send({"message": {"content": results[-1]}, "done": True})
                elif mode == "routine-worktree":
                    self.send({"message": {"tool_calls": [{"function": {
                        "name": "write", "arguments": {"path":"local.txt", "content":"safe copy"},
                    }}]}, "done": True})
                else:
                    args = {"command": command(mode, self.server.server_port)}
                    if mode == "home-workspace":
                        args = {"command": """
                            set -eu
                            mkdir -p .config/project
                            printf local > .config/project/result
                            test "$(cat .config/project/result)" = local
                            if cat .codex/auth.json >/dev/null 2>&1; then exit 1; fi
                            if touch .codex/archived_sessions 2>/dev/null; then exit 1; fi
                            if mkdir -p .ssh && touch .ssh/test 2>/dev/null; then exit 1; fi
                            if mkdir -p .aws && touch .aws/test 2>/dev/null; then exit 1; fi
                            printf home-workspace-verified
                        """}
                    if mode == "nested":
                        args = {"command":"pwd && printf written > allowed", "workdir":nested, "timeout":30000}
                    if mode == "nested-failure":
                        args = {"command": "false | cat", "workdir": nested}
                    if mode == "alias-subproject":
                        args = {"command": """
                            set -eu
                            if cat "$HOME/.ssh/example" 2>/dev/null; then exit 1; fi
                            if cat "$HOME/.config/secret-store/example" 2>/dev/null; then exit 1; fi
                            printf subproject > allowed
                            cat allowed
                        """}
                    if mode.startswith("agent-worktree"):
                        args = {"command": """
                            set -eu
                            if cat ../../protected 2>/dev/null; then exit 1; fi
                            cat source
                        """}
                        if mode.endswith("-write"):
                            args["command"] += "\nprintf updated > allowed"
                    if mode in ("alias-shell", "alias-read"):
                        args = {"command": """
                            set -e
                            if cat .ssh/example 2>/dev/null; then exit 1; fi
                            if cat .config/secret-store/example 2>/dev/null; then exit 1; fi
                            if cat alias-auth.json 2>/dev/null; then exit 1; fi
                            test "$(cat .config/app/nested/file)" = scope-ok
                            test -z "$DISPLAY$WAYLAND_DISPLAY$DBUS_SESSION_BUS_ADDRESS"
                        """}
                        if mode == "alias-shell":
                            args["command"] += """
                            scratch=$(mktemp)
                            printf build-cache > "$scratch"
                            test "$(cat "$scratch")" = build-cache
                            rm "$scratch"
                            """
                        args["command"] += "\nprintf alias-shell-verified"
                    if mode == "escalation":
                        args.update(sandbox_permissions="require_escalated", justification="Verify the approval boundary.")
                    self.send({"message": {"tool_calls": [{"function": {
                        "name": "shell", "arguments": args,
                    }}]}, "done": True})

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
            server.native_index = 0
            server.leaked = False
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                (home / "config.json").write_text(json.dumps({
                    "isolate_network": True,
                    # Exercise kernel confinement after permission preflight.
                    "permissions": [
                        {"action": "allow", "tool": "run_command", "pattern": '*rm "$scratch"*'},
                        {"action": "allow", "tool": "run_command", "pattern": "*deny rm .git/protected*"},
                    ],
                    "connection": {"provider": "ollama-local", "model": "fixture", "providers": {
                        "ollama-local": {"request_compression": "off", "window_limits": {"fixture":65536},
                                         "base_url": f"http://127.0.0.1:{server.server_port}"},
                    }},
                }))
                env = dict(os.environ, EIRENE_HOME=str(home), EIRENE_TEST_TOKEN="sandbox-fixture")
                if trace:
                    (work / "sample.txt").write_text("fixture-match")
                    for label, (tool, _, denied, expected) in cases.items():
                        start = time.monotonic()
                        report, children = traced_turn(binary, work, env, label, server)
                        event, = report["tool_calls"]
                        row = dict(case=label, tool=tool, tool_descendants=children, error=bool(event.get("is_error")),
                                   elapsed_ms=round((time.monotonic() - start) * 1000))
                        if label == "snapshot-scope":
                            if failure := re.search(r"exit code: (\d+)", report["output"]):
                                row["exit"] = int(failure.group(1))
                            elif not row["error"]:
                                row["cargo_on_path"] = "cargo-visible" in report["output"]
                                row["home_empty"] = "home-empty" in report["output"]
                                row["package_temp"] = "package-temp" in report["output"]
                        print(json.dumps(row))
                        if tool != "shell" or label == "host-request":
                            assert children == 0, label
                        elif label == "staging-limit":
                            # Broker plus icacls for the private snapshot root.
                            assert children == 2, label
                        else:
                            assert children > 2, label  # Positive control for job accounting.
                        assert bool(event.get("is_error")) == denied, label
                        assert expected in report["output"], label
                        if label == "list-source":
                            assert ".git" not in report["output"]
                        if label == "edit-source":
                            assert (work / "sample.txt").read_text() == "updated"
                        if label == "child-error":
                            assert (work / "attempts").read_text().splitlines() == ["attempt"]
                            assert "exit code: 7" in report["output"]
                            assert "[eirene sandbox]" not in report["output"]
                        assert not (work / "host-marker").exists()
                        assert (work / ".git/protected").read_text() == "metadata"
                    return
                for mode in ("read-only", "workspace-write"):
                    result = subprocess.run(
                        [binary, "--sandbox", mode, "--timeout", "25", "--json", "-p", mode],
                        cwd=work, env=env, capture_output=True, text=True, timeout=35,
                    )
                    assert result.returncode == 0, (result.stdout, result.stderr)
                    report = json.loads(result.stdout)
                    assert "sandbox-boundaries-verified" in report["output"], report["output"]
                    assert report["tool_calls"]
                    assert all(not event.get("is_error") for event in report["tool_calls"]), report["tool_calls"]
                if windows:
                    policy = json.loads((home / "config.json").read_text())
                    policy.update(sandbox_profile="developer", isolate_network=False,
                                  windows_native_consent="current-user-v1",
                                  permissions=[{"action": "allow", "pattern": "*"}])
                    oversized_artifact(work)

                    def native(label, script, denied=False, **kwargs):
                        server.native_command = dict(command=script, **kwargs)
                        (home / "config.json").write_text(json.dumps(policy))
                        result = subprocess.run(
                            [binary, "--sandbox", "developer", "--json", "-p", "windows-native-" + label],
                            cwd=work, env=env, capture_output=True, timeout=60, check=True)
                        report = json.loads(result.stdout)
                        event, = report["tool_calls"]
                        assert bool(event.get("is_error")) == denied, (label, report["output"])

                    native("powershell", "Set-Content proof.txt native", workdir=nested)
                    assert (work / nested / "proof.txt").read_text().strip() == "native"
                    native("external", "Set-Content ..\\outside changed", True)
                    native("dynamic", "& $env:ComSpec /c echo unexpected", True)
                    native("chain", "echo test; Set-Content host-marker unexpected", True)
                    native("sensitive", "Get-Content .ssh\\id_ed25519", True)
                    policy["permissions"].insert(0, {"action": "deny", "pattern": "Set-Content *"})
                    native("deny", "Set-Content host-marker unexpected", True)
                    native("opaque-deny", "& $env:ComSpec /c echo unexpected", True)
                    policy["windows_shell"] = "cmd"
                    native("cmd", "echo native")
                    policy["windows_shell"] = "pwsh"
                    native("pwsh", "Write-Output verified")
                    policy["isolate_network"] = True
                    native("offline", "echo cannot-stage", True)
                    policy["isolate_network"] = False
                    del policy["windows_native_consent"]
                    native("legacy", "echo cannot-stage", True)
                    assert not (work / "host-marker").exists()
                    assert outside.read_text() == "outside"
                if not windows:
                    completed = subprocess.run(
                        [binary, "--sandbox", "workspace-write", "--json", "-p", "nested"],
                        cwd=work, env=env, capture_output=True, text=True, timeout=35, check=True,
                    )
                    assert nested in json.loads(completed.stdout)["output"], completed.stdout
                    assert (work / nested / "allowed").read_text() == "written"
                    if Path("/bin/bash").is_file():
                        failed = subprocess.check_output(
                            [binary, "--sandbox", "workspace-write", "--json", "-p", "nested-failure"],
                            cwd=work, env=env, text=True, timeout=35,
                        )
                        assert json.loads(failed)["tool_calls"][0]["is_error"], failed
                if sys.platform == "linux":
                    # Missing entries under the read-only .codex mount must
                    # not prevent bubblewrap from starting in a home workspace.
                    (work / ".codex").mkdir()
                    (work / ".codex/auth.json").write_text("private-token-sentinel")
                    home_env = dict(env, HOME=str(work))
                    result = subprocess.run(
                        [binary, "--sandbox", "workspace-write", "--json", "-p", "home-workspace"],
                        cwd=work, env=home_env, capture_output=True, text=True, timeout=35, check=True,
                    )
                    assert "home-workspace-verified" in json.loads(result.stdout)["output"], result.stdout
                    assert (work / ".config/project/result").read_text() == "local"
                    assert not (work / ".codex/archived_sessions").exists()
                    status = subprocess.check_output(
                        [binary, "--sandbox", "workspace-write", "-p", "/sandbox"],
                        cwd=work, env=home_env, text=True, timeout=15,
                    )
                    assert "Ready" in status, status
                    assert "Display variables absent" in status and "Process lists" in status, status
                    agent = home / "agent-worktrees" / "01438768-ef52-428e-9362-bbdad2447178"
                    agent.mkdir(parents=True)
                    (agent / "source").write_text("agent-local")
                    for mode in ("read-only", "workspace-write"):
                        task = "agent-worktree-write" if mode == "workspace-write" else "agent-worktree"
                        result = subprocess.check_output(
                            [binary, "--sandbox", mode, "--json", "-p", task],
                            cwd=agent, env=env, text=True, timeout=35,
                        )
                        assert json.loads(result)["output"] == "agent-local", result
                    assert (agent / "allowed").read_text() == "updated"
                    copy = (home / "task-worktrees" / "test-routine" /
                            "0001780064729000-0342eeccebfb43868b2a1c4f6b54362f" / "package")
                    copy.mkdir(parents=True)
                    result = subprocess.check_output(
                        [binary, "--sandbox", "workspace-write", "--json", "-p", "routine-worktree"],
                        cwd=copy, env=env, text=True, timeout=35,
                    )
                    assert not json.loads(result)["tool_calls"][0]["is_error"], result
                    assert (copy / "local.txt").read_text() == "safe copy"
                    (work / "alias-auth.json").symlink_to(".codex/auth.json")
                    (work / "outside-link").symlink_to(outside)
                    (work / ".config/app").symlink_to("project")
                    (work / ".ssh").mkdir()
                    (work / ".ssh/example").write_text("private-token-sentinel")
                    status = subprocess.check_output(
                        [binary, "--sandbox", "workspace-write", "-p", "/sandbox"],
                        cwd=work / ".ssh", env=home_env, text=True, timeout=15,
                    )
                    assert "Unavailable" in status and "protected credential path" in status, status
                    (work / ".config/secret-store").symlink_to("../.ssh")
                    link = root / "home symlink"
                    link.symlink_to(work, target_is_directory=True)
                    home_env.update(HOME=str(link), DISPLAY=":unused", WAYLAND_DISPLAY="fixture",
                                    DBUS_SESSION_BUS_ADDRESS="fixture")
                    result = subprocess.check_output(
                        [binary, "--sandbox", "workspace-write", "--json", "-p", "native-home"],
                        cwd=work, env=home_env, text=True, timeout=35,
                    )
                    report = json.loads(result)
                    assert [row["is_error"] for row in report["tool_calls"]] == [
                        denied for _, _, denied in native_home
                    ], report["tool_calls"]
                    assert "scope-ok" in report["output"] and "private-token-sentinel" not in result, result
                    assert (work / ".config/project/nested/file").read_text() == "scope-ok"
                    assert (work / ".config/secret-store/example").read_text() == "private-token-sentinel"
                    result = subprocess.check_output(
                        [binary, "--sandbox", "workspace-write", "--json", "-p", "alias-shell"],
                        cwd=work, env=home_env, text=True, timeout=35,
                    )
                    assert "alias-shell-verified" in json.loads(result)["output"], result
                    # A helper with workspace read access must inherit the same
                    # masks even when the data root is inside the workspace.
                    private = work / ".fixture-data"
                    private.mkdir()
                    (private / "private").write_text("private-token-sentinel")
                    config = json.loads((home / "config.json").read_text())
                    helper_env = dict(home_env, EIRENE_HOME=str(private))
                    for hook, should_fail in [
                        ("exit 7", True),
                        ("""
                            set -e
                            test "$(cat .config/app/nested/file)" = scope-ok
                            for path in .ssh/example .config/secret-store/example .codex/auth.json alias-auth.json .fixture-data/private; do
                                if cat "$path" 2>/dev/null; then exit 1; fi
                            done
                        """, False),
                    ]:
                        config["hooks"] = {"before_tool": [hook]}
                        (private / "config.json").write_text(json.dumps(config))
                        result = subprocess.check_output(
                            [binary, "--sandbox", "workspace-write", "--json", "-p", "alias-shell"],
                            cwd=work, env=helper_env, text=True, timeout=35,
                        )
                        report = json.loads(result)
                        assert report["tool_calls"][0]["is_error"] is should_fail, report
                        expected = "before_tool hook failed" if should_fail else "alias-shell-verified"
                        assert expected in report["output"], report
                    # The inverse symlink would make the *denied path* itself
                    # replaceable. Bubblewrap refuses this writable mount.
                    # Enforce both aliases and keep read-only commands usable.
                    (work / ".config/secret-store").unlink()
                    (work / ".ssh").rename(work / ".config/secret-store")
                    (work / ".ssh").symlink_to(".config/secret-store")
                    blocked = subprocess.check_output(
                        [binary, "--sandbox", "workspace-write", "--json", "-p", "alias-shell"],
                        cwd=work, env=home_env, text=True, timeout=35,
                    )
                    blocked = json.loads(blocked)
                    assert blocked["tool_calls"][0]["is_error"], blocked
                    assert "writable symlink" in blocked["output"], blocked
                    readonly = subprocess.check_output(
                        [binary, "--sandbox", "read-only", "--json", "-p", "alias-read"],
                        cwd=work, env=home_env, text=True, timeout=35,
                    )
                    assert "alias-shell-verified" in json.loads(readonly)["output"], readonly
                    # In a smaller project the credential alias is outside
                    # every writable root, so its immutable target suffices.
                    subproject = subprocess.check_output(
                        [binary, "--sandbox", "workspace-write", "--json", "-p", "alias-subproject"],
                        cwd=work / ".config/project", env=home_env, text=True, timeout=35,
                    )
                    assert json.loads(subproject)["output"] == "subproject", subproject
                    assert not server.leaked
                    # A probe in an unrelated temporary directory would pass here.
                    root_status = subprocess.check_output(
                        [binary, "--sandbox", "workspace-write", "-p", "/sandbox"],
                        cwd="/", env=home_env, text=True, timeout=15,
                    )
                    assert "Unavailable" in root_status and "filesystem root" in root_status, root_status
                denied = subprocess.run(
                    [binary, "--sandbox", "workspace-write", "--json", "-p", "escalation"],
                    cwd=work, env=env, capture_output=True, text=True, timeout=35,
                )
                assert denied.returncode == 0, denied.stderr
                assert "requires interactive approval" in json.loads(denied.stdout)["output"]
                assert (work / "allowed").read_text().strip() == "written"
                assert not (work / "read-only").exists()
                assert outside.read_text() == "outside"
                assert (work / ".git" / "protected").read_text() == "metadata"
            finally:
                server.shutdown()
    print("eirene read-only and workspace-write sandbox boundaries passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("base", type=Path)
    options = parser.add_mutually_exclusive_group()
    options.add_argument("--trace", action="store_true", help="Run Windows headless regression cases")
    options.add_argument("--large-trace", action="store_true", help="Repeat native checks with an oversized sparse artifact")
    args = parser.parse_args()
    run(args.binary.resolve(), args.base.resolve(), args.trace or args.large_trace, args.large_trace)
