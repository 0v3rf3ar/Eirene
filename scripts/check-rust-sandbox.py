#!/usr/bin/env python3
"""Test the Rust sandbox against a local model fixture and the installed sandbox launcher."""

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
        (home / "protected").write_text("runtime data")
        outside = root / "outside"
        outside.write_text("outside")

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
                self.send({"unexpected_network_access": True})

            def do_POST(self):
                request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                if not self.path.endswith("/chat"):
                    self.send({})
                    return
                messages = request["messages"]
                results = [message["content"] for message in messages if message["role"] == "tool"]
                if results:
                    self.send({"message": {"content": results[-1]}, "done": True})
                else:
                    mode = next(message["content"] for message in messages if message["role"] == "user")
                    args = {"command": command(mode, self.server.server_port)}
                    if mode == "escalation":
                        args.update(sandbox_permissions="require_escalated", justification="Verify the approval boundary.")
                    self.send({"message": {"tool_calls": [{"function": {
                        "name": "run_command", "arguments": args,
                    }}]}, "done": True})

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                (home / "config.json").write_text(json.dumps({
                    "connection": {"provider": "ollama-local", "model": "fixture", "providers": {
                        "ollama-local": {"request_compression": "off", "base_url": f"http://127.0.0.1:{server.server_port}"},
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
                    assert "sandbox-boundaries-verified" in report["output"], report["output"]
                    assert all(not event.get("error") for event in report["tool_calls"]), report["tool_calls"]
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
    print("Eirene read-only and workspace-write sandbox boundaries passed")


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
