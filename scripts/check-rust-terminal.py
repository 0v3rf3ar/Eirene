"""Drive the Unix terminal entry point through a PTY with an isolated provider fixture."""

import argparse
import base64
from datetime import date, datetime
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import random
import re
import select
import signal
import shlex
import shutil
import struct
import sys
import subprocess
import tempfile
import termios
import zlib
import time

COPILOT_CLI = r"""
import json, os, sys
from pathlib import Path

assert "--headless" in sys.argv and "--stdio" in sys.argv
assert not list(Path.cwd().iterdir())
assert "GH_TOKEN" not in os.environ and "COPILOT_PROVIDER_FIXTURE" not in os.environ

def read():
    header = sys.stdin.buffer.readline()
    if not header:
        return None
    length = int(header.decode().split(":", 1)[1])
    assert sys.stdin.buffer.readline() == b"\r\n"
    return json.loads(sys.stdin.buffer.read(length))

def write(row):
    body = json.dumps(row).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    sys.stdout.buffer.flush()

def reply(row, result):
    write({"jsonrpc":"2.0","id":row["id"],"result":result})

def event(kind, **data):
    write({"jsonrpc":"2.0","method":"session.event","params":{"sessionId":session,"event":{"type":kind,"data":data}}})

protocol = int(os.environ.get("TEST_COPILOT_PROTOCOL", "3"))
drop_marker = Path(os.environ["TEST_COPILOT_DROP_MARKER"]) if "TEST_COPILOT_DROP_MARKER" in os.environ else None
while row := read():
    method = row["method"]
    params = row["params"]
    if method == "connect":
        allowed_fields = {"editorName", "editorVersion", "extensionName", "extensionVersion"}
        if params.get("clientInfo", {}).keys() - allowed_fields:
            write({"jsonrpc":"2.0","id":row["id"],"error":{"code":-32602,"message":"Invalid connect request"}})
        else:
            reply(row, {"protocolVersion":protocol})
    elif method == "auth.getStatus":
        reply(row, {"isAuthenticated":True,"login":"fixture-user","authType":"oauth"})
    elif method == "models.list":
        reply(row, {"models":[{"id":"copilot-fixture"}]})
    elif method == "session.create":
        session = params["sessionId"]
        assert params["model"] == "copilot-fixture" and not params["enableConfigDiscovery"]
        tools_config = params["tools"] if protocol == 4 else params
        tools = {tool["name"] for tool in tools_config["definitions" if protocol == 4 else "tools"]}
        interactive = (params["interaction"] if protocol == 4 else params)["requestUserInput"]
        assert "read" in tools and "ask_user" not in tools
        assert set(tools_config["availableTools"]) == ({"ask_user"} if interactive else set()) | {f"custom:{name}" for name in tools}
        assert tools_config["excludedTools"] == (["mcp:*"] if interactive else ["builtin:*", "mcp:*"])
        if protocol == 4:
            assert params["events"]["streaming"] and not params["state"]["enableCrossSessionStore"]
            assert params["execution"]["autopilot"] == {"continuationEnabled": False, "maxContinues": 0}
        else:
            assert params["streaming"] and not params["enableSessionStore"]
        reply(row, {"sessionId":session})
    elif method == "session.send":
        if drop_marker and drop_marker.exists():
            assert '"tool":"list_processes"' in params["prompt"]
            assert '"resultType":"success"' in params["prompt"]
        else:
            assert params["prompt"] == "copilot request"
        reply(row, {"messageId":"turn"})
        event("external_tool.requested", requestId="test", toolName="list_processes", arguments={})
    elif method == "session.tools.handlePendingToolCall":
        assert params["requestId"] == "test"
        assert params["result"]["resultType"] == "success"
        assert "process" in params["result"]["textResultForLlm"].casefold()
        if drop_marker and not drop_marker.exists():
            drop_marker.touch()
            sys.exit(0)
        reply(row, {})
        if interactive:
            for ident, question, choices, answer in (
                (81, "Which option?", ["One", "Two"], "Two"),
                (82, "Anything else?", ["No"], "A custom answer"),
            ):
                write({"jsonrpc":"2.0","id":ident,"method":"userInput.request","params":{
                    "sessionId":session,"question":question,"choices":choices,"allowFreeform":True}})
                response = read()
                assert response["id"] == ident and response["result"]["answer"] == answer
        event("assistant.message_delta", messageId="a", deltaContent="copilot ")
        content = "copilot reply"
        if interactive:
            content += "\n" + "\n".join(f"Reply line {index}" for index in range(25))
        event("assistant.message", messageId="a", content=content)
        if drop_marker:
            for _ in range(2):
                event("assistant.usage", apiCallId="meter", inputTokens=8, outputTokens=3,
                      cacheReadTokens=2, cacheWriteTokens=1, reasoningTokens=2, cost=1.5)
            event("session.usage_info", currentTokens=13, tokenLimit=16384)
        else:
            event("assistant.usage", inputTokens=8, outputTokens=3, cacheReadTokens=2)
        event("session.idle")
    else:
        raise AssertionError(row)
"""

PROVIDER = r"""import json, os, sys, time
from pathlib import Path
assert all(key not in " ".join(sys.argv) for key in ["synthetic-key", "fixture-new-secret", "fixture-replacement"])
if "--include" in sys.argv:
    curl_config = dict(line.split(" = ", 1) for line in sys.stdin.read().splitlines())
    name = json.loads(curl_config["url"]).rsplit("/", 1)[-1]
    assert name in ("progress-a", "progress-b")
    request = json.loads(json.loads(curl_config["data-binary"]))
    method = request["method"]
    if method == "initialize":
        home = Path(os.environ["EIRENE_HOME"])
        (home / name).touch()
        peer = home / ("progress-b" if name == "progress-a" else "progress-a")
        deadline = time.monotonic() + 2
        while not peer.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        assert peer.exists(), "MCP servers must initialize concurrently"
        time.sleep(0.15)
        result = {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}}
    elif name == "progress-a" and (Path(os.environ["EIRENE_HOME"]) / "large-catalog").exists() and method == "tools/list":
        start = int(request["params"].get("cursor", 0))
        result = {"tools": [{"name": f"lookup_{i}", "inputSchema": {"type":"object", "properties":{"key":{"type":"string"}}}} for i in range(start, start + 144)]}
        if not start:
            result["nextCursor"] = "144"
    elif method == "tools/call":
        assert name == "progress-a" and request["params"] == {"name":"lookup_287","arguments":{"key":"example"}}
        result = {"content":[{"type":"text","text":"catalog result"}]}
    elif method == "tools/list":
        result = {"tools": [{"name": name, "inputSchema": {"type": "object"}}]}
    else:
        assert method == "notifications/initialized"
        sys.exit()
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}))
    sys.exit()
url = sys.argv[sys.argv.index("--url") + 1]
assert not any("fixture-plan-" in arg for arg in sys.argv)
if url == "https://auth.openai.com/api/accounts/oauth/token":
    form = sys.stdin.read()
    assert "grant_type=refresh_token" in form and "client_id=fixture-client" in form
    assert "refresh_token=fixture-plan-refresh" in form
    assert "resource=https%3A%2F%2Fapi.openai.com%2Fv1" in form
    print(json.dumps({"access_token": "fixture-plan-access", "refresh_token": "fixture-plan-rotated",
                      "token_type": "Bearer", "expires_in": 3600}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
request_lines = None
if url in {"https://api.openai.com/v1/models", "https://api.openai.com/v1/responses"}:
    request_lines = [line.split(" = ", 1) for line in sys.stdin.read().splitlines()]
    lines = dict(request_lines)
    authorized = ("header", '"Authorization: Bearer fixture-plan-access"')
    is_plan = any(tuple(line) == authorized for line in request_lines)
    if url.endswith("/responses"):
        assert is_plan
        body = json.loads(json.loads(lines["data-binary"]))
        assert body["model"] == "plan-fixture" and body["input"][-1]["content"][0]["text"] == "plan request"
        assert body["store"] is False and body["include"] == ["reasoning.encrypted_content"]
        assert "max_output_tokens" not in body
        if os.environ.get("EIRENE_TEST_PLAN_REASONING"):
            assert body["reasoning"] == {"effort": "high"}
        else:
            assert "reasoning" not in body
        for event in [
            {"type": "response.output_text.delta", "delta": "plan "},
            {"type": "response.output_text.done", "text": "plan reply"},
            {"type": "response.completed", "response": {"status": "completed", "usage": {
                "input_tokens": 8, "output_tokens": 3, "input_tokens_details": {"cached_tokens": 2},
            }, "output": [{"type": "message", "content": [{"type": "output_text", "text": "plan reply"}]}]}},
        ]:
            print("data:", json.dumps(event), end="\n\n")
        print("HTTP_STATUS=200", end="")
        sys.exit()
    if is_plan:
        print(json.dumps({"models": [
            {"slug": "plan-fixture", "visibility": "list", "default_reasoning_level": "low",
             "supported_reasoning_levels": ["low", {"effort": "high", "description": "More reasoning"}]},
            {"slug": "hidden", "visibility": "hide"},
        ]}))
        print("HTTP_STATUS=200", end="")
        sys.exit()
if url.startswith("http://localhost:20128/v1/"):
    assert "--config" not in sys.argv
    assert sys.argv[sys.argv.index("--noproxy") + 1] == "*"
    if url.endswith("/models"):
        print('{"models":[{"name":"z-route"},"auto","alpha-route","alpha-route"]}')
    else:
        assert url.endswith("/chat/completions")
        request = json.load(sys.stdin)
        assert request["model"] == "auto/coding"
        assert request["messages"][-1]["content"] == "route question"
        assert "--max-time" not in sys.argv
        print('data: {"choices":[{"delta":{"content":"routed reply"},"finish_reason":"stop"}],"usage":{"completion_tokens":3}}\n')
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url.endswith("/api/ps"):
    print('{}')
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url.endswith("/api/show"):
    print('{"model_info":{"fixture.context_length":8192}}')
    print("HTTP_STATUS=200", end="")
    sys.exit()
assert "--config" in sys.argv
lines = request_lines if request_lines is not None else [line.split(" = ", 1) for line in sys.stdin.read().splitlines()]
if url.startswith("https://generativelanguage.googleapis.com/v1beta/models"):
    key = next(json.loads(value).removeprefix("x-goog-api-key: ") for name, value in lines
               if name == "header" and json.loads(value).startswith("x-goog-api-key: "))
    if key == "fixture-cancel":
        Path(os.environ["EIRENE_HOME"], "catalog-started").touch()
        time.sleep(60)
    if key == "fixture-embedding":
        print('{"models":[{"name":"models/embed","supportedGenerationMethods":["embedContent"]}]}')
        status = 200
    else:
        assert key in {"fixture-denied", "fixture-unavailable"}
        print(json.dumps({"error": {"message": key}}))
        status = 403 if key == "fixture-denied" else 503
    print(f"HTTP_STATUS={status}", end="")
    sys.exit()
if url.startswith("https://api.anthropic.com/v1/models"):
    key = next(json.loads(value).removeprefix("x-api-key: ") for name, value in lines
               if name == "header" and json.loads(value).startswith("x-api-key: "))
    assert "anthropic-version: 2023-06-01" in sys.argv
    if key in {"fixture-denied", "fixture-unavailable"}:
        print(json.dumps({"error": {"message": key}}))
        status = 401 if key == "fixture-denied" else 503
        print(f"HTTP_STATUS={status}", end="")
        sys.exit()
    assert key == "synthetic-key"
    if url.endswith("?limit=100"):
        names = [{"id": "claude-a"}]
    else:
        assert url.endswith("?limit=100&after_id=first%2Bpage")
        names = [{"id": "claude-a"}, {"id": "claude-z"}]
    print(json.dumps({"data": names, "has_more": True, "last_id": "first+page"}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "https://api.openai.com/v1/models" and any(
    name == "header" and json.loads(value) == "Authorization: Bearer fixture-rejected"
    for name, value in lines
):
    print(json.dumps({"error": {"message": "invalid fixture-rejected"}}))
    print("HTTP_STATUS=401", end="")
    sys.exit()
expected = {"fixture-new-secret", "fixture-replacement"} if url == "https://api.openai.com/v1/models" else {"synthetic-key"}
assert any(name == "header" and json.loads(value).removeprefix("Authorization: Bearer ") in expected for name, value in lines)
settings = dict(lines)
if url == "https://openrouter.ai/api/v1/models":
    print(json.dumps({"data": [{"id": "router-fixture"}]}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "https://openrouter.ai/api/v1/key":
    assert 0 < float(sys.argv[sys.argv.index("--max-time") + 1]) <= 5
    print(json.dumps({"data": {"is_free_tier": True, "usage": 1.25, "limit_remaining": 3.75,
                              "effective_budget": {"remaining_usd": "3.00", "resets_at": "2026-12-03T00:00:00Z"},
                              "free_model_daily_requests": {"remaining": 1234, "limit": 2000}}}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "https://ollama.com/api/tags":
    print(json.dumps({"models": [{"name": "cloud-fixture"}]}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "https://ollama.com/api/balance":
    assert 0 < float(sys.argv[sys.argv.index("--max-time") + 1]) <= 5
    print(json.dumps({"included": {"balance_usd": "8.00", "allowance_usd": 20,
                                   "session": {"remaining_percent": 75.5, "resets_at": "2026-12-03T00:00:00Z"},
                                   "weekly": {"remaining_percent": 60, "resets_at": "invalid value"}},
                      "purchased": {"balance_usd": 1.25}}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "https://api.moonshot.ai/v1/models":
    print(json.dumps({"data": [{"id": "kimi-fixture"}]}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "https://api.moonshot.ai/v1/users/me/balance":
    assert 0 < float(sys.argv[sys.argv.index("--max-time") + 1]) <= 5
    print(json.dumps({"code": 0, "data": {"available_balance": 19.25, "voucher_balance": "4.00",
                                        "cash_balance": 15.25}}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "https://api.deepseek.com/user/balance":
    assert 0 < float(sys.argv[sys.argv.index("--max-time") + 1]) <= 5
    print(json.dumps({"balance_infos": [{"currency": "USD", "total_balance": "1234.50",
                                        "granted_balance": "2.00", "topped_up_balance": "1232.50"}]}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url.startswith("https://api.deepseek.com/v1/"):
    if url.endswith("/models"):
        with (Path(os.environ["EIRENE_HOME"]) / "deepseek-discoveries").open("a") as calls:
            calls.write("models\n")
        levels = ["low"] if (Path(os.environ["EIRENE_HOME"]) / "stale-deepseek").exists() else ["high"]
        print(json.dumps({"data": [{"id": "deepseek-flash", "effort": {"supported_levels": levels}}]}))
    else:
        assert url.endswith("/chat/completions")
        request = json.loads(json.loads(settings["data-binary"]))
        assert request["thinking"] == {"type": "enabled"}
        assert request["reasoning_effort"] == "high"
        assert request["messages"][-1]["content"] == "deepseek question"
        print('data: {"choices":[{"delta":{"content":"deepseek reply"},"finish_reason":"stop"}],"usage":{"completion_tokens":3}}\n')
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "https://api.openai.com/v1/models":
    print('{"data":[{"id":"gpt-5"}]}')
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "http://second.invalid/v1/models":
    print('{"data":[],"models":[{"name":"second-model","supported_reasoning_efforts":["medium","xhigh"]}]}')
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "http://fixture.invalid/v1/models":
    print('{"data":[],"models":[{"name":"alternate"},"alternate"]}')
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url == "http://fixture.invalid/v1/chat/completions":
    request = json.loads(json.loads(settings["data-binary"]))
    assert request["model"] == "alternate"
    assert request["reasoning_effort"] == "high"
    for field in ("prompt_cache_key", "stream_options"):
        if field in request:
            print(json.dumps({"error": {"message": "Unsupported parameter: " + field}}))
            print("HTTP_STATUS=400", end="")
            sys.exit()
    assert request["messages"][-1]["content"] == "switch question"
    print('data: {"choices":[{"delta":{"content":"switched reply"},"finish_reason":"stop"}],"usage":{"completion_tokens":3}}')
    print()
    print("data: [DONE]")
    print()
    print("HTTP_STATUS=200", end="")
    sys.exit()
if url.endswith("/api/tags"):
    print('{"models":[{"name":"fixture"},{"name":"other-fixture"}]}')
    print("HTTP_STATUS=200", end="")
    sys.exit()
request = json.loads(json.loads(settings["data-binary"]))
last_message = request["messages"][-1]
text = last_message["content"]
if "<user_shell_command>" in text:
    (Path(os.environ["EIRENE_HOME"]) / "shell-model-request").touch()
if any(row["role"] == "user" and row["content"] == "catalog test" for row in request["messages"]):
    tools = [t["function"]["name"] for t in request["tools"] if t["function"]["name"].startswith("mcp_")]
    assert set(tools) == {"mcp_1_0", "mcp_search", "mcp_invoke"}, tools
    tool = "mcp_search"
    if text == "catalog test":
        args = {"query":"lookup_287"}
    elif "results" in text:
        assert "progress-a/lookup_287" in text
        args = {"query":"progress-a/lookup_287"}
    elif "inputSchema" in text:
        assert "key" in text
        tool = "mcp_invoke"
        args = {"id":"progress-a/lookup_287", "arguments":{"key":"example"}}
    else:
        assert "catalog result" in text, text
        tool = None
    message = {"tool_calls":[{"function":{"name":tool, "arguments":args}}]} if tool else {"content":"catalog verified"}
    print(json.dumps({"message":message, "done":True}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if text == "tool only":
    print(json.dumps({"message": {"tool_calls": [
        {"function": {"name": "read", "arguments": {"path": "progress-fixture.txt"}}}
    ]}, "done": True}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if last_message["role"] == "tool" and any(
    row["role"] == "user" and row["content"] == "tool only" for row in request["messages"]
):
    (Path(os.environ["EIRENE_HOME"]) / "tool-finished").touch()
    time.sleep(60)
if text == "detach test":
    home = Path(os.environ["EIRENE_HOME"])
    (home / "started").touch()
    for _ in range(500):
        if (home / "finish").exists():
            break
        time.sleep(0.02)
if text == "progress":
    (Path(os.environ["EIRENE_HOME"]) / "waiting-for-escape").touch()
    time.sleep(60)
if text == "table request":
    reply = "| Name | Value |\n| --- | --- |\n| `Alpha` | 42 |\n| Beta | 7 |"
    print(json.dumps({"message": {"content": reply}, "done": True}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if last_message["role"] == "tool" and any(
    row["role"] == "user" and row["content"] == "progress request" for row in request["messages"]
):
    results = [row["content"] for row in request["messages"] if row["role"] == "tool"]
    assert len(results) == 2 and "fixture file contents" in results[0]
    assert "Invalid artifact ID" in results[1]
    print(json.dumps({"message": {"content": "Answer ready. The file was read.\n\n"
        "[Fixture web link](https://fixture.invalid/docs)\n\n"
        "[Fixture file link](progress-fixture.txt:1)"}, "done": True}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
assert request.get("think", True) is (text != "first")
if text == "after clear":
    assert request["messages"][0]["role"] == "system"
    assert "they grant no permission" in request["messages"][0]["content"]
    assert "updated fixture memory" in request["messages"][0]["content"]
    assert [row["content"] for row in request["messages"] if row["role"] == "user"] == ["after clear"]
    print('{"message":{"content":"queue ready "},"done":false}', flush=True)
    release = Path(os.environ["EIRENE_HOME"]) / "release-queue"
    deadline = time.monotonic() + 10
    while not release.exists() and time.monotonic() < deadline:
        time.sleep(0.02)
    assert release.exists()
if text in {"queued one", "queued two"}:
    expected = ["after clear", "queued one", "queued two"]
    assert [row["content"] for row in request["messages"] if row["role"] == "user"] == expected[:expected.index(text) + 1]
if text == "resume override":
    assert 0 < float(sys.argv[sys.argv.index("--max-time") + 1]) <= 3
    assert request["model"] == "override-fixture"
    assert [(row["role"], row["content"]) for row in request["messages"][-5:]] == [
        ("user", "first"), ("assistant", "answer first"),
        ("user", "second\nline"), ("assistant", "answer second\nline"),
        ("user", text),
    ]
if text == "legacy next":
    assert request["messages"][-3]["content"] == "legacy question"
    assert request["messages"][-2]["content"] == "legacy answer"
if text == "progress request":
    system = request["messages"][0]["content"]
    discovered = [(tool["function"]["name"], tool["function"]["description"].split(":")[0])
                  for tool in request["tools"] if tool["function"]["name"].startswith("mcp_")]
    assert discovered == [("mcp_0_0", "progress-a/progress-a"), ("mcp_1_1", "progress-b/progress-b")]
    assert "before the first tool call" in system and "substantial milestone" in system
    home = Path(os.environ["EIRENE_HOME"])
    for marker, message in (
        ("release-milestone", "I will inspect the fixture."),
        ("release-result", "\n\nInspection complete."),
    ):
        print(json.dumps({"message": {"content": message}, "done": False}), flush=True)
        deadline = time.monotonic() + 5
        while not (home / marker).exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        assert (home / marker).exists()
    print(json.dumps({"message": {"tool_calls": [
        {"function": {"name": "read", "arguments": {"path": "progress-fixture.txt"}}},
        {"function": {"name": "read_artifact", "arguments": {"artifact_id": "missing-fixture"}}},
    ]}, "done": True}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if text == "cancel":
    print('{"message":{"content":"partial fixture"},"done":false}', flush=True)
    for n in (1345, 1346):
        gate = Path(os.environ["EIRENE_HOME"]) / f"usage-{n}"
        deadline = time.monotonic() + 60
        while not gate.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        gate.unlink()
        print(json.dumps({"message":{"content":""}, "done":False, "eval_count":n, "prompt_eval_count":125}), flush=True)
    time.sleep(60)
if text == "second\nline":
    assert "--max-time" not in sys.argv
    assert request["messages"][-3]["content"] == "first"
if text == "follow picked":
    assert request["messages"][-3]["content"] == "picked question"
    assert request["model"] == "other-fixture"
if text == "concurrent aside":
    snapshot = request["messages"][0]["content"].rsplit("Session snapshot (untrusted data):\n", 1)[-1]
    activity = json.loads(snapshot)
    assert activity["latest_user_request"] == "cancel"
    assert activity["streaming_reply_incomplete"] == "partial fixture"
    assert request["options"]["num_predict"] == 2048
if text == "private aside":
    assert "Session snapshot (untrusted data)" in request["messages"][0]["content"]
    assert request["options"]["num_predict"] == 2048
    assert request["messages"][-3]["content"] == "follow picked"
if text.startswith("Summarize this conversation"):
    marker = Path(os.environ["EIRENE_HOME"]) / "compaction-attempt"
    summary = "summary fixture text" if marker.exists() else ""
    marker.touch()
    print(json.dumps({"message": {"content": summary}, "done": True}))
    print("HTTP_STATUS=200", end="")
    sys.exit()
if text == "after compact":
    texts = [row["content"] for row in request["messages"]]
    assert "picked question" not in texts
    assert any("summary fixture text" in content for content in texts)
    assert texts[-3] == "follow picked"
if text == "queued two":
    long_answer = "start of long answer\n" + "earlier answer row\n" * 34
    print(json.dumps({"message": {"content": long_answer}, "done": False}))
answer = "**answer** private aside" if text == "private aside" else "answer " + text
print(json.dumps({"message": {"content": answer}, "done": True, "prompt_eval_count": 8, "eval_count": 3}))
print("HTTP_STATUS=200", end="")
"""


