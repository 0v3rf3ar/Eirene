#!/usr/bin/env python3
"""Exercise eirene's HTTP adapters offline through the real headless tool loop."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

PROVIDERS = (
    "ollama-local", "ollama", "chatgpt", "chatgpt-plan", "custom-openai",
    "anthropic", "custom-anthropic", "deepseek", "minimax", "alibaba", "zai", "zai-coding", "kimi", "perplexity",
    "gemini", "xai", "omniroute", "huggingface", "openrouter",
)


def emit(event):
    print("data:", json.dumps(event), end="\n\n")


def respond(body, step):
    args = {"path": "example.txt"}
    name = "read"
    text = "verified" if step == 2 else ""
    if step == 1 and os.environ.get("FIXTURE_CASE") == "truncated":
        # The call looks executable but the provider marked the response incomplete.
        emit({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "partial", "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)}}]}, "finish_reason": "length"}]})
    elif "input" in body:
        item = {"type": "function_call", "name": name, "arguments": json.dumps(args), "call_id": "c1"}
        if text:
            emit({"type": "response.output_text.delta", "delta": text})
        emit({"type": "response.completed", "response": {
            "status": "completed", "output": [item] if step == 0 else [],
        }})
    elif "contents" in body:
        part = {"functionCall": {"name": name, "args": args}} if step == 0 else {"text": text}
        emit({"candidates": [{"content": {"parts": [part]}, "finishReason": "STOP"}]})
    elif "input_schema" in body["tools"][0]:
        if step == 0:
            emit({"type": "content_block_start", "index": 0, "content_block": {
                "type": "tool_use", "name": name, "input": args, "id": "c1",
            }})
        elif text:
            emit({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}})
        emit({"type": "message_stop"})
    elif os.environ["FIXTURE_PROVIDER"] in ("ollama", "ollama-local"):
        message = {"content": text}
        if step == 0:
            message["tool_calls"] = [{"function": {"name": name, "arguments": args}}]
        print(json.dumps({"done": True, "message": message}))
    else:
        delta = {"content": text}
        if step == 0:
            delta["tool_calls"] = [{"index": 0, "id": "c1", "type": "function",
                                    "function": {"name": name, "arguments": json.dumps(args)}}]
        emit({"choices": [{"delta": delta, "finish_reason": "tool_calls" if step == 0 else "stop"}]})


def curl():
    raw = sys.stdin.read()
    if not raw:
        print("{}")
    else:
        if raw.startswith("{"):
            body = json.loads(raw)
        else:
            fields = dict(line.split(" = ", 1) for line in raw.splitlines() if " = " in line)
            if "data-binary" not in fields:
                print("{}\nHTTP_STATUS=200")
                return
            body = json.loads(json.loads(fields["data-binary"]))
        if set(body) <= {"model","name","verbose"}:
            print("{}\nHTTP_STATUS=200")
            return
        state = Path(os.environ["EIRENE_HOME"]) / "requests"
        step = int(state.read_text()) if state.exists() else 0
        state.write_text(str(step + 1))
        assert "You are Eirene" in str(body) and "read" in str(body) and "read_file" not in str(body)
        if os.environ.get("FIXTURE_CASE") in ("startup", "unresolved"):
            assert step < 6
            action = None
            if step == 0:
                action = ("write", {"path":"widget.qml", "content":"fixture"})
            elif step == 1 and os.environ["FIXTURE_CASE"] == "unresolved":
                # A filtered launch lost its INFO header and reported the pipeline's success.
                action = ("shell", {"command": "qs() { printf 'ERROR: Failed to load configuration\nERROR: caused by No PanelWindow backend loaded.\n'; }; qs -p widget.qml; echo exit: $?"})
            elif step == 1:
                action = ("shell", {"command":"printf 'INFO: Launching config: widget.qml\nERROR: Failed to load configuration\nERROR: caused by unknown property\n'"})
            elif step == 2:
                assert "Runtime load failed" in str(body)
                action = ("shell", {"command":"printf 'lint OK'"})
            elif step == 4:
                assert "eirene verification" in str(body["messages"][-1])
                if os.environ["FIXTURE_CASE"] == "startup":
                    action = ("shell", {"command":"printf 'INFO: Launching config: widget.qml\nINFO: Configuration Loaded\n'"})
            delta = {"content":"verified"}
            if action:
                delta = {"tool_calls":[{"index":0,"id":f"c{step}","type":"function",
                         "function":{"name":action[0],"arguments":json.dumps(action[1])}}]}
            emit({"choices":[{"delta":delta,"finish_reason":"tool_calls" if action else "stop"}]})
            print("HTTP_STATUS=200", end="")
            return
        if os.environ.get("FIXTURE_CASE") == "long":
            assert step <= 70 and "inspect example.txt" in str(body)
            if step > 0:
                assert f"evidence-{step}!" in str(body)
            if step >= 20:
                assert "Earlier tool activity" not in str(body)
                assert "evidence-1!" in str(body)
                assert len([row for row in body["messages"] if row["role"] == "tool"]) == step
            delta = {"content":"verified"}
            if step < 70:
                args = {"path":"example.txt","offset":step+1,"limit":1}
                delta = {"tool_calls":[{"index":0,"id":f"c{step}","type":"function",
                         "function":{"name":"read","arguments":json.dumps(args)}}]}
            emit({"choices":[{"delta":delta,"finish_reason":"stop" if step == 70 else "tool_calls"}]})
            print("HTTP_STATUS=200", end="")
            return
        if step > 0:
            assert "file evidence" in str(body)
        if step == 2:
            assert "Continue the original request" in str(body)
        assert step <= 2
        respond(body, step)
    print("HTTP_STATUS=200", end="")


def check(binary, provider, case='empty'):
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        work = root / "work"
        root = root / "data"
        root.mkdir()
        work.mkdir()
        (work / "example.txt").write_text("file evidence")
        if case == "long":
            (work / "example.txt").write_text("".join(f"evidence-{i}!" + "x"*3000 + "\n" for i in range(1,71)))
        fixture = root / "curl"
        fixture.write_text(f"#!{sys.executable}\n" + Path(__file__).read_text().split("\n", 1)[1])
        fixture.chmod(0o755)
        settings = {"api_key": "fixture-local-key", "request_compression": "off"}
        if provider.startswith("custom-") or provider == "omniroute":
            settings["base_url"] = "http://127.0.0.1:8123"
        (root / "config.json").write_text(json.dumps({"connection": {
            "provider": provider, "model": "fixture", "providers": {provider: settings},
        }}))
        if provider == "chatgpt-plan":
            (root / "chatgpt").mkdir()
            (root / "chatgpt/auth.json").write_text(json.dumps({"active": "fixture", "accounts": {
                "fixture": {"client_id": "fixture", "access_token": "fixture-local-key",
                            "refresh_token": "fixture-refresh", "expires_at": 4102444800,
                            "scopes": ["resource.invoke", "chatgpt.tokens.use.direct"]},
            }}))
        env = dict(PATH=str(root), HOME=temp, EIRENE_HOME=str(root), FIXTURE_PROVIDER=provider, FIXTURE_CASE=case)
        limit = "1" if case == "limit" else "4"
        limits = [] if case == "long" else ["--max-steps", limit]
        options = ["--tools", "read", *limits]
        if case in ("startup","unresolved"):
            options = ["--tools","read,edit,commands","--mode","auto","--access","full-access","--max-steps","8"]
        result = subprocess.run([binary, "--json", *options, "-p", "inspect example.txt"],
                                cwd=work, env=env, capture_output=True, text=True, timeout=15)
        if case in ("startup","unresolved"):
            report = json.loads(result.stdout)
            assert report["tool_calls"][1]["is_error"], report
            assert report["output"].strip() == ("" if case=="unresolved" else "verified"), report
            if case == "unresolved":
                assert result.returncode and "Startup remains unverified" in result.stderr, result
                assert (root / "requests").read_text() == "5"
            else:
                assert result.returncode == 0 and report["status"] == "completed", report
                assert (root / "requests").read_text() == "6"
            return
        if case == "limit":
            assert result.returncode == 6 and json.loads(result.stdout)["status"]=="incomplete"
            assert "round limit reached" in result.stderr.lower()
            assert (root / "requests").read_text() == "1"
            session, = (root / "sessions").glob("*.jsonl")
            records = [json.loads(line) for line in session.read_text().splitlines()]
            assert records[-1]["status"] == "incomplete"
            assert sum(row["t"] == "tool_result" for row in records) == 1
            return
        assert result.returncode == 0, (result.stderr, result.stdout[:250])
        report = json.loads(result.stdout)
        assert report["output"].strip() == "verified", report
        if case == "long":
            assert len(report["tool_calls"]) == 70
            assert (root / "requests").read_text() == "71"
            return
        assert len(report["tool_calls"]) == 1
        assert (root / "requests").read_text() == "3"


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "curl":
        curl()
    else:
        for provider in PROVIDERS:
            check(Path(sys.argv[1]).resolve(), provider)
            print(provider, "passed")
        for case in ("truncated", "limit", "long", "startup", "unresolved"):
            if os.name == "nt" and case in ("startup","unresolved"):
                continue
            check(Path(sys.argv[1]).resolve(), "custom-openai", case)
            print(case, "passed")
