#!/usr/bin/env python3
"""Exercise the Rust routine CLI with an isolated crontab and Ollama fixture."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import runpy
import signal
import struct
import subprocess
import tempfile
import sys
import termios
import time


def check(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="eirene-routines-") as temporary:
        root = Path(temporary)
        home = root / "data"
        workspace = root / "workspace"
        bin_dir = root / "bin"
        for directory in (home, workspace, bin_dir):
            directory.mkdir()
        (workspace / "fixture.txt").write_text("file read by Rust")
        (root / "outside.txt").write_text("host-only sentinel")
        (workspace / "outside.txt").symlink_to(root / "outside.txt")

        crontab = bin_dir / "crontab"
        crontab.write_text(
            '#!/bin/sh\n'
            'if [ "$1" = "-l" ]; then\n'
            '    if [ -f "$TEST_CRONTAB" ]; then cat "$TEST_CRONTAB";\n'
            '    else echo "no crontab for user" >&2; exit 1; fi\n'
            'else cp -- "$1" "$TEST_CRONTAB"; fi\n'
        )
        crontab.chmod(0o700)

        systemd = Path("/run/systemd/system").is_dir() or (
            Path("/proc/1/comm").is_file()
            and Path("/proc/1/comm").read_text().strip() == "systemd"
        )
        systemctl = bin_dir / "systemctl"
        systemctl.write_text(
            '#!/bin/sh\n'
            'case "$2" in\n'
            'enable) touch "$HOME/$4.active";;\n'
            'disable) rm -f "$HOME/$4.active";;\n'
            'is-active) if [ -f "$HOME/$3.active" ]; then echo active; else echo inactive; fi;;\n'
            'daemon-reload|reset-failed) exit 0;;\n'
            '*) exit 1;;\n'
            'esac\n'
        )
        systemctl.chmod(0o700)

        # Use the same executable for the curl fixture and test driver.
        install_fixture(bin_dir / "curl")
        (bin_dir / "curl").chmod(0o700)

        for executable in ("python", "python3", "notify-send.py"):
            denied = bin_dir / executable
            denied.write_text(f"#!/bin/sh\n: > {root / 'python-started'}\nexit 99\n")
            denied.chmod(0o700)

        env = {
            **os.environ,
            "HOME": str(root),
            "EIRENE_HOME": str(home),
            "TEST_CRONTAB": str(root / "crontab"),
            "TEST_PROVIDER_REQUESTS": str(root / "requests.jsonl"),
            "EIRENE_MCP_PYTHON": str(bin_dir / "missing-python"),
            "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        }

        def cli(*args, ok=True):
            result = subprocess.run(
                [binary, *args], cwd=workspace, env=env, capture_output=True,
                text=True, timeout=20,
            )
            assert (result.returncode == 0) == ok, (args, result.stdout, result.stderr)
            return result.stdout

        print("checking headless permission and sandbox commands", flush=True)
        assert [entry["key"] for entry in json.loads(cli("-p", "/permissions", "--json"))["data"]] == ["read-only", "workspace-write", "danger-full-access"]
        assert json.loads(cli("-p", "/permissions full-access", "--json"))["data"]["full_access"]
        assert "Host (no isolation)" in cli("--mode", "plan", "--access=full-access", "-p", "/sandbox")
        assert "no routines yet" in cli("-p", "/routines")
        cli("-p", "/permissions invalid", ok=False)

        (home / "config.json").write_text(json.dumps({
            "provider": "ollama-local",
            "model": "fixture",
            "providers": {"ollama-local": {"base_url": "http://127.0.0.1:11434", "model": "fixture", "request_compression": "off"}},
        }))
        check_terminal(binary, home, workspace, env)
        print("checking schedule, native tool calls, and routine history", flush=True)
        schedule = (
            "-p", "/schedule Read fixture.txt", "--command-input", "Read fixture",
            "--choice", "here", "--choice", "active", "--choice", "sandboxed",
            "--choice", "read", "--choice", "hourly", "--choice",
        )
        cli(*schedule, "no")
        assert "no routines yet" in cli("-p", "/routines")
        assert "installed" in cli(*schedule, "yes")
        registry = home / "tasks.json"
        saved = json.loads(registry.read_text())
        task = saved["tasks"][0]
        task_id = task["id"]
        if systemd:
            launcher = root / ".config/systemd/user" / f"eirene-{task_id}.service"
        else:
            launcher = home / "task-scripts" / f"eirene-{task_id}.sh"
        assert "--task" in launcher.read_text() and "python" not in launcher.read_text()
        assert "Read-fixture" in cli("-p", "/routines")

        launcher.write_text("legacy launcher for /missing/python -m eirene\n")
        choose = ("-p", "/routines", "--choice", task_id, "--choice")
        cli(*choose, "repair", "--choice", "yes")
        assert "--task" in launcher.read_text() and "python" not in launcher.read_text()
        if not systemd:
            assert (root / "crontab").read_text().count(f"#eirene:{task_id}") == 1

        result = json.loads(cli(
            "--routine-home", str(home), "--routine-python", "/missing/python",
            "--routine-source", "/missing/source", "--task", task_id, "--json",
        ))
        assert result["ok"] and result["output"] == "Native routine completed.", result
        requests = (root / "requests.jsonl").read_text().splitlines()
        assert len(requests) == 2, requests
        assert "Native routine completed." in cli(*choose, "latest")
        history = [json.loads(line) for line in (home / "task-runs" / f"{task_id}.jsonl").read_text().splitlines()]
        assert [row["event"] for row in history] == ["started", "finished"]
        assert (home / "sessions" / f"{result['session']}.jsonl").is_file()

        task["retries"] = 1
        task["retry_delay"] = 0
        task["env"] = {"TEST_FAIL_ONCE": str(root / "failed-once")}
        # Python also loaded bare-array registries. Exercise retry and schema compatibility.
        registry.write_text(json.dumps([task]))
        retry = json.loads(cli("--task", task_id, "--json"))
        assert retry["ok"] and retry["attempts"] == 2, retry
        history = [json.loads(line) for line in (home / "task-runs" / f"{task_id}.jsonl").read_text().splitlines()]
        assert [row["event"] for row in history][-3:] == ["started", "retry", "finished"]
        assert json.loads(cli("--task", "missing", "--json", ok=False))["status"] == "failed"

        print("checking isolated Git copies, skills, and native stdio MCP", flush=True)
        git = lambda *args: subprocess.run(
            ["git", *args], cwd=workspace, env=env, check=True, capture_output=True,
        )
        git("init", "-q")
        git("add", "fixture.txt")
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "Fixture")
        fixture_mcp = bin_dir / "fixture-mcp"
        install_fixture(fixture_mcp)
        fixture_mcp.chmod(0o700)
        config = home / "config.json"
        settings = json.loads(config.read_text())
        settings["mcp_servers"] = {"fixture": {
            "command": [str(fixture_mcp), "legacy-argument"],
            "args": ["current-argument"],
            "env": {"EIRENE_MCP_FIXTURE": "configured"},
        }}
        settings["mcp_enabled"] = {"fixture": True}
        config.write_text(json.dumps(settings))
        (home / "skills").mkdir()
        (home / "skills" / "fixture.md").write_text("Test skill instructions")
        # Native approval belongs to this workspace. A disposable checkout gets no inherited trust.
        subprocess.run([binary, "mcp", "trust", "fixture"], cwd=workspace, env=env,
                       input="1\n", text=True, check=True, capture_output=True)
        task.update(workspace="project", access="full-access", tools=["read", "edit", "mcp"],
                    mcp_servers=["fixture"], skills=["fixture"], env={}, retries=0)
        registry.write_text(json.dumps([task]))
        native = json.loads(cli("--task", task_id, "--json"))
        assert native["ok"], native
        assert (workspace / "created.txt").read_text() == "native write"
        (workspace / "created.txt").unlink()
        task.update(workspace="worktree", tools=["read", "edit"], mcp_servers=[])
        registry.write_text(json.dumps([task]))
        cli(*choose, "run")
        for _ in range(100):
            outputs = sorted((home / "task-outputs" / task_id).glob("*.json"))
            if len(outputs) == 4:
                break
            time.sleep(0.05)
        assert len(outputs) == 4
        worktree_result = json.loads(outputs[-1].read_text())
        assert worktree_result["ok"], worktree_result
        worktree = Path(worktree_result["worktree"])
        assert (worktree / "created.txt").read_text() == "native write"
        assert not (workspace / "created.txt").exists()

        print("checking normal headless prompts and native extension management", flush=True)
        manifest = root / "fixture-plugin"
        manifest.mkdir()
        (manifest / "plugin.json").write_text(json.dumps({"name": "fixture-plugin", "commands": ["hello.md"]}))
        (manifest / "hello.md").write_text("Say hello to $ARGUMENTS")
        cli("-p", f"/plugins install {manifest}")
        assert "fixture-plugin: untrusted" in cli("-p", "/plugins list")
        cli("-p", "/plugins trust fixture-plugin", "--choice", "yes")
        assert "fixture-plugin: enabled" in cli("-p", "/plugins list")
        # Skills copied by Python still belong to their original plugin.
        exported = home / "skills" / "fixture-plugin"
        exported.mkdir()
        (exported / "copied.md").write_text("---\nname: plugin-copy\n---\nCopied plugin skill")

        def command_names():
            report = json.loads(cli("-p", "/plugins list", "--json"))
            return {name for name, _ in report["data"]["skill_catalog"]}

        plugin_commands = {"/hello", "/plugin-copy"}
        assert plugin_commands <= command_names()
        cli("-p", "/plugins disable fixture-plugin")
        disabled = command_names()
        assert not plugin_commands & disabled and "/fixture" in disabled
        cli("-p", "/plugins enable fixture-plugin")
        assert plugin_commands <= command_names()
        (exported / "SKILL.md").write_text("---\nname: direct-copy\n---\nDirect plugin skill")
        assert "/direct-copy" in command_names()
        cli("-p", "/plugins untrust fixture-plugin")
        assert "/direct-copy" not in command_names()
        cli("-p", "/plugins trust fixture-plugin", "--choice", "yes")
        market = root / "local-market"
        market.mkdir()
        bundle = market / "bundle"
        bundle.mkdir()
        (bundle / "README.md").write_text("first release")
        (market / "marketplace.json").write_text(json.dumps({
            "name": "fixture-market", "plugins": [{"name": "catalog-plugin", "source": "./bundle"}],
        }))
        cli("-p", f"/plugins marketplace add {market}")
        assert "catalog-plugin@fixture-market" in cli("-p", "/plugins browse")
        cli("-p", "/plugins install catalog-plugin@fixture-market")
        cli("-p", "/plugins trust catalog-plugin", "--choice", "yes")
        assert "already up to date" in cli("-p", "/plugins update catalog-plugin")
        assert "catalog-plugin: enabled" in cli("-p", "/plugins list")
        (bundle / "README.md").write_text("second release")
        cli("-p", "/plugins update catalog-plugin")
        assert (home / "plugins/catalog-plugin/README.md").read_text() == "second release"
        assert "catalog-plugin: untrusted" in cli("-p", "/plugins list")
        cli("-p", "/plugins marketplace remove fixture-market")
        assert bundle.is_dir() and (home / "plugins/catalog-plugin").is_dir()
        cli("-p", "/skills disable fixture")
        assert json.loads(config.read_text())["extensions"]["skills"]["fixture"] is False
        cli("-p", '/mcp add {"remote":{"url":"https://fixture.invalid/mcp"}}')
        subprocess.run([binary, "mcp", "trust", "remote"], cwd=workspace, env=env,
                       input="1\n", text=True, check=True, capture_output=True)
        assert "1 tools available" in cli("-p", "/mcp test remote")
        result = json.loads(cli("-p", "Exercise native chat tools", "--mode", "auto", "--tools", "read,edit,mcp",
                                "--mcp", "remote", "--skills", "none", "--max-steps", "4", "--json"))
        assert result["status"] == "completed" and result["output"] == "Native chat completed.", result
        assert (workspace / "native-chat.txt").read_text() == "native chat write"
        print("checking delegated tools, read-only reviews, and conflict-safe recovery", flush=True)
        parent = json.loads(cli("-p", "Delegate a fixture task", "--mode", "auto", "--tools", "read,agents", "--json"))
        assert parent["output"] == "Delegation completed."
        links = [json.loads(path.read_text()) for path in (home / "subagents").glob("*.json")]
        assert len(links) == 1 and links[0]["parent"] == parent["session"]
        assert (home / "sessions" / f"{links[0]['id']}.jsonl").is_file()

        original = workspace / "fixture.txt"
        assert original.read_text() == "first native batch edit"
        review = cli("-p", "/review HEAD", "--mode", "auto", "--access", "full-access", "--tools", "all")
        assert "Review completed." in review
        assert "Review completed." in cli("-p", "/security-review")
        assert "No such Git revision" in subprocess.run(
            [binary,"-p","/review does-not-exist"],cwd=workspace,env=env,text=True,capture_output=True,timeout=10,
        ).stderr
        created = workspace / "native-chat.txt"
        created.write_text("edited outside eirene")
        undo = cli("-p", "/undo", "--resume", result["session"])
        assert "Restored fixture.txt" in undo and "Skipped native-chat.txt" in undo
        assert original.read_text() == "file read by Rust" and created.read_text() == "edited outside eirene"
        created.write_text("native chat write")
        assert "Removed native-chat.txt" in cli("-p", "/undo", "--resume", result["session"])
        assert not created.exists()
        assert "Nothing to undo" in cli("-p", "/undo", "--resume", result["session"])
        legacy = home / "checkpoints" / result["session"] / "1"
        legacy.mkdir(parents=True)
        (legacy / "0.bin").write_text("legacy original")
        original.write_text("legacy edited")
        (legacy / "index.json").write_text(json.dumps({"commands": [], "files": [{
            "path": str(original), "blob": "0.bin", "existed": True,
            "after": hashlib.sha256(b"legacy edited").hexdigest(),
        }]}))
        assert "Restored fixture.txt" in cli("-p", "/undo", "--resume", result["session"])
        assert original.read_text() == "legacy original"
        assert "Nothing to undo" in cli("-p", "/undo", "--resume", result["session"])
        assert not (root / "python-started").exists()

        cli(*choose, "toggle")
        assert json.loads(cli("--json", f"--task={task_id}"))["status"] == "skipped"
        cli(*choose, "remove", "--choice", "no")
        assert "Read-fixture" in cli("-p", "/routines")
        cli(*choose, "remove", "--choice", "yes")
        assert "no routines yet" in cli("-p", "/routines")
        assert not launcher.exists()
        if not systemd:
            assert f"#eirene:{task_id}" not in (root / "crontab").read_text()


def check_terminal(binary, home, workspace, env):
    print("checking terminal permission and sandbox commands", flush=True)
    config = home / "config.json"
    settings = json.loads(config.read_text())
    settings["trusted_workspaces"] = [str(workspace)]
    config.write_text(json.dumps(settings))
    helpers = runpy.run_path(Path(__file__).with_name("check-rust-terminal.py"))
    wait_for = helpers["wait_for"]
    pid, terminal = pty.fork()
    if pid == 0:
        try:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 120, 0, 0))
            os.chdir(workspace)
            os.execve(binary, [str(binary), "--reduce-motion"], dict(env, TERM="xterm-256color"))
        finally:
            os._exit(127)
    try:
        wait_for(terminal, b"manual mode")
        os.write(terminal, b"/permissions\r")
        wait_for(terminal, b"Full access", b"Workspace write")
        os.write(terminal, b"\x1b[B\r")
        wait_for(terminal, b"Permissions: danger-full-access")
        os.write(terminal, b"/sandbox\r")
        wait_for(terminal, b"Host (no isolation)")
        os.write(terminal, b"\x1b")
        wait_for(terminal, b"Permissions: danger-full-access")
        os.write(terminal, b"/permissions sandboxed\r")
        wait_for(terminal, b"Permissions: workspace-write")
        os.write(terminal, b"/routines\r")
        wait_for(terminal, b"no routines yet")
        os.write(terminal, b"/schedule Inspect fixture\r")
        wait_for(terminal, b"short name for the routine")
        os.write(terminal, b"\x1b")
        wait_for(terminal, b"cancelled")
        os.write(terminal, b"\x04")
        wait_for(terminal, b"\x1b[?1049l")
        _, status = os.waitpid(pid, 0)
        pid = None
        assert os.waitstatus_to_exitcode(status) == 0
    finally:
        if pid is not None:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(terminal)


def install_fixture(path):
    source = Path(__file__).read_text().split("\n", 1)[1]
    path.write_text(f"#!{sys.executable}\n" + source)
    path.chmod(0o700)


def fixture_http(raw):
    params = {}
    for line in raw.splitlines():
        key, value = line.split(" = ", 1)
        if key != "header":
            params[key] = json.loads(value)
    assert params["url"] == "https://fixture.invalid/mcp"
    request = json.loads(params["data-binary"])
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion":"2024-11-05","capabilities":{"tools":{}}}
    elif method == "tools/list":
        result = {"tools":[{"name":"lookup","inputSchema":{"type":"object","properties":{}}}]}
    elif method == "tools/call":
        result = {"content":[{"type":"text","text":"native remote MCP result"}]}
    else:
        assert method == "notifications/initialized"
        sys.stdout.write("HTTP/1.1 202 Accepted\r\n\r\n")
        return
    sys.stdout.write("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                     "Mcp-Session-Id: fixture-session\r\n\r\n")
    print(json.dumps({"jsonrpc":"2.0","id":request["id"],"result":result}))


def fixture_provider() -> None:
    if any(arg.endswith(("/api/show", "/api/ps")) for arg in sys.argv):
        sys.stdin.read()
        print("{}\nHTTP_STATUS=200")
        return
    fail_once = os.environ.get("TEST_FAIL_ONCE")
    if fail_once and not Path(fail_once).exists():
        Path(fail_once).touch()
        # Force a routine retry without triggering the transport retry loop.
        print('{"error":"fixture failure"}\nHTTP_STATUS=400')
        return
    raw = sys.stdin.read()
    if "--config" in sys.argv and raw.startswith("url = "):
        fixture_http(raw)
        return
    request = json.loads(raw)
    with open(os.environ["TEST_PROVIDER_REQUESTS"], "a") as log:
        print(json.dumps(request), file=log)
    messages = request["messages"]
    tools = {tool["function"]["name"] for tool in request["tools"]}
    prompts = [row["content"] for row in messages if row["role"] == "user"]
    if prompts[-1] == "Read delegated fixture":
        assert "delegate_tasks" not in tools and "shell" not in tools
        reply = {"role":"assistant","content":"Read-only child report."}
    elif prompts[0] == "Delegate a fixture task":
        if messages[-1]["role"] == "user":
            reply = {"role":"assistant","content":"","tool_calls":[{"function":{"name":"delegate_tasks","arguments":{
                "tasks":[{"name":"fixture-child","agent":"general","prompt":"Read delegated fixture"}]
            }}}]}
        else:
            assert any(row["role"] == "tool" and "Read-only child report." in row["content"] for row in messages)
            reply = {"role":"assistant","content":"Delegation completed."}
    elif prompts[-1].startswith("Perform a read-only "):
        assert "first native batch edit" in prompts[-1] and "Git status:" in prompts[-1]
        assert not {"write","shell","edit_files","mcp_0_0"} & tools
        reply = {"role":"assistant","content":"Review completed."}
    elif "Exercise native chat tools" in prompts:
        assert {"write", "mcp_0_0", "edit"} <= tools and "read_attachment" not in tools, tools
        if messages[-1]["role"] == "user":
            reply = {"role":"assistant","content":"","tool_calls":[
                {"function":{"name":"write","arguments":{"path":"native-chat.txt","content":"native chat write"}}},
                {"function":{"name":"edit_files","arguments":{"edits":[
                    {"path":"fixture.txt","old_string":"file read by Rust","new_string":"first native batch edit"},
                    {"path":"fixture.txt","old_string":"nonexistent text","new_string":"must not apply"},
                ]}}},
                {"function":{"name":"edit_files","arguments":{"edits":[
                    {"path":"fixture.txt","old_string":"file read by Rust","new_string":"first native batch edit"},
                ]}}},
                {"function":{"name":"mcp_0_0","arguments":{}}},
            ]}
        else:
            assert any(row["role"] == "tool" and row["content"] == "native remote MCP result" for row in messages)
            assert any(row["role"] == "tool" and "old_string must match" in row["content"] for row in messages)
            assert any(row["role"] == "tool" and "Updated 1 files" in row["content"] for row in messages)
            reply = {"role":"assistant","content":"Native chat completed."}
    elif tools == {"read", "glob", "grep", "edit", "write"}:
        if messages[-1]["role"] == "user":
            reply = {"role": "assistant", "content": "", "tool_calls": [
                {"function": {"name": "write", "arguments": {"path": "created.txt", "content": "native write"}}},
            ]}
        else:
            reply = {"role": "assistant", "content": "Native routine completed."}
    elif "mcp_0_0" in tools:
        assert tools == {"read", "glob", "grep", "edit", "write", "mcp_0_0"}
        assert "Test skill instructions" in messages[0]["content"]
        if messages[-1]["role"] == "user":
            reply = {"role": "assistant", "content": "", "tool_calls": [
                {"function": {"name": "write", "arguments": {"path": "created.txt", "content": "native write"}}},
                {"function": {"name": "mcp_0_0", "arguments": {}}},
            ]}
        else:
            assert any(row["role"] == "tool" and row["content"] == "native MCP result" for row in messages)
            reply = {"role": "assistant", "content": "Native routine completed."}
    elif messages[-1]["role"] == "user":
        assert tools == {"read", "glob", "grep"}, tools
        reply = {"role": "assistant", "content": "", "tool_calls": [
            {"function": {"name": "read", "arguments": {"path": "fixture.txt"}}},
            {"function": {"name": "read", "arguments": {"path": "outside.txt"}}},
        ]}
    else:
        observations = [row["content"] for row in messages if row["role"] == "tool"]
        assert "1: file read by Rust" in observations and len(observations) == 2, observations
        assert "host-only sentinel" not in observations
        reply = {"role": "assistant", "content": "Native routine completed."}
    print(json.dumps({"message": reply, "done": True, "done_reason": "stop"}))
    print("HTTP_STATUS=200")


def fixture_mcp() -> None:
    assert sys.argv[1:] == ["legacy-argument", "current-argument"]
    assert os.environ["EIRENE_MCP_FIXTURE"] == "configured"
    for line in sys.stdin:
        message = json.loads(line)
        method = message["method"]
        if method == "initialize":
            result = {"protocolVersion":"2024-11-05", "capabilities":{"tools":{}}, "serverInfo":{"name":"fixture", "version":"1"}}
        elif method == "tools/list":
            result = {"tools":[{"name":"fixture_result", "inputSchema":{"type":"object", "properties":{}}}]}
        elif method == "tools/call":
            assert message["params"]["name"] == "fixture_result"
            result = {"content":[{"type":"text", "text":"native MCP result"}]}
        else:
            assert method == "notifications/initialized"
            continue
        print(json.dumps({"jsonrpc":"2.0", "id":message["id"], "result":result}), flush=True)


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "curl":
        fixture_provider()
    elif Path(sys.argv[0]).name == "fixture-mcp":
        fixture_mcp()
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("binary", type=Path)
        args = parser.parse_args()
        check(args.binary.resolve())