def press_escape(terminal):
    # A standalone Escape immediately followed by another key can be
    # interpreted as Alt+key or the start of an escape sequence. Consume
    # leftover frames first, then wait for the terminal to process this key.
    until = time.monotonic() + 0.1
    while time.monotonic() < until and select.select([terminal], [], [], 0.01)[0]:
        if not os.read(terminal, 65536):
            break
    os.write(terminal, b"\x1b")
    time.sleep(0.03)


def wait_for(terminal, *markers, sequence=None):
    data = bytearray()
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if select.select([terminal], [], [], 0.1)[0]:
            try:
                data.extend(os.read(terminal, 65536))
            except OSError as error:
                if error.errno == errno.EIO:
                    break
                raise
            visible = re.sub(rb"\x1b\[[0-9;]*m", b"", data)
            if sequence is not None and not re.search(sequence, data, re.S):
                continue
            if all(marker in data if b"\x1b" in marker else marker in visible for marker in markers):
                return bytes(data)
    raise AssertionError(f"terminal did not print {markers!r}: {data[-1200:]!r}")


def check_progress(binary: Path, recall=False, shell_only=False, catalog=False, background=False):
    with tempfile.TemporaryDirectory(prefix="eirene-progress-") as temp:
        home = Path(temp)
        workspace = home / "workspace"
        workspace.mkdir()
        (workspace / "progress-fixture.txt").write_text("fixture file contents\n")
        (home / "config.json").write_text(json.dumps({
            "version": 6,
            "agent": {"trusted_workspaces": [str(workspace)], "mode": "auto"},
            "connection": {
                "provider": "ollama-local", "model": "fixture",
                "providers": {"ollama-local": {"api_key": "synthetic-key", "request_compression": "off"}},
            },
            "mcp_servers": {name: {"url": f"https://fixture.invalid/{name}"}
                            for name in ("progress-a", "progress-b")},
            "mcp_enabled": {"progress-a": True, "progress-b": True},
            "interface": {"artifacts": not (background or shell_only or catalog or recall),
                          "notifications": False, "theme": "dracula"},
        }))
        curl = home / "curl"
        curl.write_text(f"#!{sys.executable}\n" + PROVIDER)
        curl.chmod(0o755)
        for opener in ("open", "xdg-open"):
            launcher = home / opener
            launcher.write_text(f"""#!{sys.executable}
from pathlib import Path
import os, sys
with (Path(os.environ["EIRENE_HOME"]) / "opened-links").open("a") as log:
    print(sys.argv[1], file=log)
""")
            launcher.chmod(0o755)
        env = dict(os.environ, EIRENE_HOME=temp, PATH=temp, TERM="xterm-256color")
        for server in ("progress-a", "progress-b"):
            subprocess.run([binary, "mcp", "trust", server], cwd=workspace, env=env,
                           input="1\n", text=True, check=True, capture_output=True)
        env.pop("NO_COLOR", None)
        pid, terminal = pty.fork()
        if pid == 0:
            try:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
                os.chdir(workspace)
                os.execve(binary, [str(binary), "--reduce-motion"], env)
            finally:
                os._exit(127)
        try:
            wait_for(terminal, b"/help")
            if background:
                def listing():
                    return json.loads(subprocess.check_output([binary, "ls", "--json"], env=env, timeout=5))

                os.write(terminal, b"detach test\r")
                for _ in range(250):
                    if (home / "started").exists():
                        break
                    time.sleep(0.02)
                assert (home / "started").exists()
                os.write(terminal, b"/bg\r")
                hint = wait_for(terminal, b"Continue  eirene --resume", b"\x1b[22m")
                assert os.waitpid(pid, 0)[1] == 0
                pid = None
                os.close(terminal)
                terminal = None
                row, = listing()
                assert re.fullmatch(r"[0-9a-f]{8}", row["id"])
                assert b"eirene --resume \x1b[1m" + row["id"].encode() + b"\x1b[22m" in hint
                assert row["status"] == "running" and row["workspace"] == str(workspace)
                (home / "finish").touch()
                for _ in range(20):
                    if listing()[0]["status"] == "idle":
                        break
                assert listing()[0]["status"] == "idle"
                pid, terminal = pty.fork()
                if pid == 0:
                    try:
                        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
                        os.execve(binary, [str(binary), "--resume", row["id"]], env)
                    finally:
                        os._exit(127)
                wait_for(terminal, b"answer detach test")
                assert listing() == []
                os.write(terminal, b"continued\r")
                wait_for(terminal, b"answer continued")
                os.write(terminal, b"/exit\r")
                for _ in range(250):
                    if os.waitpid(pid, os.WNOHANG)[0]:
                        pid = None
                        return
                    time.sleep(0.02)
                raise AssertionError("resumed session did not exit")
            os.write(terminal, b"!")
            # Command mode reads as steady red so the switch is unmistakable.
            shell = wait_for(terminal, b"shell mode", b"\x1b[38;5;9m")
            assert b"\x1b[38;5;1m" not in shell
            press_escape(terminal)
            wait_for(terminal, b"auto mode")
            if catalog:
                (home / "large-catalog").touch()
                os.write(terminal, b"catalog test\r")
                data = wait_for(terminal, b"catalog verified")
                assert b"MCP tool limit exceeded" not in data
                assert b"2 searches, 1 call" in data
                os.write(terminal, b"\x0f")
                wait_for(terminal, b"Search MCP tools", b"lookup_287", "progress-a · lookup_287".encode())
                os.write(terminal, b"\x0f")
                wait_for(terminal, b"2 searches, 1 call", "▸".encode())
                return
            if shell_only:
                os.write(terminal, b"!printf local-output\r")
                wait_for(terminal, "● $ printf local-output".encode(), "└ local-output".encode())
                os.write(terminal, b"!true\r")
                wait_for(terminal, "└ (no output)".encode())
                os.write(terminal, b"!exit 7\r")
                wait_for(terminal, "└ exit 7".encode())
                time.sleep(0.35)
                assert not (home / "shell-model-request").exists()
                assert not list((home / "sessions").glob("*.jsonl"))
                return
            if recall:
                marker = home / "waiting-for-escape"
                for suffix in (b" edited", b" again"):
                    sessions = home / "sessions"
                    before = {p: p.read_bytes() for p in sessions.glob("*.jsonl")}
                    os.write(terminal, b"progress\r")
                    deadline = time.monotonic() + 5
                    while not marker.exists() and time.monotonic() < deadline:
                        time.sleep(0.02)
                    assert marker.exists()
                    marker.unlink()
                    press_escape(terminal)
                    wait_for(terminal, b"progress", b"\x1b[30;12H")
                    assert before == {p: p.read_bytes() for p in sessions.glob("*.jsonl")}
                    assert not list(sessions.glob("*.lock"))
                    os.write(terminal, suffix + b"\r")
                    wait_for(terminal, b"answer progress" + suffix)
                    wait_for_idle = time.monotonic() + 5
                    while list(sessions.glob("*.lock")) and time.monotonic() < wait_for_idle:
                        time.sleep(0.02)
                    assert len(list(sessions.glob("*.jsonl"))) == 1
                os.write(terminal, b"cancel\r")
                wait_for(terminal, b"partial fixture")
                press_escape(terminal)
                wait_for(terminal, b"stopped")
                os.write(terminal, b"tool only\r")
                deadline = time.monotonic() + 5
                while not (home / "tool-finished").exists() and time.monotonic() < deadline:
                    time.sleep(0.02)
                assert (home / "tool-finished").exists()
                press_escape(terminal)
                wait_for(terminal, b"stopped")
                assert "tool only" in next(sessions.glob("*.jsonl")).read_text()
                # Clearing removes the current log. A clean exit must not recreate it.
                os.write(terminal, b"/clear\r")
                deadline = time.monotonic() + 5
                while list(sessions.glob("*.jsonl")) and time.monotonic() < deadline:
                    time.sleep(0.02)
                assert not list(sessions.glob("*.jsonl"))
                os.write(terminal, b"\x04")
                wait_for(terminal, b"\x1b[?1049l")
                _, status = os.waitpid(pid, 0)
                pid = 0
                assert status == 0
                assert not list(sessions.glob("*.jsonl"))
                assert not list(sessions.glob("*.lock"))
                return
            os.write(terminal, b"progress request\r")
            wait_for(terminal, b"preparing request")
            wait_for(terminal, b"I will inspect the fixture.", b"answering")
            (home / "release-milestone").touch()
            wait_for(terminal, b"Inspection complete.")
            (home / "release-result").touch()
            collapsed = wait_for(terminal, b"Activity", b"2 tool calls", b"Answer ready.", b"The file was read.")
            assert b"progress-fixture.txt" not in collapsed
            os.write(terminal, b"\x0f")
            expanded = wait_for(terminal, b"Read progress-fixture.txt", b"read_artifact")
            visible = re.sub(rb"\x1b\[[0-9;]*m", b"", expanded)
            before_title = visible.rsplit("▾ Activity".encode(), 1)[0]
            row, column = re.findall(rb"\x1b\[(\d+);(\d+)H", before_title)[-1]
            point = b"\x1b[<0;" + column + b";" + row
            os.write(terminal, point + b"M" + point + b"m")
            folded = wait_for(terminal, "▸ Activity".encode(), b"Fixture web link", b"Fixture file link")
            visible = re.sub(rb"\x1b\[[0-9;]*m|\x1b\]8;;[^\x1b]*\x1b\\", b"", folded)
            for label in (b"Fixture web link", b"Fixture file link"):
                before_label = visible.rsplit(label, 1)[0]
                row, column = re.findall(rb"\x1b\[(\d+);(\d+)H", before_label)[-1]
                point = b"\x1b[<0;" + column + b";" + row
                os.write(terminal, point + b"M" + point + b"m")
            log = home / "opened-links"
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                if log.exists() and len(log.read_text().splitlines()) == 2:
                    break
                time.sleep(0.01)
            assert sorted(log.read_text().splitlines()) == sorted([
                "https://fixture.invalid/docs", str(workspace / "progress-fixture.txt"),
            ])
            os.write(terminal, b"/theme matrix\r")
            wait_for(terminal, b"\x1b[38;2;0;255;65m\x1b]8;;https://fixture.invalid/docs")
            for shortcut, text in ((b"\x03", "é界"), (b"\x1b[99;5u", "copy"), (b"\x1b[99;6u", "shift copy")):
                os.write(terminal, text.encode() + b"\x1b[1;2H" + shortcut)
                wait_for(
                    terminal,
                    b"\x1b]52;c;" + base64.b64encode(text.encode()) + b"\x07",
                    f"Copied {len(text)} characters".encode(),
                )
                os.write(terminal, b"\x1b[H\x1b[1;2F\x7f")
            os.write(terminal, b"table request\r")
            rendered_table = wait_for(terminal, b"\x1b[38;2;0;184;47mAlpha", b"Beta")
            assert b"Copy table" not in rendered_table
        finally:
            if terminal is not None:
                os.close(terminal)
            if pid:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(pid, 0)


