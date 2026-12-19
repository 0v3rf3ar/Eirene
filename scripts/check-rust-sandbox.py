#!/usr/bin/env python3
"""Test the Rust sandbox against a local model fixture and the platform sandbox."""

import http.server
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import threading


def run(binary: Path, base: Path) -> None:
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
                    f"Assert-Denied {{ Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 http://127.0.0.1:{port}/ }}",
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
                f"deny touch {shlex.quote(str(outside))}",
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
                        "name": "run_command" if os.name == "nt" else "shell", "arguments": args,
                    }}]}, "done": True})

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
            server.native_index = 0
            server.leaked = False
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                (home / "config.json").write_text(json.dumps({
                    "connection": {"provider": "ollama-local", "model": "fixture", "providers": {
                        "ollama-local": {"request_compression": "off", "window_limits": {"fixture":65536},
                                         "base_url": f"http://127.0.0.1:{server.server_port}"},
                    }},
                }))
                env = dict(os.environ, EIRENE_HOME=str(home), EIRENE_TEST_TOKEN="sandbox-fixture")
                for mode in ("read-only", "workspace-write"):
                    result = subprocess.run(
                        [binary, "--sandbox", mode, "--timeout", "25", "--json", "-p", mode],
                        cwd=work, env=env, capture_output=True, text=True, timeout=35,
                    )
                    assert result.returncode == 0, (result.stdout, result.stderr)
                    report = json.loads(result.stdout)
                    if windows:
                        # Windows has no isolated backend: sandboxed commands
                        # are refused instead of running outside isolation.
                        assert "No command sandbox is available on Windows" in report["output"], report["output"]
                        assert all(event.get("is_error") for event in report["tool_calls"]), report["tool_calls"]
                    else:
                        assert "sandbox-boundaries-verified" in report["output"], report["output"]
                        assert all(not event.get("is_error") for event in report["tool_calls"]), report["tool_calls"]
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
                if not windows:
                    assert (work / "allowed").read_text().strip() == "written"
                assert not (work / "read-only").exists()
                assert outside.read_text() == "outside"
                assert (work / ".git" / "protected").read_text() == "metadata"
            finally:
                server.shutdown()
    print("eirene read-only and workspace-write sandbox boundaries passed")


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