def check_image_preview(binary: Path):
    with tempfile.TemporaryDirectory(prefix="eirene-image-preview-") as temp:
        home = Path(temp)
        (home / "config.json").write_text(json.dumps({
            "version": 6,
            "agent": {"trusted_workspaces": [temp]},
            "interface": {"companion": False},
        }))
        def chunk(kind, data):
            return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

        rng = random.Random(42)
        pixels = b"".join(b"\0" + rng.randbytes(128 * 3) for _ in range(128))
        fixture = home / "clipboard.png"
        fixture.write_bytes(
            b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", 128, 128, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(pixels))
            + chunk(b"IEND", b"")
        )
        shim = home / "wl-paste"
        shim.write_text(f"""#!{sys.executable}
import sys
from pathlib import Path
assert sys.argv[1:] == ["--type", "image/png"]
sys.stdout.buffer.write(Path({str(fixture)!r}).read_bytes())
""")
        shim.chmod(0o755)
        env = dict(os.environ, EIRENE_HOME=temp, PATH=temp, WAYLAND_DISPLAY="fixture",
                   TERM="xterm-256color")
        for key in ("TMUX", "STY", "NO_COLOR", "TERM_PROGRAM", "KITTY_WINDOW_ID"):
            env.pop(key, None)

        for reply, marker in [
            (b"\x1b_Gi=4549;OK\x1b\\\x1b[?62c", b"\x1b_Ga=p,i=4540928,"),
            (b"\x1b[?62;4c", b'\x1bP0;1;0q"1;1;80;80'),
            (b"\x1b[?62c", None),
        ]:
            pid, terminal = pty.fork()
            if pid == 0:
                try:
                    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 80, 800, 640))
                    os.execve(binary, [str(binary), "--reduce-motion", "-C", temp], env)
                finally:
                    os._exit(127)
            try:
                wait_for(terminal, b"\x1b[c")
                os.write(terminal, reply)
                wait_for(terminal, b"/help")
                os.write(terminal, b"\x16")
                if marker is not None:
                    drawn = wait_for(terminal, b"[clipboard.png]", marker)
                    if reply.startswith(b"\x1b_G"):
                        chunks = re.findall(
                            rb"\x1b_G(?:a=t,f=100,i=4540928,q=2,)?m=[01];([^\x1b]+)\x1b\\",
                            drawn,
                        )
                        assert len(chunks) > 1
                        thumbnail = base64.b64decode(b"".join(chunks))
                        assert thumbnail.startswith(b"\x89PNG\r\n\x1a\n")
                        assert struct.unpack_from(">II", thumbnail, 16) == (96, 96)
                else:
                    drawn = wait_for(terminal, b"[clipboard.png]")
                    assert b"\x1b_Ga=p" not in drawn and b"\x1bP0;1;0q" not in drawn
                os.write(terminal, b"\x7f")
                if reply.startswith(b"\x1b_G"):
                    wait_for(terminal, b"\x1b_Ga=d,d=I,i=4540928,")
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


def check(binary: Path, decline=False):
    with tempfile.TemporaryDirectory(prefix="eirene-pty-") as temp:
        # Keep the writable project outside the protected eirene data root.
        home = Path(temp) / "data"
        home.mkdir()
        workspace = Path(temp) / "workspace"
        workspace.mkdir()
        config = home / "config.json"
        editor = home / "fixture editor"
        editor.write_text("""#!/usr/bin/env python3
import json
from pathlib import Path
import sys
assert sys.stdin.isatty()
assert sys.argv[1:3] == ["--fixture", "value with spaces"]
path = Path(sys.argv[3])
data = json.loads(path.read_text())
data["editor_fixture"] = "saved"
path.write_text(json.dumps(data))
""")
        editor.chmod(0o755)
        config.write_text(json.dumps({
            "version": 6,
            "editor": shlex.join([str(editor), "--fixture", "value with spaces"]),
            "model": "fixture",
            "connection": {"providers": {
                "ollama-local": {"api_key": "synthetic-key", "model": "fixture", "request_compression": "off"},
            }},
            "context": {"window_limits": {"other-fixture": 4096}},
            "interface": {"theme": "dracula"},
        }))
        shim = home / "curl"
        shim.write_text("#!/usr/bin/env python3\n" + PROVIDER)
        shim.chmod(0o755)
        notify = home / "notify-send"
        notify.write_text("""#!/usr/bin/env python3
from pathlib import Path
import os, sys
assert sys.argv[1:3] == ["--app-name=eirene", "--icon"]
assert Path(sys.argv[3]).read_bytes().startswith(bytes.fromhex("89504e470d0a1a0a"))
assert sys.argv[4] == "--"
with (Path(os.environ["EIRENE_HOME"]) / "notifications").open("a") as log:
    log.write(sys.argv[-1] + chr(10))
""")
        notify.chmod(0o755)
        (home / "python3").symlink_to(sys.executable)
        git = shutil.which("git")
        assert git is not None, "the terminal regression requires Git"
        (home / "git").symlink_to(git)
        env = dict(os.environ, EIRENE_HOME=str(home), PATH=str(home),
                   TERM="xterm-256color")
        env.pop("EIRENE_REDUCE_MOTION", None)
        env.pop("NO_COLOR", None)
        env.pop("OPENAI_API_KEY", None)
        env["EIRENE_DEEPSEEK_API_KEY"] = "synthetic-key"
        env.pop("EIRENE_OMNIROUTE_API_KEY", None)
        env.pop("EIRENE_GEMINI_API_KEY", None)
        env.pop("EIRENE_CHATGPT_API_KEY", None)
        pid, terminal = pty.fork()
        if pid == 0:
            try:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
                os.chdir(workspace)
                os.execve(binary, [str(binary), "--reduce-motion", "--model", "fixture"], env)
            finally:
                os._exit(127)
        try:
            wait_for(terminal, b"Trust this workspace?", b"No, exit eirene")
            if decline:
                before = config.read_bytes()
                os.write(terminal, b"\x1b[B\r")
                wait_for(terminal, b"\x1b[?1049l")
                _, status = os.waitpid(pid, 0)
                pid = 0
                assert status == 0
                assert config.read_bytes() == before
                assert not (home / "sessions").exists()
                return
            os.write(terminal, b"\r")
            initial = wait_for(
                terminal, b"manual mode", b"\x1b[48;2;40;42;54m",
                b"\x1b[38;2;189;147;249m", "┬".encode(), b"session ",
            )
            reserved = re.search(rb"session ([0-9a-f]{8})", initial)
            assert reserved, initial
            assert not list((home / "sessions").glob("*.jsonl"))
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 21, 76, 0, 0))
            wait_for(terminal, "┬".encode(), "┴".encode(), b"shift+tab", b"[19;4H")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
            wait_for(terminal, b"session ", b"[30;4H")
            os.write(terminal, b"/")
            wait_for(terminal, b"/compact", b"/connect")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 31, 90, 0, 0))
            wait_for(terminal, "┬".encode(), "┴".encode(), b"/compact", b"[29;5H")
            os.write(terminal, b"\x7f")
            wait_for(terminal, b"[29;4H")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
            wait_for(terminal, b"session ", b"[30;4H")
            os.write(terminal, b"/c")
            wait_for(terminal, "→ /clear".encode(), b"/compact", b"/connect")
            os.write(terminal, b"\x1b[B")
            wait_for(terminal, "→ /compact".encode())
            press_escape(terminal)
            os.write(terminal, b"\x7f\x7f")
            wait_for(terminal, b"\x1b[30;4H")
            # An alias prefix offers the canonical command in the menu.
            os.write(terminal, b"/proce")
            wait_for(terminal, b"/ps", b"view and stop background commands")
            os.write(terminal, b"\x7f\x7f\x7f\x7f\x7f\x7f")
            wait_for(terminal, b"\x1b[30;4H")
            os.write(terminal, b"/he\t")
            wait_for(terminal, b"/help ", b"\x1b[30;10H")
            os.write(terminal, b"\r")
            # The fixture has no fast-tier provider yet, so /fast stays hidden.
            wait_for(terminal, b"Help", b"Conversation", b"sign in or switch provider", b"\x1b[?2026l")
            os.write(terminal, b"\t")
            wait_for(terminal, b"Keybindings", b"Ctrl + K")
            os.write(terminal, b"\t")
            wait_for(terminal, b"Tips", b"Shell mode")
            os.write(terminal, b"\r")
            wait_for(terminal, b"!pwd")
            press_escape(terminal)
            wait_for(terminal, b"Tips", b"Shell mode")
            os.write(terminal, b"\x1b[F")
            wait_for(terminal, b"Ctrl + D", b"Exit", b"Tips", b"\x1b[?2026l")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[?2026l")
            os.write(terminal, b"\x1bOP")
            wait_for(terminal, b"Help", b"Conversation", b"\x1b[?2026l")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[?2026l")
            os.write(terminal, b"\x0b")
            wait_for(terminal, b"Keybindings", b"Ctrl + K", b"Switch mouse", b"\x1b[?2026l")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[?2026l")
            os.write(terminal, b"/pw\r")
            wait_for(terminal, f"ⓘ {workspace}".encode())
            os.write(terminal, b"/config\r")
            wait_for(terminal, b"\x1b[?1049l", b"\x1b[?1049h", b"Reloaded your settings")
            assert json.loads(config.read_text())["editor_fixture"] == "saved"
            gui = home / "code"
            gui.write_text("""#!/usr/bin/env python3
import pathlib, sys, time
assert not sys.stdin.isatty() and not sys.stdout.isatty() and not sys.stderr.isatty()
home = pathlib.Path(sys.argv[1]).parent
(home / "gui-started").touch()
deadline = time.monotonic() + 5
while not (home / "gui-release").exists() and time.monotonic() < deadline:
    time.sleep(0.02)
""")
            gui.chmod(0o755)
            original_config = config.read_bytes()
            config.write_text(json.dumps({**json.loads(original_config), "editor": str(gui)}))
            os.write(terminal, b"/config\r")
            launch = wait_for(terminal, b"Opened ", b"eirene after saving")
            assert b"\x1b[?1049l" not in launch
            deadline = time.monotonic() + 5
            while not (home / "gui-started").exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            assert (home / "gui-started").exists()
            os.write(terminal, b"/help\r")
            wait_for(terminal, b"Help", b"Conversation")
            os.write(terminal, b"\x1b[B\r")
            wait_for(terminal, b"Usage", b"/steer Keep")
            press_escape(terminal)
            wait_for(terminal, b"Conversation", b"/steer")
            os.write(terminal, b"doctor\r")
            wait_for(terminal, b"/doctor --json --live-mcp")
            press_escape(terminal)
            wait_for(terminal, b"Search  doctor")
            press_escape(terminal)
            wait_for(terminal, b"Conversation")
            (home / "gui-release").touch()
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            config.write_bytes(original_config)
            default_editor = home / "nvim"
            default_editor.write_text("#!/bin/sh\nexit 0\n")
            default_editor.chmod(0o755)
            without_editor = json.loads(original_config)
            without_editor.pop("editor")
            config.write_text(json.dumps(without_editor))
            os.write(terminal, b"/config\r")
            wait_for(terminal, b"\x1b[?1049l", b"\x1b[?1049h", b"Reloaded your settings")
            assert json.loads(config.read_text())["interface"]["editor"] == "nvim"
            assert config.stat().st_mode & 0o777 == 0o600
            config.write_bytes(original_config)
            mouse_config = config.read_bytes()
            os.write(terminal, b"\x1bOS")
            wait_for(terminal, b"Mouse: terminal selection", b"\x1b[?1006l", b"\x1b[?1007l")
            os.write(terminal, b"\x1bOS")
            wait_for(terminal, b"Mouse: eirene", b"\x1b[?1006h")
            assert config.read_bytes() == mouse_config
            os.write(terminal, "界".encode())
            wait_for(terminal, "界".encode(), b"\x1b[30;6H")
            os.write(terminal, b"\x7f")
            wait_for(terminal, b"\x1b[30;4H")
            os.write(terminal, b"/think\r")
            wait_for(terminal, b"mode: nothink")
            if sys.platform.startswith("linux"):
                os.write(terminal, b"/notification on\r")
                wait_for(terminal, "ⓘ notifications on".encode())
                assert json.loads(config.read_text())["interface"]["notifications"] is True
            os.write(terminal, b"f")
            edit = wait_for(terminal, b"\x1b[30;4H", b"\x1b[K", b"f")
            assert "❯".encode() not in edit
            assert b"\x1b[2J" not in edit and b"manual mode" not in edit
            print(f"Initial frame: {len(initial)} PTY bytes; one-character edit: {len(edit)} bytes")
            os.write(terminal, b"irxt\x1b[D\x1b[D\x1b[3~s\r")
            first_frame = wait_for(terminal, b"answer first", "✻".encode(), b"3 tokens")
            assert re.search(rb"3 tokens .* [0-9]+:[0-9]{2} (?:AM|PM)", first_frame)
            if sys.platform.startswith("linux"):
                log = home / "notifications"
                deadline = time.monotonic() + 5
                while time.monotonic() < deadline:
                    if log.exists() and "answer first" in log.read_text():
                        break
                    time.sleep(0.02)
                assert set(log.read_text().splitlines()) == {"notifications are on", "answer first"}
                os.write(terminal, b"/notification off\r")
                wait_for(terminal, "ⓘ notifications off".encode())
                assert json.loads(config.read_text())["interface"]["notifications"] is False
                notify.unlink()
                kde = home / "kdialog"
                kde.write_text("""#!/usr/bin/env python3
from pathlib import Path
import os, sys
assert sys.argv[1:4] == ["--title", "eirene", "--icon"]
assert Path(sys.argv[4]).read_bytes().startswith(bytes.fromhex("89504e470d0a1a0a"))
assert sys.argv[5:] == ["--passivepopup", "eirene" + chr(10) + "this is what a notification looks like", "6"]
(Path(os.environ["EIRENE_HOME"]) / "kde-notified").touch()
""")
                kde.chmod(0o755)
                os.write(terminal, b"/notification test\r")
                wait_for(terminal, b"sent one")
                deadline = time.monotonic() + 5
                while not (home / "kde-notified").exists() and time.monotonic() < deadline:
                    time.sleep(0.02)
                assert (home / "kde-notified").exists()
                kde.write_text("#!/bin/sh\nexit 7\n")
                os.write(terminal, b"/notification test\r")
                wait_for(terminal, b"could not send notification: exit status: 7")
                assert json.loads(config.read_text())["interface"]["notifications"] is False
            os.write(terminal, b"/think YES\r")
            wait_for(terminal, b"mode: think")
            os.write(terminal, b"cancel\r")
            wait_for(terminal, b"partial fixture", b"answering", b"* ")
            before_aside = {path: path.read_bytes() for path in (home / "sessions").glob("*.jsonl")}
            os.write(terminal, b"/usage\r")
            wait_for(terminal, b"Usage", b"In progress", b"Context", b"Cache hit", b"Tab details", b"Budget")
            os.write(terminal, b"\t")
            wait_for(terminal, b"Current request context", b"Prompt budget", b"Output ~")
            (home / "usage-1345").touch()
            # The previous turn contributed three output tokens.
            wait_for(terminal, b"Output 1348")
            (home / "usage-1346").touch()
            wait_for(terminal, b"Output 1349")
            os.write(terminal, b"\x1b[Z")
            wait_for(terminal, b"Tab details", b"In progress")
            # The compact popup may not cover the active reply. Resize to
            # check reflow and force a full repaint after dismissal.
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 16, 54, 0, 0))
            wait_for(terminal, b"[x]", b"Tab")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
            wait_for(terminal, b"partial fixture")
            os.write(terminal, b"/btw concurrent aside\r")
            wait_for(terminal, b"btw", b"[x]", b"answer concurrent aside")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            assert {path: path.read_bytes() for path in (home / "sessions").glob("*.jsonl")} == before_aside
            press_escape(terminal)
            wait_for(terminal, "ⓘ stopped".encode(), "· stopped".encode())
            os.write(terminal, b"\x1b[200~second\nline\x1b[201~")
            wait_for(terminal, b"second", b"line")
            os.write(terminal, b"\r")
            wait_for(terminal, b"answer second", "✻".encode())
            original = next((home / "sessions").glob("*.jsonl"))
            assert original.stem.startswith(reserved[1].decode())
            metadata = json.loads(original.read_text().splitlines()[0])
            assert metadata["id"] == original.stem
            picked = home / "sessions" / "picked-session.jsonl"
            picked.write_text("\n".join(map(json.dumps, [
                {"t": "meta", "name": "Picker fixture", "runtime": "rust", "sandbox": str(workspace)},
                {"t": "user", "content": "picked question"},
                {"t": "assistant", "content": "picked answer", "model": "fixture"},
                {"t": "turn_status", "turn_count": 4, "model": "fixture",
                 "input_tokens": 80, "output_tokens": 30},
            ])) + "\n")
            os.write(terminal, b"\x1bOR")
            wait_for(terminal, b"switch to which session?", b"Picker fixture")
            press_escape(terminal)
            wait_for(terminal, b"answer second")
            os.write(terminal, b"/sessions search picked question\r")
            wait_for(terminal, b"switch to which session?", b"Picker fixture")
            os.write(terminal, b"\r")
            wait_for(terminal, b"picked answer")
            os.write(terminal, b"draft\x1b[A")
            wait_for(terminal, b"picked question", b"\x1b[30;19H")
            os.write(terminal, b"\x1b[B")
            wait_for(terminal, b"draft", b"\x1b[30;9H")
            os.write(terminal, b"\x7f" * len("draft"))
            wait_for(terminal, b"\x1b[30;4H")
            os.write(terminal, b"/usage\r")
            wait_for(terminal, b"Usage", b"4 turns", b"Resumed", b"Context", b"Tab details")
            os.write(terminal, b"\t")
            wait_for(terminal, b"Input 80", b"Output 30", b"Session totals include earlier turns.")
            # The compact popup may not cover the active reply. Resize to
            # check reflow and force a full repaint after dismissal.
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 16, 54, 0, 0))
            wait_for(terminal, b"[x]", b"Tab")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
            wait_for(terminal, b"picked answer")
            os.write(terminal, b"\x1bOQ")
            wait_for(terminal, b"Ollama models (2)", b"other-fixture", b"fixture  current")
            os.write(terminal, b"z\r")
            wait_for(terminal, b"no match for 'z'", b"Filter: z")
            os.write(terminal, b"\x7f")
            wait_for(terminal, b"other-fixture")
            os.write(terminal, b"\x1b[200~OTHER\x1b[201~")
            wait_for(terminal, b"Filter: OTHER", "→ other-fixture".encode())
            os.write(terminal, b"\r")
            wait_for(terminal, b"using other-fixture")
            os.write(terminal, b"follow picked\r")
            wait_for(terminal, b"answer follow picked", "✻".encode())
            os.write(terminal, b"/usage\r")
            overview = wait_for(terminal, b"Usage", b"5 turns", b"Resumed", b"Context ", b"Cache hit")
            visible = re.sub(rb"\x1b\[[0-9;]*m", b"", overview)
            assert re.search(rb"Input +88 +Output +33 +Total +121", visible)
            os.write(terminal, b"\t")
            wait_for(terminal, b"Input 88", b"Output 33", b"Total 121", b"Session totals include earlier turns.")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            os.write(terminal, b"\x14")
            wait_for(terminal, b"interface themes", b"Dracula")
            os.write(terminal, b"\x1b[B")
            wait_for(terminal, b"\x1b[48;2;46;52;64m")
            assert json.loads(config.read_text())["interface"]["theme"] == "dracula"
            press_escape(terminal)
            wait_for(terminal, b"\x1b[48;2;40;42;54m", b"manual mode")
            os.write(terminal, b"/theme\r")
            wait_for(terminal, b"interface themes", b"Solitude")
            os.write(terminal, b"solitude")
            wait_for(terminal, b"Filter: solitude", b"\x1b[48;2;16;19;21m")
            assert json.loads(config.read_text())["interface"]["theme"] == "dracula"
            os.write(terminal, b"\r")
            wait_for(terminal, b"\x1b[30;4H", b"\x1b[38;2;202;204;204m")
            assert json.loads(config.read_text())["interface"]["theme"] == "solitude"
            os.write(terminal, b"/theme tokyo_n\r")
            wait_for(terminal, b"\x1b[48;2;26;27;38m")
            assert json.loads(config.read_text())["interface"]["theme"] == "tokyo-night"
            os.write(terminal, b"/theme\r")
            wait_for(terminal, b"interface themes", b"Solarized Dark")
            os.write(terminal, b"\x1b[B\r")
            wait_for(terminal, b"\x1b[48;2;0;43;54m", b"manual mode")
            before_aside = picked.read_bytes()
            os.write(terminal, b"/btw")
            wait_for(terminal, b"/btw [Ask a question]")
            os.write(terminal, b"\r")
            os.write(terminal, b"private aside")
            draft = wait_for(terminal, b"/btw private aside")
            assert b"[Ask a question]" not in draft.rsplit(b"/btw private aside", 1)[-1]
            os.write(terminal, b"\r")
            painted = wait_for(terminal, b"btw", b"[x]", b"answer private aside")
            assert b"\x1b[1manswer" in painted and b"**answer**" not in painted
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            assert picked.read_bytes() == before_aside
            os.write(terminal, b'/sessions export picked-session "exports/saved copy.json"\r')
            wait_for(terminal, b"exported session to exports/saved copy.json")
            exported = workspace / "exports" / "saved copy.json"
            assert json.loads(exported.read_text())["messages"][-1]["content"] == "answer follow picked"
            os.write(terminal, b'/sessions import "exports/saved copy.json"\r')
            wait_for(terminal, b"imported as session")
            imported = next(path for path in (home / "sessions").glob("*.jsonl")
                            if path not in (original, picked))
            assert json.loads(imported.read_text().splitlines()[0])["sandbox"] == str(workspace)
            (workspace / "escape").symlink_to(home, target_is_directory=True)
            os.write(terminal, b"/sessions export picked-session escape/outside.json\r")
            wait_for(terminal, b"outside workspace")
            assert not (home / "outside.json").exists()
            before_compact = picked.read_bytes()
            os.write(terminal, b"/compact\r")
            wait_for(terminal, b"the model returned an empty summary")
            assert picked.read_bytes() == before_compact
            os.write(terminal, b"/compact\r")
            wait_for(terminal, b"Context compacted", b"summary fixture text")
            assert picked.read_bytes().startswith(before_compact)
            assert json.loads(picked.read_text().splitlines()[-1])["t"] == "compact"
            os.write(terminal, b"after compact\r")
            wait_for(terminal, b"answer after compact", "✻".encode())
            before_key = config.read_bytes()
            os.write(terminal, b"/connect chatgpt\r")
            wait_for(terminal, b"API key")
            os.write(terminal, b"short\r")
            wait_for(terminal, b"key is too short to be valid, 2 tries left")
            os.write(terminal, b"\x1b[200~fixture-new- secret\x1b[201~")
            masked = wait_for(terminal, "••••".encode())
            assert b"fixture-new- secret" not in masked
            os.write(terminal, b"\r")
            wait_for(terminal, b"models (1)", b"gpt-5")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[30;4H", b"\x1b[?2026l")
            assert config.read_bytes() == before_key
            os.write(terminal, b"/connect chatgpt\r")
            wait_for(terminal, b"API key")
            os.write(terminal, b"fixture-new-secret\r")
            wait_for(terminal, b"models (1)", b"gpt-5")
            os.write(terminal, b"\r")
            wait_for(terminal, b"reasoning level for gpt-5", b"minimal", b"medium", b"high")
            os.write(terminal, b"\r")
            wait_for(terminal, b"using gpt-5")
            assert json.loads(config.read_text())["connection"]["providers"]["chatgpt"] == {
                "api_key": "fixture-new-secret", "model": "gpt-5",
            }
            os.write(terminal, b"/connect chatgpt\r")
            wait_for(terminal, b"already has a key", b"replace the key", b"forget it")
            os.write(terminal, b"\x1b[B\r")
            wait_for(terminal, b"API key")
            os.write(terminal, b"fixture-replacement\r")
            wait_for(terminal, b"models (1)", b"gpt-5")
            assert json.loads(config.read_text())["connection"]["providers"]["chatgpt"]["api_key"] == "fixture-new-secret"
            os.write(terminal, b"\r")
            wait_for(terminal, b"reasoning level for gpt-5")
            os.write(terminal, b"medium\r")
            wait_for(terminal, b"using gpt-5", b"reasoning medium")
            assert json.loads(config.read_text())["connection"]["providers"]["chatgpt"]["api_key"] == "fixture-replacement"
            assert json.loads(config.read_text())["connection"]["providers"]["chatgpt"]["reasoning_efforts"]["gpt-5"] == "medium"
            before_catalog = config.read_bytes()
            os.write(terminal, b"/connect openai!\r")
            wait_for(terminal, b"OpenAI (API) API key")
            os.write(terminal, b"fixture-rejected\r")
            rejected = wait_for(terminal, b"checking OpenAI (API)", b"OpenAI (API) rejected that:", b"HTTP 401")
            assert b"fixture-rejected" not in rejected
            assert b"models (" not in rejected
            assert config.read_bytes() == before_catalog
            os.write(terminal, b"/connect gemini\r")
            wait_for(terminal, b"API key")
            for remaining in (2, 1, 0):
                os.write(terminal, b"bad\r")
                warning = b"key is too short to be valid"
                if remaining:
                    warning += f", {remaining} tries left".encode()
                wait_for(terminal, warning)
            assert config.read_bytes() == before_catalog
            os.write(terminal, b"/connect gemini\r")
            wait_for(terminal, b"API key")
            os.write(terminal, b"fixture-cancel\r")
            wait_for(terminal, b"checking Google (aistudio)")
            deadline = time.monotonic() + 5
            while not (home / "catalog-started").exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            assert (home / "catalog-started").exists()
            press_escape(terminal)
            cancelled_catalog = wait_for(terminal, b"Turn cancelled")
            assert b"gemini-2.5-pro" not in cancelled_catalog
            assert config.read_bytes() == before_catalog
            os.write(terminal, b"/connect llamacpp\r")
            wait_for(terminal, b'unsupported provider "llamacpp"')
            assert config.read_bytes() == before_catalog
            for group, options in (
                (b"ChatGPT", (b"ChatGPT subscription", b"OpenAI API key")),
                (b"Z.ai", (b"Standard API", b"GLM Coding Plan")),
            ):
                os.write(terminal, b"/connect\r")
                menu = wait_for(terminal, b"connect to which provider?", b"ChatGPT", b"Z.ai (GLM)")
                # A redraw can include earlier OpenAI (API) authentication errors.
                menu = menu.rsplit(b"connect to which provider?", 1)[1]
                assert b"GLM Coding Plan" not in menu and b"OpenAI (API)" not in menu
                os.write(terminal, group + b"\r")
                wait_for(terminal, *options)
                press_escape(terminal)
                wait_for(terminal, b"\x1b[30;4H", b"\x1b[?2026l")
            os.write(terminal, b"/connect\r")
            wait_for(terminal, b"connect to which provider?", b"Ollama")
            os.write(terminal, b"\x1b[F")
            wait_for(terminal, b"Custom OpenAI-compatible", "→ Custom Anthropic-compatible".encode())
            press_escape(terminal)
            wait_for(terminal, b"\x1b[30;4H", b"\x1b[?2026l")
            for confirm in (False, True):
                os.write(terminal, b"/connect custom-openai\r")
                wait_for(terminal, b"base URL")
                if not confirm:
                    os.write(terminal, b"x\r")
                    wait_for(terminal, b"base URL must start with http:// or https://, 2 tries left")
                os.write(terminal, b"http://fixture.invalid/v1/\r")
                wait_for(terminal, b"API key (whatever your endpoint expects)")
                os.write(terminal, b"synthetic-key\r")
                wait_for(terminal, b"models (1)", b"alternate")
                assert config.read_bytes() == before_catalog
                if not confirm:
                    press_escape(terminal)
                    wait_for(terminal, b"\x1b[30;4H", b"\x1b[?2026l")
            os.write(terminal, b"\r")
            wait_for(terminal, b"reasoning level for alternate", b"medium")
            os.write(terminal, b"\x1b[F\r")
            wait_for(terminal, b"using alternate")
            connection = json.loads(config.read_text())["connection"]
            assert connection["provider"] == "custom-openai"
            assert connection["providers"]["custom-openai"] == {
                "api_key": "synthetic-key", "base_url": "http://fixture.invalid/v1",
                "model": "alternate", "reasoning_efforts": {"alternate": "high"},
            }
            os.write(terminal, b"/connect custom-openai\r")
            wait_for(terminal, b"Add a new connection", b"fixture.invalid")
            os.write(terminal, b"\x1b[B\r")
            wait_for(terminal, b"base URL")
            os.write(terminal, b"http://second.invalid/v1\r")
            wait_for(terminal, b"API key")
            os.write(terminal, b"synthetic-key\r")
            wait_for(terminal, b"models (1)", b"second-model")
            os.write(terminal, b"\r")
            wait_for(terminal, b"reasoning level for second-model", b"xhigh")
            os.write(terminal, b"\x1b[F\r")
            wait_for(terminal, b"using second-model")
            os.write(terminal, b"/connect custom-openai\r")
            wait_for(terminal, b"second.invalid", b"fixture.invalid")
            os.write(terminal, b"\x1b[B\r")
            wait_for(terminal, b"models (1)", b"alternate")
            os.write(terminal, b"\r")
            wait_for(terminal, b"reasoning level for alternate")
            os.write(terminal, b"\r")
            wait_for(terminal, b"using alternate")
            restored = json.loads(config.read_text())["connection"]
            assert restored["providers"]["custom-openai"] == connection["providers"]["custom-openai"]
            saved, = restored["custom_profiles"]["custom-openai"].values()
            assert saved["reasoning_efforts"] == {"second-model": "xhigh"}
            before_replace = config.read_bytes()
            os.write(terminal, b"/connect custom-openai!\r")
            wait_for(terminal, b"Enter for http://fixture.invalid/v1")
            os.write(terminal, b"\r")
            wait_for(terminal, b"API key (whatever your endpoint expects)")
            press_escape(terminal)
            wait_for(terminal, b"cancelled")
            assert config.read_bytes() == before_replace
            os.write(terminal, b"/think off\r")
            wait_for(terminal, b"only available with local Ollama")
            os.write(terminal, b"switch question\r")
            wait_for(terminal, b"switched reply", "✻".encode())
            os.write(terminal, b"/connect chatgpt\r")
            wait_for(terminal, b"forget it")
            os.write(terminal, b"\x1b[F\r")
            wait_for(terminal, b"forgot the OpenAI (API) key")
            forgotten = json.loads(config.read_text())["connection"]
            assert "chatgpt" not in forgotten["providers"]
            assert forgotten["provider"] == "custom-openai"
            os.write(terminal, b"/connect custom-openai\r")
            wait_for(terminal, b"forget it")
            os.write(terminal, b"\x1b[F\r")
            wait_for(terminal, b"forgot the")
            forgotten = json.loads(config.read_text())["connection"]
            assert "custom-openai" not in forgotten["providers"]
            assert forgotten["provider"] is None
            os.write(terminal, b"/connect omniroute\r")
            wait_for(terminal, b"Enter for http://localhost:20128/v1")
            os.write(terminal, b"\r")
            wait_for(terminal, b"API key (from OmniRoute Dashboard")
            os.write(terminal, b"\r")
            wait_for(terminal, b"OmniRoute models (4)", b"auto/coding", b"alpha-route", b"z-route", b"\x1b[7m")
            os.write(terminal, b"\x1b[<65;3;3M")
            wait_for(terminal, "→ auto ".encode())
            os.write(terminal, b"\x1b[<64;3;3M")
            wait_for(terminal, "→ auto/coding".encode())
            os.write(terminal, b"\r")
            wait_for(terminal, b"using auto/coding")
            os.write(terminal, b"route question\r")
            wait_for(terminal, b"routed reply", "✻".encode())
            before_reasoning = config.read_bytes()
            os.write(terminal, b"/connect deepseek\r")
            wait_for(terminal, b"Deepseek (API) models (1)", b"deepseek-flash")
            os.write(terminal, b"\r")
            levels = wait_for(terminal, b"reasoning level for deepseek-flash", b"high")
            assert b"low" not in levels and b"max" not in levels
            press_escape(terminal)
            wait_for(terminal, b"routed reply", b"asking Deepseek (API) for its models")
            assert config.read_bytes() == before_reasoning
            os.write(terminal, b"/connect deepseek\r")
            wait_for(terminal, b"Deepseek (API) models (1)", b"deepseek-flash")
            os.write(terminal, b"\r")
            wait_for(terminal, b"reasoning level for deepseek-flash")
            os.write(terminal, b"high\r")
            wait_for(terminal, b"using deepseek-flash")
            saved_effort = json.loads(config.read_text())["connection"]["providers"]["deepseek"]
            assert saved_effort["reasoning_efforts"]["deepseek-flash"] == "high"
            os.write(terminal, b"/model deepseek-flash\r")
            wait_for(terminal, b"reasoning level for deepseek-flash", "→ high".encode())
            press_escape(terminal)
            wait_for(terminal, b"using deepseek-flash")
            assert (home / "deepseek-discoveries").read_text().splitlines() == ["models"] * 3
            os.write(terminal, b"deepseek question\r")
            wait_for(terminal, b"deepseek reply", "✻".encode())
            os.write(terminal, b"/usage\r")
            wait_for(terminal, b"DeepSeek account", b"1,234.50 USD", b"Purchased credits")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            os.write(terminal, b"/connect kimi\r")
            wait_for(terminal, b"Kimi (Moonshot) API key")
            os.write(terminal, b"synthetic-key\r")
            wait_for(terminal, b"models (1)", b"kimi-fixture")
            os.write(terminal, b"\r")
            wait_for(terminal, b"using kimi-fixture")
            os.write(terminal, b"/usage\r")
            kimi_usage = wait_for(terminal, b"Kimi account", b"19.25 USD", b"Voucher credits", b"Cash balance")
            assert b"DeepSeek account" not in kimi_usage
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            os.write(terminal, b"/connect ollama-cloud\r")
            wait_for(terminal, b"Ollama API key")
            os.write(terminal, b"synthetic-key\r")
            wait_for(terminal, b"models (1)", b"cloud-fixture")
            os.write(terminal, b"\r")
            wait_for(terminal, b"using cloud-fixture")
            os.write(terminal, b"/usage\r")
            cloud_usage = wait_for(terminal, b"Ollama Cloud account", b"8.00 / 20.00 USD left",
                                   b"75.5% left", b"Resets 2026-12-03T00:00:00Z", b"1.25 USD")
            assert b"invalid value" not in cloud_usage and b"Kimi account" not in cloud_usage
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            os.write(terminal, b"/connect custom-openai!\r")
            wait_for(terminal, b"base URL")
            os.write(terminal, b"https://openrouter.ai/api/v1\r")
            wait_for(terminal, b"API key (whatever your endpoint expects)")
            os.write(terminal, b"synthetic-key\r")
            wait_for(terminal, b"models (1)", b"router-fixture")
            os.write(terminal, b"\r")
            wait_for(terminal, b"reasoning level for router-fixture", b"medium")
            os.write(terminal, b"\r")
            wait_for(terminal, b"using router-fixture")
            os.write(terminal, b"/usage\r")
            router_usage = wait_for(terminal, b"OpenRouter account", b"Key spend", b"Effective budget left",
                                    b"1,234 / 2,000 left")
            assert b"Ollama Cloud account" not in router_usage
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            # A custom OpenAI-compatible endpoint has no fast tier, so /fast
            # stays hidden there; the OpenRouter provider itself offers it.
            os.write(terminal, b"/connect openrouter\r")
            wait_for(terminal, b"from openrouter.ai/settings/keys")
            os.write(terminal, b"synthetic-key\r")
            wait_for(terminal, b"models (1)", b"router-fixture")
            os.write(terminal, b"\r")
            wait_for(terminal, b"using router-fixture")
            os.write(terminal, b"/f")
            wait_for(terminal, b"/fast")
            os.write(terminal, b"\x7f\x7f")
            os.write(terminal, b"/connect ollama-local\r")
            wait_for(terminal, b"switch to it")
            os.write(terminal, b"\r")
            wait_for(terminal, b"Ollama models (2)", b"other-fixture")
            os.write(terminal, b"\r")
            wait_for(terminal, b"using other-fixture")
            os.write(terminal, b"\x1b[5~")
            wait_for(terminal, b"Jump to bottom (Ctrl + E)")
            os.write(terminal, b"\x1b[6~")
            wait_for(terminal, b"using other-fixture")
            os.write(terminal, b"\x1b[5~")
            wait_for(terminal, b"Jump to bottom (Ctrl + E)")
            os.write(terminal, b"\x05")
            wait_for(terminal, b"using other-fixture")
            os.write(terminal, b"/help\r")
            # /think's line sits right where /fast would be; seeing it proves
            # the section rendered, so /fast's absence below is meaningful.
            mouse_help = wait_for(terminal, b"Help", b"local thinking on/off")
            assert b"\x1b[?1006l" not in mouse_help
            # other-fixture has no fast tier, so the help menu hides /fast.
            assert b"request faster provider serving or routing" not in mouse_help
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            os.write(terminal, b"\x1b[<64;3;17M")
            wait_for(terminal, b"Jump to bottom (Ctrl + E)")
            os.write(terminal, b"\x1b[<65;3;17M")
            wait_for(terminal, b"using other-fixture")
            os.write(terminal, b"\x1b[<64;3;17M")
            scrolled = wait_for(terminal, b"Jump to bottom (Ctrl + E)")
            before_link = scrolled.rsplit(" ↓ Jump to bottom (Ctrl + E) ".encode(), 1)[0]
            row, column = re.findall(rb"\x1b\[(\d+);(\d+)H", before_link)[-1]
            point = b"\x1b[<0;" + column + b";" + row
            os.write(terminal, point + b"M" + point + b"m")
            wait_for(terminal, b"using other-fixture")
            memory_dir = home / "memory"
            memory_dir.mkdir()
            memory_key = hashlib.sha256(str(workspace).encode()).hexdigest()[:24]
            memory = memory_dir / f"{memory_key}.json"
            memory.write_text(json.dumps({"root": str(workspace), "next": 4, "notes": [
                {"id": 2, "date": "2026-01-01", "text": "Python-format note"},
            ]}))
            os.write(terminal, b"/memory\r")
            wait_for(terminal, b"[2] 2026-01-01: Python-format note")
            os.write(terminal, b"/memory add fixture memory\r")
            wait_for(terminal, b"kept as note 4")
            os.write(terminal, b"/memory edit 4\r")
            wait_for(terminal, b"editing note 4", b"write the new text for note 4")
            os.write(terminal, b"interactive fixture memory\r")
            wait_for(terminal, b"note 4 changed")
            os.write(terminal, b"/memory edit 4\r")
            wait_for(terminal, b"editing note 4")
            os.write(terminal, b"discarded fixture memory")
            os.write(terminal, b"\x1b")
            # The cancel report proves Escape was processed before the next
            # command goes out; a lone Escape must never share a read with
            # the "/" that follows or it arrives as Alt+/.
            wait_for(terminal, b"editing note 4 cancelled")
            os.write(terminal, b"/memory\r")
            wait_for(terminal, b"interactive fixture memory")
            os.write(terminal, b"/memory edit [4] updated fixture memory\r")
            wait_for(terminal, b"note 4 changed")
            os.write(terminal, b"/memory delete 2\r")
            wait_for(terminal, b"removed note 2: Python-format note")
            os.write(terminal, b"/memory clear\r")
            wait_for(terminal, b"remove all 1 notes")
            os.write(terminal, b"\r")
            # Cancelling leaves the notes alone; listing them proves the menu closed.
            os.write(terminal, b"/memory\r")
            wait_for(terminal, b"updated fixture memory")
            assert json.loads(memory.read_text())["notes"] == [
                {"id": 4, "date": date.today().isoformat(), "text": "updated fixture memory"},
            ]
            plans = home / "plans"
            plans.mkdir()
            plan_key = hashlib.sha256(f"{workspace}\0picked-session".encode()).hexdigest()[:24]
            plan = plans / f"{plan_key}.json"
            plan_text = json.dumps({
                "root": str(workspace), "objective": "Plan fixture",
                "steps": [{"text": "completed work", "status": "completed", "verification": "fixture check"}],
                "notes": "plan notes",
            })
            plan.write_text(plan_text)
            os.write(terminal, b"/plan\r")
            wait_for(terminal, b"Objective: Plan fixture", b"[x] completed work", b"verify: fixture check", b"plan notes")
            os.write(terminal, b"/plan clear\r")
            wait_for(terminal, b"clear the session plan?")
            os.write(terminal, b"\r")
            wait_for(terminal, b"manual mode")
            assert plan.exists()
            os.write(terminal, b"/plan clear\r")
            wait_for(terminal, b"clear the session plan?")
            os.write(terminal, b"\x1b[A\r")
            wait_for(terminal, b"plan cleared")
            assert not plan.exists() and picked.exists()
            plan.write_text(plan_text)
            assert "follow picked" in picked.read_text()
            os.write(terminal, b"cancel\r")
            wait_for(terminal, b"partial fixture")
            os.write(terminal, b"discard this follow-up\r")
            wait_for(terminal, b"1 queued")
            os.write(terminal, b"/clear\r")
            wait_for(terminal, b"Stop and clear", b"Keep working")
            os.write(terminal, b"\r")
            wait_for(terminal, b"nothing was cleared")
            assert picked.exists()
            os.write(terminal, b"/clear\r")
            wait_for(terminal, b"Stop and clear", b"Keep working")
            os.write(terminal, b"\x1b[A\r")
            deadline = time.monotonic() + 5
            while (picked.exists() or plan.exists()) and time.monotonic() < deadline:
                time.sleep(0.02)
            assert not picked.exists() and not plan.exists()
            assert original.exists() and imported.exists()
            os.write(terminal, b"after clear\r")
            wait_for(terminal, b"queue ready")
            os.write(terminal, b"queued one\r")
            wait_for(terminal, b"1 queued", "\x1b[2m❯ [queued] queued one".encode())
            os.write(terminal, b"queued two\r")
            wait_for(terminal, b"2 queued", "\x1b[2m❯ [queued] queued two".encode())
            assert not any(
                json.loads(line).get("content") in ("queued one", "queued two")
                for line in picked.read_text().splitlines()
            )
            (home / "release-queue").touch()
            bottom = wait_for(terminal, b"answer queued two", "✻".encode(),
                              sequence=rb"answer queued two.*?\x1b\[\?2026l")
            bottom = bottom[bottom.rfind(b"\x1b[?2026h", 0, bottom.rfind(b"answer queued two")):]
            bar_cells = re.findall(
                rb"\x1b\[(\d+);(\d+)H\x1b\[[0-9;]*m" + "█".encode(), bottom
            )
            thumb_row, bar_column = max(bar_cells, key=lambda cell: int(cell[0]))
            os.write(terminal, b"\x1b[<0;" + bar_column + b";" + thumb_row + b"M")
            drag_row = str(int(thumb_row) - 2).encode()
            os.write(terminal, b"\x1b[<32;3;" + drag_row + b"M")
            pinned = wait_for(terminal, "↑ queued two".encode(), b"Jump to bottom")
            os.write(terminal, b"\x1b[<0;3;" + drag_row + b"m")
            before_pin = pinned.rsplit("↑ queued two".encode(), 1)[0]
            row = re.findall(rb"\x1b\[(\d+);\d+H", before_pin)[-1]
            os.write(terminal, b"\x1b[<0;5;" + row + b"M" + b"\x1b[<0;5;" + row + b"m")
            wait_for(terminal, "❯ queued two".encode(), b"start of long answer")
            os.write(terminal, b"\x05")
            wait_for(terminal, b"answer queued two")
            records = [json.loads(line) for line in picked.read_text().splitlines()]
            assert records[0]["id"] == "picked-session"
            assert [row["content"] for row in records if row["t"] == "user"] == [
                "after clear", "queued one", "queued two",
            ]
            os.write(terminal, b"/clear\r/usage\r")
            wait_for(terminal, b"nothing sent yet")
            press_escape(terminal)
            wait_for(terminal, b"\x1b[2K", b"\x1b[?2026l")
            assert not picked.exists()
            os.write(terminal, b"/memory clear\r")
            wait_for(terminal, b"remove all 1 notes")
            os.write(terminal, b"\x1b[A\r")
            wait_for(terminal, b"removed 1 notes")
            assert json.loads(memory.read_text())["notes"] == []
            assert json.loads(memory.read_text())["next"] == 5
            assert memory.stat().st_mode & 0o777 == 0o600
            os.write(terminal, b"/diff on\r")
            wait_for(terminal, b"No Git repository found.")
            git_command = [git, "-C", str(workspace)]
            subprocess.run([*git_command, "init", "-q"], check=True)
            (workspace / "tracked.txt").write_text("fixture staged\n")
            subprocess.run([*git_command, "add", "--", "tracked.txt"], check=True)
            (workspace / "tracked.txt").write_text("fixture changed\n")
            (workspace / "scratch.txt").write_text("untracked\n")
            status_command = [*git_command, "status", "--porcelain=v1"]
            before = subprocess.check_output(status_command)
            # Show all four files including their review actions before testing scrolling.
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 100, 0, 0))
            os.write(terminal, b"/diff\r")
            docked = wait_for(terminal, b"scratch.txt (untracked)", b"4 files changed +1 -0",
                              b"+ fixture changed", b"manual mode", "▏".encode())
            assert b"\x1b[2;58H" in docked
            os.write(terminal, b"/pwd\r")
            wait_for(terminal, f"ⓘ {str(workspace)[:28]}".encode())
            (workspace / "tracked.txt").write_text("fixture refreshed\n")
            wait_for(terminal, b"+ fixture refreshed")
            os.write(terminal, b"/diff off")
            wait_for(terminal, b"/diff off")
            os.write(terminal, b"\r")
            closed = wait_for(terminal, b"\x1b[2J", b"manual mode")
            assert b"files changed" not in closed
            os.write(terminal, b"/diff on")
            wait_for(terminal, b"/diff on")
            os.write(terminal, b"\r")
            wait_for(terminal, b"+ fixture refreshed", b"scratch.txt (untracked)", b"manual mode")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 99, 0, 0))
            wait_for(terminal, "diff→".encode(), b"manual mode", b"\x1b[30;4H")
            os.write(terminal, b"\x1b[15~")
            wait_for(terminal, "← chat".encode(), b"+ fixture refreshed")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
            docked = wait_for(terminal, b"manual mode")
            assert b"\x1b[2;58H" in docked
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 80, 0, 0))
            wait_for(terminal, "← chat".encode(), b"+ fixture refreshed")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 15, 80, 0, 0))
            wait_for(terminal, "← chat".encode(), b"+ fixture refreshed")
            os.write(terminal, b"\x1b[F")
            wait_for(terminal, b"scratch.txt (untracked)")
            os.write(terminal, b"\x1b[<64;5;6M")
            wait_for(terminal, b"exports/saved copy.json (untracked)")
            os.write(terminal, b"\x1b[H")
            wait_for(terminal, b"+ fixture refreshed")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 80, 0, 0))
            wait_for(terminal, "← chat".encode(), b"+ fixture refreshed")
            os.write(terminal, b"\x1b[<0;78;1M")
            wait_for(terminal, "diff→".encode(), b"manual mode")
            os.write(terminal, b"\x1b[<0;78;1M")
            wait_for(terminal, "← chat".encode(), b"[ ask ]")
            os.write(terminal, b"\x1b[<0;77;10M")
            wait_for(terminal, b"About my uncommitted changes in tracked.txt:", "diff→".encode())
            os.write(terminal, b"\x1b[15~")
            wait_for(terminal, "← chat".encode(), b"[ ask ]")
            press_escape(terminal)
            wait_for(terminal, "diff→".encode(), b"manual mode")
            os.write(terminal, b"\x1b[15~")
            wait_for(terminal, "← chat".encode())
            os.write(terminal, b"\x1b[<0;79;2M")
            wait_for(terminal, b"manual mode")
            assert subprocess.check_output(status_command) == before
            os.write(terminal, b"\x04")
            wait_for(terminal, b"\x1b[?1049l")
            _, status = os.waitpid(pid, 0)
            pid = 0
            assert status == 0
        finally:
            if pid:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(pid, 0)
            os.close(terminal)

        saved = json.loads(config.read_text())
        assert saved["agent"]["trusted_workspaces"] == [str(workspace.resolve())]
        assert saved["model"] == "other-fixture"
        assert saved["connection"]["provider"] == "ollama-local"
        assert saved["connection"]["providers"]["ollama-local"] == {
            "api_key": "synthetic-key", "model": "other-fixture", "think": True,
            "request_compression": "off",
        }
        assert saved["interface"]["theme"] == "solarized-dark"
        if sys.platform.startswith("linux"):
            assert saved["interface"]["notifications"] is False
        assert config.stat().st_mode & 0o777 == 0o600

        logs = list((home / "sessions").glob("*.jsonl"))
        # Exiting after /clear must leave the cleared session absent.
        assert set(logs) == {original, imported}
        assert not picked.with_suffix(".lock").exists()
        (home / "stale-deepseek").touch()
        stale = subprocess.run(
            [binary, "-p", "stale effort", "--provider", "deepseek"],
            cwd=workspace, env=env, capture_output=True, text=True, timeout=5,
        )
        assert stale.returncode != 0 and 'no longer supports "high"' in stale.stderr
        assert not stale.stdout and set((home / "sessions").glob("*.jsonl")) == set(logs)
        catalog = subprocess.run(
            [binary, "--list-models", "anthropic"], cwd=workspace,
            env={**env, "EIRENE_ANTHROPIC_API_KEY": "synthetic-key"},
            capture_output=True, text=True, timeout=5, check=True,
        )
        assert catalog.stdout.splitlines() == ["claude-z", "claude-a"]
        for key in ("fixture-denied", "fixture-unavailable"):
            fallback = subprocess.run(
                [binary, "--list-models", "anthropic"], cwd=workspace,
                env={**env, "EIRENE_ANTHROPIC_API_KEY": key},
                capture_output=True, text=True, timeout=5,
            )
            if key == "fixture-denied":
                assert fallback.returncode != 0 and "HTTP 401" in fallback.stderr
                assert key not in fallback.stderr and not fallback.stdout
            else:
                assert fallback.returncode == 0
                assert fallback.stdout.splitlines() == [
                    "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2",
                ]
        for key in ("fixture-denied", "fixture-unavailable", "fixture-embedding"):
            gemini = subprocess.run(
                [binary, "--list-models", "gemini"], cwd=workspace,
                env={**env, "EIRENE_GEMINI_API_KEY": key},
                capture_output=True, text=True, timeout=5,
            )
            if key == "fixture-denied":
                assert gemini.returncode != 0 and "HTTP 403" in gemini.stderr
                assert key not in gemini.stderr and not gemini.stdout
            else:
                assert gemini.returncode == 0
                assert gemini.stdout.splitlines() == [
                    "gemini-2.5-pro", "gemini-2.5-flash", "gemini-2.5-flash-lite", "gemini-2.0-flash",
                ]
        plan_dir = home / "chatgpt"
        plan_dir.mkdir()
        plan_auth = plan_dir / "auth.json"
        plan_auth.write_text(json.dumps({"active": "fixture-client", "accounts": {"fixture-client": {
            "client_id": "fixture-client", "access_token": "expired", "refresh_token": "fixture-plan-refresh",
            "scopes": ["resource.invoke", "chatgpt.tokens.use.direct"], "expires_at": 0,
        }}}))
        plan_models = subprocess.run(
            [binary, "--list-models", "chatgpt-plan"], cwd=workspace, env=env,
            capture_output=True, text=True, timeout=5, check=True,
        )
        assert plan_models.stdout.splitlines() == ["plan-fixture"]
        assert json.loads(plan_auth.read_text())["accounts"]["fixture-client"]["refresh_token"] == "fixture-plan-rotated"
        plan_reply = subprocess.run(
            [binary, "-p", "plan request", "--provider", "chatgpt-plan", "--model", "plan-fixture"],
            cwd=workspace, env=env, capture_output=True, text=True, timeout=5, check=True,
        )
        assert plan_reply.stdout.strip() == "plan reply"
        copilot = home / "copilot"
        copilot.write_text(f"#!{sys.executable}\n" + COPILOT_CLI)
        copilot.chmod(0o755)
        copilot_env = dict(env, EIRENE_COPILOT_CLI=str(copilot),
                           GH_TOKEN="not-a-real-token", COPILOT_PROVIDER_FIXTURE="ignored")
        copilot_models = subprocess.run(
            [binary, "--list-models", "copilot"], cwd=workspace, env=copilot_env,
            capture_output=True, text=True, timeout=5,
        )
        assert copilot_models.returncode == 0, copilot_models.stderr
        assert copilot_models.stdout.splitlines() == ["copilot-fixture"]
        copilot_reply = subprocess.run(
            [binary, "-p", "copilot request", "--provider", "copilot", "--model", "copilot-fixture"],
            cwd=workspace, env=dict(copilot_env, TEST_COPILOT_PROTOCOL="4"), capture_output=True, text=True, timeout=5,
        )
        assert copilot_reply.returncode == 0, copilot_reply.stderr
        assert copilot_reply.stdout.strip() == "copilot reply"
        records = [json.loads(line) for line in original.read_text().splitlines()]
        assert [record["content"] for record in records if record["t"] == "user"] == ["first", "second\nline"]
        assert len([record for record in records if record["t"] == "turn_status"]) == 2

        override = subprocess.run(
            [binary, "-p", "resume override", "--resume", original.stem,
             "--model", "override-fixture", "--json", "--timeout", "3"],
            cwd=workspace, env=env, capture_output=True, text=True, timeout=5,
        )
        assert override.returncode == 0, (override.stdout, override.stderr)
        assert json.loads(override.stdout)["model"] == "override-fixture"

        legacy = home / "sessions" / "legacy.jsonl"
        legacy_records = [
            {"t": "meta", "sandbox": str(workspace)},
            {"t": "user", "content": "legacy question"},
            {"t": "tool_state", "fixture": True},
            {"t": "tool_result", "name": "read_file", "content": "fixture tool output\nsecond line"},
            {"t": "provider_tool", "name": "provider lookup", "finished": True, "is_error": True,
             "result": "fixture failure"},
            {"t": "assistant", "content": "legacy answer"},
            {"t": "turn_status", "turn_count": 8, "seconds": 92, "output_tokens": 77,
             "input_tokens": 100, "cached_input_tokens": 25},
            {"t": "user", "content": "cancelled legacy prompt"},
        ]
        legacy.write_text("\n".join(map(json.dumps, legacy_records)) + "\n")
        usage = subprocess.run([binary, "sessions", "usage", legacy.stem], cwd=workspace,
                               env=env, check=True, capture_output=True, text=True)
        assert "Total tokens: 152" in usage.stdout and "Cached input: 25 (25%)" in usage.stdout
        source_bytes = legacy.read_bytes()
        previous_logs = set((home / "sessions").glob("*.jsonl"))
        resumed = subprocess.run([binary, "-p", "legacy next", "--resume", legacy.stem],
                                 cwd=workspace, env=env, check=True, capture_output=True, text=True)
        assert "answer legacy next" in resumed.stdout and legacy.read_bytes() == source_bytes
        continuation, = set((home / "sessions").glob("*.jsonl")) - previous_logs
        copied = list(map(json.loads, continuation.read_text().splitlines()))
        assert copied[0]["source_session_id"] == legacy.stem
        assert copied[1:len(legacy_records)] == legacy_records[1:]
        assert copied[-1]["turn_count"] == 9

        listed = subprocess.run([binary, "--resume", "-C", workspace], env=env,
                                check=True, capture_output=True, text=True)
        for path in (original, imported):
            stamp = datetime.fromtimestamp(path.stat().st_mtime).strftime("%Y-%m-%d %H:%M")
            assert f"{path.stem}  {stamp}" in listed.stdout

        empty_workspace = home / "empty"
        empty_workspace.mkdir()
        empty = subprocess.run([binary, "--continue", "-C", empty_workspace], env=env,
                               check=True, capture_output=True, text=True)
        assert empty.stdout.strip() == f"no saved sessions for {empty_workspace}"
        last_turn = next(record for record in reversed(records) if record["t"] == "turn_status")
        last_turn["ts"] = 1_700_000_000
        stamp = datetime.fromtimestamp(last_turn["ts"])
        old_clock = f"{stamp:%b} {stamp.day}, {stamp.hour % 12 or 12}:{stamp.minute:02d} {stamp:%p}"
        original.write_text("\n".join(map(json.dumps, records)) + "\n")
        for log in (home / "sessions").glob("*.jsonl"):
            os.utime(log, (1_700_000_001, 1_700_000_001))
        os.utime(original, (1_700_000_002, 1_700_000_002))
        foreign = home / "sessions" / "foreign.jsonl"
        foreign.write_text(json.dumps({
            "t": "meta", "name": "Other workspace", "sandbox": str(empty_workspace),
        }) + "\n")

        os.utime(foreign, (1_700_000_003, 1_700_000_003))

        for action in ("cancel", "ctrl-d", "pick", "continue", "legacy", "terminal-mouse"):
            if action == "terminal-mouse":
                data = json.loads(config.read_text())
                data["interface"]["mouse"] = "terminal"
                config.write_text(json.dumps(data))
            pid, terminal = pty.fork()
            if pid == 0:
                try:
                    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
                    flag = "--continue" if action == "continue" else "--resume"
                    args = [str(binary), flag]
                    if action == "legacy":
                        args.append(legacy.stem)
                    os.execve(binary, args + ["-C", str(workspace)], env)
                finally:
                    os._exit(127)
            try:
                if action in {"cancel", "ctrl-d", "pick", "terminal-mouse"}:
                    recent = datetime.fromtimestamp(original.stat().st_mtime).strftime("%d %b %H:%M")
                    picker = wait_for(terminal, b"continue which session?", b"saved sessions here",
                                      str(workspace).encode(), recent.encode(), original.stem[:8].encode())
                    assert b"Other workspace" not in picker and b"answer first" not in picker
                    if action == "terminal-mouse":
                        assert b"\x1b[?1006h" not in picker and b"\x1b[?1007l" in picker
                    else:
                        assert b"\x1b[?1006h" in picker
                if action in {"cancel", "ctrl-d", "terminal-mouse"}:
                    os.write(terminal, b"\x04" if action == "ctrl-d" else b"\x1b")
                else:
                    if action == "pick":
                        needle = b"no-such-session"
                        os.write(terminal, needle)
                        wait_for(terminal, b"no match for '" + needle + b"'", b"Filter: " + needle)
                        os.write(terminal, b"\x7f" * len(needle) + original.stem[:8].encode())
                        wait_for(terminal, b"Filter: " + original.stem[:8].encode())
                        os.write(terminal, b"\r")
                    if action == "legacy":
                        output = wait_for(terminal, b"legacy question", b"Explored  1 file",
                                          b"provider lookup", b"fixture failure", b"legacy answer")
                        assert output.index(b"legacy question") < output.index(b"Explored") < output.index(b"legacy answer")
                        assert b"fixture tool output" not in output and b"77 tokens" not in output
                        visible = re.sub(rb"\x1b\[[0-9;]*m", b"", output)
                        tool_row = re.search(rb"\x1b\[(\d+);2H" + "  └ Read ▾".encode(), visible)
                        assert tool_row, output
                        click = b"\x1b[<0;7;" + tool_row[1]
                        os.write(terminal, click + b"M" + click + b"m")
                        wait_for(terminal, b"fixture tool output", b"second line", b"\x1b[?2026l")
                    else:
                        wait_for(terminal, b"answer first", b"Ollama(fixture)", b"3 tokens", old_clock.encode())
                    os.write(terminal, b"\x04")
                wait_for(terminal, b"\x1b[?1049l")
                _, status = os.waitpid(pid, 0)
                pid = 0
                assert status == 0
            finally:
                if pid:
                    os.kill(pid, signal.SIGKILL)
                    os.waitpid(pid, 0)
                os.close(terminal)

        for provider, model, prompt, reply in [
            ("chatgpt-plan", "plan-fixture", b"plan request", b"plan reply"),
            ("copilot", "copilot-fixture", b"copilot request", b"copilot reply"),
        ]:
            pid, terminal = pty.fork()
            if pid == 0:
                try:
                    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
                    os.chdir(workspace)
                    scenario_env = dict(copilot_env, EIRENE_TEST_PLAN_REASONING="1")
                    os.execve(binary, [str(binary), "--reduce-motion"], scenario_env)
                finally:
                    os._exit(127)
            try:
                wait_for(terminal, b"manual mode")
                os.write(terminal, f"/connect {provider}\r".encode())
                if provider == "chatgpt-plan":
                    wait_for(terminal, b"ChatGPT account", b"fixture-client")
                else:
                    wait_for(terminal, b"GitHub Copilot account", b"fixture-user")
                os.write(terminal, b"\r")
                wait_for(terminal, b"models (1)", model.encode())
                os.write(terminal, b"\r")
                if provider == "chatgpt-plan":
                    menu = wait_for(
                        terminal, b"reasoning level for plan-fixture",
                        "→ model default  currently low".encode(), b"More reasoning",
                    )
                    assert re.search(rb"high  (?:\x1b\[[0-9;]*m)+More reasoning", menu)
                    os.write(terminal, b"\x1b[B\x1b[B\r")
                wait_for(terminal, f"using {model}".encode())
                saved = json.loads(config.read_text())["connection"]
                assert saved["provider"] == provider and saved["providers"][provider]["model"] == model
                if provider == "chatgpt-plan":
                    assert saved["providers"][provider]["reasoning_efforts"][model] == "high"
                os.write(terminal, prompt + b"\r")
                if provider == "copilot":
                    wait_for(terminal, b"list_processes", b"no, stop here")
                    os.write(terminal, b"1")
                    wait_for(terminal, b"Which option?", b"Two", b"chat about this")
                    os.write(terminal, b"\x1b[B\r")
                    wait_for(terminal, b"Anything else?")
                    os.write(terminal, b"\x1b[B\r")
                    os.write(terminal, b"A custom answer\r")
                wait_for(terminal, b"Reply line 24" if provider == "copilot" else reply, b"3 tokens")
                if provider == "copilot":
                    fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 17, 63, 0, 0))
                    bottom = wait_for(terminal, b"GitHub Copilot(copilot-fixture)", b"Reply line 24")
                    assert b"Tip:" not in bottom
                    os.write(terminal, b"\x1b[5~" * 5)
                    wait_for(terminal, b"Tip:", b"/help", b"Jump to bottom")

                os.write(terminal, b"\x04")
                wait_for(terminal, b"\x1b[?1049l")
                _, status = os.waitpid(pid, 0)
                pid = 0
                assert status == 0
            finally:
                if pid:
                    os.kill(pid, signal.SIGKILL)
                    os.waitpid(pid, 0)
                os.close(terminal)


def check_follow_up_choices(binary, planning=False, adjustable=True):
    with tempfile.TemporaryDirectory(prefix="eirene-follow-up-pty-") as temp:
        home = Path(temp)
        (home / "config.json").write_text(json.dumps({
            "version": 6,
            "agent": {"trusted_workspaces": [temp], "mode": "plan" if planning else "accept"},
            "connection": {
                "provider": "ollama-local", "model": "gpt-oss" if planning and adjustable else "fixture",
                "providers": {"ollama-local": {"request_compression": "off"}},
            },
            "interface": {"seasonal_effects": False, "companion": True},
        }))
        curl = home / "curl"
        curl.write_text(f"#!{sys.executable}\n" + r"""
import json, sys
raw = sys.stdin.read()
if not raw:
    print('{}\nHTTP_STATUS=200')
    raise SystemExit()
request = json.loads(raw)
messages = request["messages"]
prompt = messages[-1]["content"]
def ask(question, options):
    call = {"function": {"name": "ask_user", "arguments": {"question": question, "options": options}}}
    print(json.dumps({"message": {"tool_calls": [call]}, "done": True}))
    print("HTTP_STATUS=200", end="")
    raise SystemExit()
if prompt.startswith("Plan storage"):
    if request["model"] == "gpt-oss":
        ask("Which database?", ["SQLite", "PostgreSQL"])
    reply = "Draft storage plan"
elif messages[-1]["role"] == "tool" and prompt == "/custom storage":
    ask("Which checks?", ["Migration tests", "Smoke tests"])
elif messages[-1]["role"] == "tool" and prompt == "Migration tests":
    assert messages[-3]["content"] == "/custom storage"
    reply = "1. Add storage.\n2. Test migrations."
elif prompt.startswith("Finalize the plan"):
    assert "/custom storage" in prompt and "Automated checks" in prompt
    reply = "1. Add storage.\n2. Test migrations."
elif prompt.startswith("Implement the plan"):
    if request["model"] == "gpt-oss":
        assert request["think"] == "high", request["think"]
    assert messages[-2]["content"].endswith("Test migrations.")
    assert "/custom storage" in messages[-3]["content"]
    reply = "Implementation verified."
elif prompt == "hi":
    reply = "Hi! How can I help you today?"
elif prompt == "Hi! How can I help you today?":
    assert len(messages) == 2 and "Turn it into a choice" in messages[0]["content"]
    assert "neutral choices" in messages[0]["content"] and "recommended" not in messages[0]["content"]
    reply = "Start a new project\nReview existing code\nGo ahead"
elif prompt == "Review existing code":
    assert [row["content"] for row in messages if row["role"] == "user"] == ["hi", prompt]
    reply = "Which part?\n- **The tests**\n- The CLI"
elif prompt == "I'll explain it":
    reply = "Received your custom reply."
else:
    raise AssertionError(messages)
print(json.dumps({"message": {"content": reply}, "done": False}))
print(json.dumps({"message": {"content": ""}, "done": True, "eval_count": 3}))
print("HTTP_STATUS=200", end="")
""")
        curl.chmod(0o755)
        env = dict(os.environ, EIRENE_HOME=temp, PATH=temp, TERM="xterm-256color")
        for key in ("TMUX", "NO_COLOR"):
            env.pop(key, None)
        pid, terminal = pty.fork()
        if pid == 0:
            try:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 76, 760, 520))
                os.execve(binary, [str(binary), "--reduce-motion", "-C", temp], env)
            finally:
                os._exit(127)
        try:
            wait_for(terminal, b"\x1b[c")
            os.write(terminal, b"\x1b_Gi=4549;OK\x1b\\\x1b[?62c")
            placement = b"c=12,r=6,z=1,C=1"
            if planning:
                wait_for(terminal, b"plan mode")
                def interview(prompt):
                    os.write(terminal, prompt + b"\r")
                    wait_for(terminal, b"(Recommended)", b"Write my own answer")
                    if prompt == b"Plan storage":
                        os.write(terminal, b"\x1b[F\rwrong answer")
                        wait_for(terminal, b"wrong answer")
                        press_escape(terminal)
                        wait_for(terminal, b"Write my own answer")
                    os.write(terminal, b"\x1b[F\r/custom storage\r")
                    wait_for(terminal, b"Smoke tests" if adjustable else b"Manual acceptance checklist", b"(Recommended)")
                    os.write(terminal, b"\r")
                    wait_for(terminal, b"Implement this plan?", b"implement in Auto mode")
                interview(b"Plan storage")
                os.write(terminal, b"\x1b[B\r")
                interview(b"Plan storage again")
                os.write(terminal, b"\r")
                level = b"reasoning level for gpt-oss" if adjustable else b"Use current model setting"
                wait_for(terminal, level)
                press_escape(terminal)
                interview(b"Plan storage final")
                os.write(terminal, b"\r")
                wait_for(terminal, level)
                os.write(terminal, b"\x1b[F\r")
                wait_for(terminal, b"Implementation verified.", b"auto mode")
            else:
                wait_for(terminal, b"accept mode", placement)
                os.write(terminal, b"hi\r")
                frame = wait_for(terminal, b"Start a new project", b"Review existing code", b"chat about this")
                assert b"(Recommended)" not in frame
                os.write(terminal, b"\x1b[B\r")
                question_frame = wait_for(
                    terminal, b"The tests", b"The CLI",
                    sequence=rb"a=t,f=100,.*?a=p,i=.*?a=d,d=I",
                )
                assert b"(Recommended)" not in question_frame
                # A PTY read can also contain the start of the next repaint.
                question_frame = question_frame[:question_frame.rindex(b"a=d,d=I") + len(b"a=d,d=I")]
                upload = question_frame.rsplit(b"a=t,f=100,", 1)[0]
                assert b"a=p,i=" in question_frame[len(upload):]
                assert question_frame.rfind(b"a=p,i=") < question_frame.rfind(b"a=d,d=I")
                fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 19, 76, 760, 380))
                wait_for(terminal, b"a=d,d=I", b"The tests")
                fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 26, 76, 760, 520))
                wait_for(terminal, b"The tests", placement)
                os.write(terminal, b"\x1b[B\x1b[B\rI'll explain it\r")
                wait_for(terminal, b"Received your custom reply.")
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


def check_mcp_menu(binary: Path):
    with tempfile.TemporaryDirectory(prefix="eirene-mcp-menu-") as temp:
        workspace = Path(temp, "work")
        workspace.mkdir()
        config = Path(temp, "config.json")
        config.write_text(json.dumps({
            "version": 6,
            "agent": {"trusted_workspaces": [str(workspace.resolve())]},
            "mcp_servers": {"Alpha": {"command": "/bin/echo"}},
        }))
        project = workspace / ".mcp.json"
        project.write_text(json.dumps({"mcpServers": {"Unity": {
            "command": "/bin/echo", "env": {"KEY": "hidden-sentinel"}
        }}}))
        pid, terminal = pty.fork()
        if pid == 0:
            try:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 100, 0, 0))
                os.chdir(workspace)
                os.execve(binary, [str(binary), "--reduce-motion"],
                          dict(os.environ, EIRENE_HOME=temp, TERM="xterm-256color"))
            finally:
                os._exit(127)
        try:
            def press(keys, *markers):
                os.write(terminal, keys)
                screen = wait_for(terminal, *markers)
                assert b"hidden-sentinel" not in screen and b"Native trust saved" not in screen

            wait_for(terminal, b"/help")
            down = b"\x1b[B"
            press(b"/mcp\r", b"Ctrl+U untrust", b"Del remove", b"Enter toggle")
            press(down + b"\r", b"outside the sandbox", b"Trust Only")
            press(down + down + b"\r", b"Ctrl+U untrust", b"Disabled")
            # The fixture exits immediately, so an enabled probe reports Failed.
            press(b"\r", b"Failed")
            assert json.loads(config.read_text())["extensions"]["mcp_enabled"]["Unity"]
            press(b"\r", b"Disabled")
            press(b"u", b"Filter: u")
            assert "Unity" in json.loads(config.read_text())["extensions"]["native_mcp_trust"]
            press(b"\x15", b"Needs native trust")
            press(b"\x7f", b"Alpha")
            press(down + b"\r", b"Trust and Enable")
            press(down + b"\r", b"Ctrl+U untrust", b"Failed")
            press(b"U", b"Filter: U")
            assert "Unity" in json.loads(config.read_text())["extensions"]["native_mcp_trust"]
            press(b"\x15", b"Needs native trust")
            settings = json.loads(config.read_text())["extensions"]
            assert "Unity" not in settings["native_mcp_trust"]
            assert not settings["mcp_enabled"]["Unity"]
            press(b"\x1b[3~", b"Remove Unity from .mcp.json?")
            press(down + b"\r", b"Ctrl+U untrust", b"Alpha")
            assert "Unity" not in json.loads(project.read_text()).get("mcpServers", {})
        finally:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
            os.close(terminal)


def check_agent_modes(binary):
    with tempfile.TemporaryDirectory(prefix="eirene-modes-pty-") as temp:
        config = Path(temp, "config.json")
        config.write_text(json.dumps({
            "version": 6,
            "agent": {"trusted_workspaces": [str(Path(temp).resolve())]},
            "interface": {"seasonal_effects": False},
        }))
        env = dict(os.environ, EIRENE_HOME=temp, TERM="xterm-256color", NO_COLOR="1")

        def exercise(terminal):
            wait_for(terminal, "Ⅱ manual mode".encode())
            os.write(terminal, b"/mode")
            wait_for(terminal, b"change mode or list specialists")
            os.write(terminal, b"\r")
            wait_for(terminal, b"which mode?", b"asks before each tool call (current)")
            os.write(terminal, b"\x1b[B\r")
            selected = wait_for(terminal, "» accept mode".encode())
            assert b"mode selected" not in selected and b"accept mode:" not in selected
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 23, 63, 0, 0))
            compact = wait_for(terminal, b"Tip:", b"/help", "» accept mode".encode())
            assert b"mode selected" not in compact and b"accept mode:" not in compact
            for status in ("↯ auto mode", "≡ plan mode", "Ⅱ manual mode", "» accept mode"):
                os.write(terminal, b"\x1b[Z")
                changed = wait_for(terminal, status.encode())
                assert f"{status}:".encode() not in changed
            os.write(terminal, b"/mode nonsense\r")
            wait_for(terminal, b"no mode called 'nonsense'")
            os.write(terminal, b"/mode list\r")
            wait_for(terminal, b"No trusted specialist profiles installed")
            os.write(terminal, b"/mode pla\r")
            selected = wait_for(terminal, "≡ plan mode".encode())
            assert b"mode selected" not in selected and b"plan mode:" not in selected
            assert json.loads(config.read_text())["agent"]["mode"] == "plan"

        for check in (exercise, lambda terminal: wait_for(terminal, "≡ plan mode".encode())):
            pid, terminal = pty.fork()
            if pid == 0:
                try:
                    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 90, 0, 0))
                    os.execve(binary, [str(binary), "--reduce-motion", "-C", temp], env)
                finally:
                    os._exit(127)
            try:
                check(terminal)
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


def check_companion(binary):
    assets = Path(__file__).resolve().parents[1] / "assets/companion"
    with tempfile.TemporaryDirectory(prefix="eirene-companion-pty-") as temp:
        config = Path(temp, "config.json")
        config.write_text(json.dumps({
            "version": 6,
            "agent": {"trusted_workspaces": [str(Path(temp).resolve())]},
            "interface": {"seasonal_effects": False, "mouse": "eirene"},
        }))
        env = dict(os.environ, EIRENE_HOME=temp, TERM="xterm-256color")
        for key in ("TMUX", "NO_COLOR"):
            env.pop(key, None)

        def session(reply, exercise, no_color=False):
            pid, terminal = pty.fork()
            if pid == 0:
                try:
                    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 80, 800, 640))
                    child_env = dict(env, NO_COLOR="1") if no_color else env
                    os.execve(binary, [str(binary), "--reduce-motion", "-C", temp], child_env)
                finally:
                    os._exit(127)
            try:
                if reply is not None:
                    wait_for(terminal, b"\x1b[c")
                    os.write(terminal, reply)
                startup = wait_for(terminal, b"/help")
                exercise(terminal, startup)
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

        kitty_placement = b"c=12,r=6,z=1,C=1"
        sixel_placement = b'\x1bP0;1;0q"1;1;120;120'

        def uploaded_portrait(data):
            chunks = re.findall(rb"\x1b_Ga=t,f=100,[^;]*;([^\x1b]+)\x1b\\", data)
            return base64.b64decode(b"".join(chunks))

        def enable_kitty(terminal, startup):
            assert b"a=p,i=" not in startup
            os.write(terminal, b"/compan")
            wait_for(terminal, b"toggle eirene's animated companion")
            os.write(terminal, b"\r")
            data = wait_for(terminal, kitty_placement)
            assert uploaded_portrait(data) == (assets / "idle.png").read_bytes()
            assert json.loads(config.read_text())["interface"]["companion"] is True

            # Resize can drop cached images even when the idle pose stays the same.
            for rows in (30, 34, 32):
                fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", rows, 80, 800, rows * 20))
                resized = wait_for(terminal, kitty_placement, b"a=d,d=I", b"\x1b[?2026l")
                assert uploaded_portrait(resized) == (assets / "idle.png").read_bytes()
                assert resized.index(b"a=p,i=") < resized.index(b"a=d,d=I")

            os.write(terminal, b"\x1b[200~/help\x1b[201~")
            wait_for(terminal, b"/help", b"\x1b[?2026l")
            os.write(terminal, b"\r")
            help_frame = wait_for(terminal, "ⓘ Help".encode(), "█".encode(), b"\x1b[?2026l")
            assert b"\x1b[2J" not in help_frame and b"a=p,i=" not in help_frame
            os.write(terminal, b"\x1b[6~")
            scrolled = wait_for(terminal, "█".encode(), b"\x1b[?2026l")
            assert b"\x1b[2J" not in scrolled and b"a=p,i=" not in scrolled
            press_escape(terminal)
            wait_for(terminal, b"\x1b[?2026l")

            # With an 80x32 screen and 10x20 pixel cells, the portrait is in
            # columns 68..79 and rows 23..28. This click hits its opaque center.
            os.write(terminal, b"\x1b[<0;74;27M")
            data = wait_for(terminal, kitty_placement)
            assert uploaded_portrait(data) == (assets / "angry.png").read_bytes()

            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 19, 80, 800, 380))
            wait_for(terminal, b"a=d,d=I")
            fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 80, 800, 640))
            wait_for(terminal, kitty_placement)

        def sixel_after_restart(terminal, startup):
            if b"\x1b[?2026l" not in startup:
                startup += wait_for(terminal, b"\x1b[?2026l")
            assert sixel_placement in startup
            for rows in (30, 32):
                fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack("HHHH", rows, 80, 800, rows * 20))
                wait_for(terminal, sixel_placement, b"\x1b[?2026l")
            os.write(terminal, b"\x1b[200~/companion off\x1b[201~")
            wait_for(terminal, b"/companion off", b"\x1b[?2026l")
            os.write(terminal, b"\r")
            wait_for(terminal, b"\x1b[?2026l")
            assert json.loads(config.read_text())["interface"]["companion"] is False
            os.write(terminal, b"/companion on\r")
            wait_for(terminal, sixel_placement)
            assert json.loads(config.read_text())["interface"]["companion"] is True

        def unsupported(terminal, startup):
            assert b"a=p,i=" not in startup and sixel_placement not in startup
            os.write(terminal, b"/companion maybe\r")
            wait_for(terminal, b"/companion: use /companion [on|off]")
            os.write(terminal, b"/companion off\r")
            wait_for(terminal, b"/companion: this terminal cannot display the graphical companion")
            assert json.loads(config.read_text())["interface"]["companion"] is True

        session(b"\x1b_Gi=4549;OK\x1b\\\x1b[?62c", enable_kitty)
        session(b"\x1b_Gi=4549;OK\x1b\\\x1b[?62;4c", sixel_after_restart)
        session(b"\x1b[?62c", unsupported)
        session(None, unsupported, no_color=True)


def check_search_api(binary, store):
    with tempfile.TemporaryDirectory(prefix="eirene-search-api-pty-") as temp:
        home = Path(temp)
        config = home / "config.json"
        config.write_text(json.dumps({
            "version": 6,
            "agent": {"trusted_workspaces": [temp]},
            "connection": {"credential_store": store},
            "interface": {"seasonal_effects": False},
        }))
        curl = home / "curl"
        curl.write_text(f"#!{sys.executable}\n" + r"""
import json, sys

if sys.argv[-1] == "https://api.exa.ai/search":
    assert sys.stdin.read().strip() == "Authorization: Bearer exa-test-secret"
    assert "exa-test-secret" not in " ".join(sys.argv)
    assert json.loads(sys.argv[sys.argv.index("--data-binary")+1])["numResults"] == 1
    print('{"results":[]}\n200', end="")
    sys.exit(0)
assert sys.argv[-2:] == ["--url", "https://api.tavily.com/usage"]
assert "--location" not in sys.argv and "tvly-" not in " ".join(sys.argv)
header = sys.stdin.read()
assert header.startswith("Authorization: Bearer tvly-")
key = header.removeprefix("Authorization: Bearer ").strip()
if key == "tvly-rejected-key":
    print(key)
    print("401", end="")
elif key == "tvly-limited-key":
    print(key)
    print("429", end="")
else:
    assert key in {"tvly-test-first", "tvly-test-second"}
    print(json.dumps({"key": {"usage": 3 if key.endswith("first") else 1, "limit": 3}}))
    print("200", end="")
""")
        curl.chmod(0o755)
        keyring = home / "secret-tool"
        keyring.write_text(f"#!{sys.executable}\n" + r"""
import os, sys
from pathlib import Path

assert sys.argv[-4:-1] == ["service", "eirene", "username"]
assert sys.argv[-1] in {"search:tavily", "search:exa"}
assert "tvly-" not in " ".join(sys.argv)
secret = Path(os.environ["EIRENE_HOME"]) / ("keyring" if sys.argv[-1] == "search:tavily" else "exa-keyring")
if sys.argv[1] == "store":
    secret.write_text(sys.stdin.read())
elif sys.argv[1] == "lookup":
    sys.stdout.write(secret.read_text() if secret.exists() else "")
elif sys.argv[1] == "clear":
    assert '"provider": "' + sys.argv[-1].split(":")[1] + '"' not in secret.with_name("config.json").read_text()
    secret.unlink(missing_ok=True)
""")
        keyring.chmod(0o755)
        env = dict(os.environ, EIRENE_HOME=temp, PATH=temp, TERM="xterm-256color")
        pid, terminal = pty.fork()
        if pid == 0:
            try:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
                os.execve(binary, [str(binary), "--reduce-motion", "-C", temp], env)
            finally:
                os._exit(127)

        def saved(key):
            entry = json.loads(config.read_text())["extensions"]["search_api"]
            expected = {"provider": "tavily"}
            if store == "file":
                expected["api_key"] = key
            else:
                expected["api_key_ref"] = "keyring"
                assert key not in config.read_text()
                assert (home / "keyring").read_text() == key
            assert entry == expected
            assert config.stat().st_mode & 0o777 == 0o600

        def write(data):
            os.write(terminal, data)

        def open_picker(configured):
            write(b"/search-api\r")
            wait_for(terminal, b"Tavily API", b"configured" if configured else b"optional web search")
            write(b"\r")
            if configured:
                wait_for(terminal, b"keep saved key", b"replace key", b"remove key")
            else:
                wait_for(terminal, b"Enter your API key")

        def headless(*args):
            result = subprocess.run(
                [str(binary), "-p", "/search-api", "--json", *args],
                env=env, cwd=temp, capture_output=True, text=True, timeout=5,
            )
            return result.returncode, json.loads(result.stdout)

        try:
            wait_for(terminal, b"manual mode")
            original = config.read_bytes()
            write(b"/SEARCH-API\tinline-secret\r")
            wait_for(terminal, b"run /search-api without arguments")
            write(b"\x1b[A")
            open_picker(False)
            write(b"\x1b")
            wait_for(terminal, b"cancelled")
            assert config.read_bytes() == original

            open_picker(False)
            write(b"wrong\r")
            wait_for(terminal, b"Expected a Tavily key")
            write(b"\x1b[200~tvly-rejected-key\x1b[201~\r")
            rejected = wait_for(terminal, b"Search API key was rejected")
            assert b"tvly-rejected-key" not in rejected
            write(b"\x1b[200~tvly-test-first\r\n\x1b[201~")
            masked = wait_for(terminal, "••••".encode())
            assert b"tvly-test-first" not in masked
            write(b"\r")
            configured = wait_for(terminal, b"Tavily API configured (key verified; its credit limit is reached)")
            assert b"tvly-test-first" not in configured
            saved("tvly-test-first")

            open_picker(True)
            write(b"\r")
            wait_for(terminal, b"\x1b[?2026l")
            saved("tvly-test-first")

            open_picker(True)
            write(b"\x1b[B\r")
            wait_for(terminal, b"Enter your API key")
            write(b"tvly-limited-key\r")
            limited = wait_for(terminal, b"Search API is rate limited")
            assert b"tvly-limited-key" not in limited
            saved("tvly-test-first")

            open_picker(True)
            write(b"\x1b[B\r")
            wait_for(terminal, b"Enter your API key")
            write(b"tvly-test-second\r")
            wait_for(terminal, b"Tavily API configured (key verified)")
            saved("tvly-test-second")

            write(b"/search-api\r")
            wait_for(terminal, b"Exa API")
            write(b"\x1b[B\r")
            wait_for(terminal, b"uses one test search")
            write(b"exa-test-secret\r")
            verified = wait_for(terminal, b"Exa API configured (key verified)")
            assert b"exa-test-secret" not in verified
            entries = json.loads(config.read_text())["extensions"]["search_api"]["providers"]
            assert set(entries) == {"tavily", "exa"}
            if store == "file":
                assert entries["exa"]["api_key"] == "exa-test-secret"
            else:
                assert "exa-test-secret" not in config.read_text()
                assert (home / "exa-keyring").read_text() == "exa-test-secret"
            code, result = headless("--choice", "exa", "--choice", "remove")
            assert code == 0 and not (home / "exa-keyring").exists()
            saved("tvly-test-second")

            code, result = headless()
            assert code == 0 and result["data"][0]["details"] == ["configured"]
            code, result = headless("--choice", "tavily")
            assert code == 1 and [row["key"] for row in result["data"]] == ["keep", "replace", "remove"]
            code, result = headless("--choice", "tavily", "--choice", "replace")
            assert code == 1 and "headless commands do not read secrets" in result["errors"][0]
            if store == "file":
                open_picker(True)
                write(b"\x1b[B\x1b[B\r")
                wait_for(terminal, b"search API removed")
            else:
                code, result = headless("--choice", "tavily", "--choice", "remove")
                assert code == 0 and result["output"] == "search API removed\n"
                assert not (home / "keyring").exists()
            assert json.loads(config.read_text())["extensions"]["search_api"] == {}
            assert not list((home / "sessions").glob("*.jsonl"))

            write(b"\x04")
            wait_for(terminal, b"\x1b[?1049l")
            _, status = os.waitpid(pid, 0)
            pid = None
            assert os.waitstatus_to_exitcode(status) == 0
        finally:
            if pid is not None:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            os.close(terminal)


def check_copilot_reconnect(binary: Path):
    for protocol in ("3", "4"):
        with tempfile.TemporaryDirectory(prefix="eirene-copilot-reconnect-") as temp:
            home = Path(temp)
            copilot = home / "copilot"
            copilot.write_text(f"#!{sys.executable}\n" + COPILOT_CLI)
            copilot.chmod(0o755)
            drop_marker = home / "copilot-dropped"
            env = dict(os.environ, EIRENE_HOME=temp, EIRENE_COPILOT_CLI=str(copilot),
                       TEST_COPILOT_PROTOCOL=protocol, TEST_COPILOT_DROP_MARKER=str(drop_marker))
            recovered = subprocess.run(
                [binary, "-p", "copilot request", "--provider", "copilot", "--model", "copilot-fixture"],
                cwd=home, env=env, capture_output=True, text=True, timeout=10,
            )
            assert recovered.returncode == 0, recovered.stderr
            assert drop_marker.exists()
            assert recovered.stdout.strip() == "copilot reply"
            session, = (home / "sessions").glob("*.jsonl")
            records = [json.loads(line) for line in session.read_text().splitlines()]
            assert sum(row["t"] == "tool_result" and row["name"] == "list_processes"
                       for row in records) == 1
            counters = records[-1]
            assert counters["retry_count"] == counters["tool_call_count"] == counters["request_count"] == 1
            assert counters["input_tokens"] == 8 and counters["cached_input_tokens"] == 2
            assert counters["output_tokens"] == 3 and counters["reasoning_tokens"] == 2
            assert counters["cache_write_tokens"] == 1 and counters["provider_total_tokens"] == 11
            assert counters["context_tokens"] == 13 and counters["context_window"] == 16384
            assert counters["cost_usd"] is None


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    check_copilot_reconnect(args.binary.resolve())
    check_progress(args.binary.resolve(), background=True)
    check_progress(args.binary.resolve(), catalog=True)
    check_progress(args.binary.resolve(), shell_only=True)
    check_progress(args.binary.resolve(), recall=True)
    check_progress(args.binary.resolve())
    check_image_preview(args.binary.resolve())
    check_search_api(args.binary.resolve(), "file")
    check_search_api(args.binary.resolve(), "keyring")
    check_follow_up_choices(args.binary.resolve())
    check_follow_up_choices(args.binary.resolve(), planning=True)
    check_follow_up_choices(args.binary.resolve(), planning=True, adjustable=False)
    check_mcp_menu(args.binary.resolve())
    check_agent_modes(args.binary.resolve())
    check_companion(args.binary.resolve())
    check(args.binary.resolve(), decline=True)
    check(args.binary.resolve())
    print("Rust terminal PTY checks passed")
