#!/usr/bin/env python3
"""Offline round trips through the executable, provider stream and real tools.

Each test gets its own HOME. The only program in PATH is a synthetic curl.
The fixtures describe wire formats. They do not test provider availability,
real billing, model quality, or live authentication.
"""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import traceback
import uuid

PROVIDERS = (
    "ollama-local", "ollama", "chatgpt", "chatgpt-plan", "custom-openai",
    "anthropic", "custom-anthropic", "deepseek", "minimax", "alibaba", "zai", "zai-coding", "kimi", "perplexity",
    "gemini", "xai", "omniroute", "huggingface", "openrouter",
)
OLLAMA = ("ollama", "ollama-local")
ANTHROPIC = ("anthropic", "custom-anthropic")
SHARED = ("deepseek", "minimax", "alibaba", "zai", "zai-coding", "kimi", "huggingface", "custom-openai", "omniroute", "openrouter")
RESPONSES = ("chatgpt-plan", "xai")
KEY = "synthetic-credential-marker"
PRIVATE = "synthetic-private-marker"
ROUTE = "synthetic-turn-route"
FILES = ("first.txt", "second.txt")
EVIDENCE = ("first-unique-evidence", "second-unique-evidence")
IDS = ["read-1", "read-2"]
PROMPT = "Read first.txt and second.txt then summarize the two records."
ZAI = ("zai", "zai-coding")
MODELS = {"minimax": "MiniMax-M4", "alibaba": "qwen4-max", **dict.fromkeys(ZAI, "glm-5.1")}
MODEL = MODELS.get(os.environ.get("FIXTURE_PROVIDER"), "fixture")


def emit(event):
    print("data:", json.dumps(event), end="\n\n")


def status(code=200):
    print(f"\nHTTP_STATUS={code}", end="")


def metadata(provider):
    # Different advertised shapes exercise the real lookup endpoints.
    row = {"id": MODEL, "context_length": 1048576, "max_completion_tokens": 2048,
           "supported_parameters": ["tools", "parallel_tool_calls"]}
    if provider in OLLAMA:
        if "/api/ps" in str(sys.argv):
            return {"models": [{"name": MODEL + ":latest", "context_length": 32768}]}
        return {"capabilities": ["tools"], "model_info": {"fixture.context_length": 1048576}}
    if provider == "huggingface":
        return {"id": MODEL, "providers": [dict(row, provider="fixture", status="live")]}
    if provider == "gemini":
        return {"name": "models/fixture", "inputTokenLimit": 1048576, "outputTokenLimit": 2048}
    if provider == "anthropic":
        return {"max_input_tokens": 1048576, "max_tokens": 2048}
    return {"data": [row]}


def chat(step, scenario, usage):
    calls = [
        {"index": i, "id": call, "type": "function",
         "function": {"name": "read", "arguments": '{"path":'}}
        for i, call in enumerate(IDS)
    ]
    if scenario == "duplicate":
        calls[1]["id"] = IDS[0]
    if scenario == "invalid":
        calls = calls[:1]
    if step == 0:
        emit({"choices": [{"delta": {"reasoning_content": PRIVATE, "tool_calls": calls}}]})
        for i in reversed(range(len(calls))):
            tail = json.dumps(FILES[i] if scenario != "invalid" else 3) + "}"
            emit({"choices": [{"delta": {"tool_calls": [{"index": i, "function": {"arguments": tail}}]}}]})
    emit({"choices": [{"delta": {} if not step else {"content": "verified"},
                       "finish_reason": "stop" if step else "tool_calls"}]})
    emit({"choices": [], "usage": usage})
    print("data: [DONE]\n")


def respond(provider, body, step, scenario):
    tokens = 1088 if step else 1024
    usage = {"prompt_tokens": tokens, "completion_tokens": 12, "total_tokens": tokens + 12,
             "prompt_tokens_details": {"cached_tokens": 480, "cache_write_tokens": 8},
             "completion_tokens_details": {"reasoning_tokens": 4}, "cost": 0.00015}
    functions = [{"name": "read", "arguments": {"path": path}} for path in FILES]
    if "input" in body:
        if not step:
            for i, call in enumerate(IDS):
                item = {"type": "function_call", "name": "read", "call_id": call,
                        "id": f"item-{i}", "arguments": ""}
                emit({"type": "response.output_item.added", "output_index": i + 1, "item": item})
            for i in (1, 0):
                for part in ('{"path":', json.dumps(FILES[i]) + "}"):
                    emit({"type": "response.function_call_arguments.delta",
                          "item_id": f"item-{i}", "delta": part})
            emit({"type": "response.output_item.done", "output_index": 0,
                  "item": {"type": "reasoning", "summary": [], "id": "reason",
                           "encrypted_content": PRIVATE}})
        else:
            emit({"type": "response.output_text.delta", "output_index": 0,
                  "content_index": 0, "delta": "verified"})
        usage = {"input_tokens": tokens, "output_tokens": 12, "total_tokens": tokens + 12,
                 "input_tokens_details": usage["prompt_tokens_details"],
                 "output_tokens_details": usage["completion_tokens_details"]}
        if provider == "perplexity":
            assert "https://api.perplexity.ai/v1/responses" in sys.argv
            assert "include" not in body and "parallel_tool_calls" not in body
            usage["cost"] = {"currency": "USD", "total_cost": 0.00015}
            usage["input_tokens_details"] = {"cache_read_input_tokens": 480,
                                             "cache_creation_input_tokens": 8}
        emit({"type": "response.completed", "response": {"status": "completed", "usage": usage}})
    elif provider in ANTHROPIC:
        emit({"type": "message_start", "message": {"usage": {
            "input_tokens": tokens - 488, "cache_read_input_tokens": 480,
            "cache_creation_input_tokens": 8, "output_tokens": 1}}})
        if not step:
            emit({"type": "content_block_start", "index": 0, "content_block": {
                "type": "thinking", "thinking": PRIVATE}})
            emit({"type": "content_block_delta", "index": 0,
                  "delta": {"type": "signature_delta", "signature": "sig"}})
            for i, call in enumerate(IDS, 1):
                emit({"type": "content_block_start", "index": i, "content_block": {
                    "type": "tool_use", "name": "read", "input": {}, "id": call}})
                for part in ('{"path":', json.dumps(FILES[i-1]) + "}"):
                    emit({"type": "content_block_delta", "index": i,
                          "delta": {"type": "input_json_delta", "partial_json": part}})
                emit({"type": "content_block_stop", "index": i})
        else:
            emit({"type": "content_block_delta", "index": 0,
                  "delta": {"type": "text_delta", "text": "verified"}})
        emit({"type": "message_delta", "delta": {"stop_reason": "end_turn" if step else "tool_use"},
              "usage": {"output_tokens": 12}})
        emit({"type": "message_stop"})
    elif provider == "gemini":
        parts = [{"functionCall": {"id": IDS[i], "name": "read", "args": f["arguments"]}}
                 for i, f in enumerate(functions)]
        parts[0]["thoughtSignature"] = PRIVATE
        emit({"candidates": [{"content": {"parts": [{"text": "verified"}] if step else parts},
                              "finishReason": "STOP"}], "usageMetadata": {
            "promptTokenCount": tokens - 4, "toolUsePromptTokenCount": 4,
            "cachedContentTokenCount": 480, "candidatesTokenCount": 8,
            "thoughtsTokenCount": 4, "totalTokenCount": tokens + 12}})
    elif provider in OLLAMA:
        if not step:
            calls = [{"function": f} for f in functions]
            if provider == "ollama-local":
                for i, call in enumerate(calls):
                    call["id"] = IDS[i]
                    call["function"]["index"] = i
            print(json.dumps({"done": False, "message": {"thinking": PRIVATE, "tool_calls": calls}}))
        print(json.dumps({"done": True, "message": {"content": "verified" if step else ""},
                          "prompt_eval_count": tokens, "eval_count": 12}))
    else:
        chat(step, scenario, usage)
    status()


def check_history(provider, first, body):
    history = next(key for key in ("input", "contents", "messages") if key in body)
    rows = body[history]
    assert rows[:len(first[history])] == first[history]
    assert body["tools"] == first["tools"]
    for field in ("instructions", "system", "systemInstruction", "prompt_cache_key", "session_id"):
        assert first.get(field) == body.get(field)
    if provider in ANTHROPIC:
        blocks = rows[-2]["content"]
        assert blocks[0]["signature"] == "sig"
        assert [x["id"] for x in blocks[1:]] == IDS
        results = rows[-1]["content"]
        assert [x["tool_use_id"] for x in results] == IDS
    elif provider == "gemini":
        assert rows[-2]["parts"][0]["thoughtSignature"] == PRIVATE
        results = rows[-1]["parts"]
        assert [x["functionResponse"]["id"] for x in results] == IDS
    else:
        results = rows[-2:]
        if history == "input":
            assert [x["call_id"] for x in rows[-4:-2]] == IDS
            assert [x["call_id"] for x in results] == IDS
            assert rows[-5]["encrypted_content"] == PRIVATE
        elif provider in OLLAMA:
            assert rows[-3]["thinking"] == PRIVATE
            assert [x["tool_name"] for x in results] == ["read", "read"]
            if provider == "ollama-local":
                assert first["truncate"] is False
                assert [x["tool_call_id"] for x in results] == IDS
            else:
                assert all("tool_call_id" not in x for x in results)
        else:
            assert [x["id"] for x in rows[-3]["tool_calls"]] == IDS
            assert [x["tool_call_id"] for x in results] == IDS
            if provider in SHARED:
                assert rows[-3]["reasoning_content"] == PRIVATE
    for result, evidence in zip(results, EVIDENCE):
        assert evidence in str(result)


def curl(root):
    provider = os.environ["FIXTURE_PROVIDER"]
    scenario = os.environ["FIXTURE_CASE"]
    assert KEY not in str(sys.argv) and ROUTE not in str(sys.argv)
    raw = sys.stdin.read()
    fields = dict(line.split(" = ", 1) for line in raw.splitlines() if " = " in line)
    body = json.loads(raw if raw.startswith("{") else json.loads(fields.get("data-binary", '"{}"')))
    session_headers = [line for line in raw.splitlines()
                       if line.startswith(('header = "session-id:', 'header = "thread-id:'))]
    if provider == "chatgpt-plan" and "input" in body:
        sid = str(uuid.UUID(body["prompt_cache_key"]))
        assert sid not in str(sys.argv)
        assert session_headers == [f'header = "{name}: {sid}"' for name in ("session-id", "thread-id")]
    else:
        assert not session_headers
    if set(body) <= {"model", "name", "verbose"}:
        if provider in ("huggingface", "chatgpt-plan"):
            with (root / "lookups").open("a") as log:
                log.write("lookup\n")
            if delay := os.environ.get("TEST_METADATA_DELAY"):
                time.sleep(float(delay))
        print(json.dumps(metadata(provider)))
        status()
        return
    if provider in ("alibaba", "minimax"):
        base = "https://api.minimax.io/v1" if provider == "minimax" else "https://dashscope-intl.aliyuncs.com/compatible-mode/v1"
        assert base + "/chat/completions" in sys.argv and f"Bearer {KEY}" in raw
    if provider in ("zai", "zai-coding"):
        prefix = "coding/" if provider == "zai-coding" else ""
        assert f"https://api.z.ai/api/{prefix}paas/v4/chat/completions" in sys.argv
        assert f"Bearer {KEY}" in raw
    step = len(list(root.glob("request-*.json")))
    assert step < 7
    (root / f"request-{step}.json").write_text(json.dumps(body))
    if scenario == "automatic-cache":
        assert "prompt_cache_breakpoint" not in json.dumps(body)
    if scenario in ("breakpoint", "reject-breakpoint"):
        part = body["input"][0]["content"][0]
        if scenario == "reject-breakpoint" and not step:
            assert part["prompt_cache_breakpoint"] == {"mode": "explicit"}
            print(json.dumps({"error": {"message": "Unsupported parameter: prompt_cache_breakpoint"}}))
            status(400)
            return
        if scenario == "reject-breakpoint":
            assert "prompt_cache_breakpoint" not in part
            step -= 1
            if not step:
                original = json.loads((root / "request-0.json").read_text())
                del original["input"][0]["content"][0]["prompt_cache_breakpoint"]
                assert original == body
        else:
            assert part["prompt_cache_breakpoint"] == {"mode": "explicit"}
        assert "TURN_STATE=%header{x-codex-turn-state}" in str(sys.argv)
        assert (f"x-codex-turn-state: {ROUTE}" in raw) == bool(step)
        if step:
            first = (root / ("request-1.json" if scenario == "reject-breakpoint" else "request-0.json"))
            check_history(provider, json.loads(first.read_text()), body)
        respond(provider, body, step, scenario)
        print(f"\nTURN_STATE={ROUTE}")
        return
    if provider == "huggingface":
        header, = [a for a in sys.argv if a.startswith("X-HF-Session-Id: ")]
        sid = str(uuid.UUID(header.split()[-1]))
        session = root / "session"
        if session.exists():
            assert sid == session.read_text()
        session.write_text(sid)
    if step == 0 and scenario in ("rate", "quota", "partial", "crash", "cancel"):
        if scenario == "cancel":
            time.sleep(20)
        elif scenario in ("rate", "quota"):
            code = "insufficient_quota" if scenario == "quota" else "rate_limit_exceeded"
            print(json.dumps({"error": {"code": code, "message": code}}))
            status(429)
            print("\nRATE_HEADER retry-after-ms=1")
        else:
            emit({"choices": [{"delta": {"content": "ver"}}]})
            if scenario == "partial":
                print('data: {"choices":[\n\n')
            if scenario == "crash":
                emit({"choices": [{"delta": {}, "finish_reason": "stop"}]})
            status()
            if scenario == "crash":
                sys.exit(18)
        return
    if scenario in ("rate", "partial", "crash"):
        assert body == json.loads((root / "request-0.json").read_text())
        respond(provider, body, 1, scenario)
        return
    if scenario == "overflow" and step == 1:
        print(json.dumps({"error": {"code": "context_length_exceeded",
                                   "message": "maximum context length exceeded"}}))
        status(400)
        return
    if step:
        if scenario == "invalid":
            assert body["messages"][-1]["tool_call_id"] == IDS[0]
            assert body["messages"][-1]["content"].startswith("Error:")
        elif scenario == "duplicate":
            assert not any(row["role"] == "tool" for row in body["messages"])
        elif scenario == "overflow":
            assert PROMPT in str(body) and len(json.dumps(body)) < (root / "request-1.json").stat().st_size
            rows = body["messages"]
            assert [x["tool_call_id"] for x in rows if x["role"] == "tool"] == IDS
        else:
            check_history(provider, json.loads((root / "request-0.json").read_text()), body)
    respond(provider, body, step, scenario)


def check(binary, provider, scenario="roundtrip"):
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp) / "data"
        work = Path(temp) / "work"
        root.mkdir()
        work.mkdir()
        for path, evidence in zip(FILES, EVIDENCE):
            (work / path).write_text(evidence + ("\n" + "payload\n" * 1800 if scenario == "overflow" else ""))
        transport = root / "curl"
        transport.write_text(f"#!{sys.executable}\n" + Path(__file__).read_text().split("\n", 1)[1])
        transport.chmod(0o755)
        settings = {"api_key": KEY, "request_compression": "off"}
        if provider.startswith("custom-") or provider == "omniroute":
            settings["base_url"] = "http://127.0.0.1:8123"
        if scenario == "responses":
            settings["api"] = "responses"
        model = "team/fixture" if provider == "perplexity" and scenario == "responses" else MODEL
        model = MODELS.get(provider, model)
        if scenario in ("breakpoint", "reject-breakpoint", "automatic-cache"):
            model = "gpt-6.3-astra"
        if scenario in ("effort", "responses"):
            settings["reasoning_efforts"] = {model: "off" if provider in (*ZAI, "alibaba") else "high", "another": "low"}
        config = {"connection": {"provider": provider, "model": model, "providers": {provider: settings}},
                  "agent": {"reply_tokens": 8192}}
        (root / "config.json").write_text(json.dumps(config))
        if provider == "chatgpt-plan":
            (root / "chatgpt").mkdir()
            (root / "chatgpt/auth.json").write_text(json.dumps({"active": "fixture", "accounts": {
                "fixture": {"client_id": "fixture", "access_token": KEY,
                            "refresh_token": "fixture-refresh", "expires_at": 4102444800,
                            "scopes": ["resource.invoke", "chatgpt.tokens.use.direct"]}}}))
        env = dict(PATH=str(root), HOME=temp, EIRENE_HOME=str(root), FIXTURE_PROVIDER=provider,
                   FIXTURE_CASE=scenario, EIRENE_HARNESS_DIAGNOSTICS="1")
        if scenario in ("breakpoint", "reject-breakpoint"):
            env["EIRENE_CHATGPT_CACHE_BREAKPOINT"] = "1"
        if provider == "huggingface" and scenario == "effort":
            env["TEST_METADATA_DELAY"] = "1.306"
        budget = ["--max-tokens", "1024"] if scenario == "budget" else []
        args = [binary, "--json", "--tools", "read", "--max-steps", "6", *budget, "-p", PROMPT]
        start = time.monotonic()
        with subprocess.Popen(args, cwd=work, env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True) as proc:
            try:
                if scenario == "cancel":
                    start = time.monotonic()
                    while not (root / "request-0.json").exists():
                        assert time.monotonic() - start < 3 and proc.poll() is None
                        time.sleep(0.01)
                    proc.send_signal(signal.SIGINT)
                stdout, stderr = proc.communicate(timeout=10)
            except BaseException:
                proc.kill()
                proc.wait()
                raise
        cold = time.monotonic() - start
        assert not (root / "failure").exists(), (root / "failure").read_text()
        assert all(value not in stderr for value in (KEY, PRIVATE, PROMPT, *EVIDENCE))
        assert KEY not in stdout and PRIVATE not in stdout
        count = len(list(root.glob("request-*.json")))
        if scenario in ("quota", "cancel", "budget"):
            assert proc.returncode != 0 and count == 1, (proc.returncode, count, stderr)
            if scenario == "budget":
                assert proc.returncode == 6 and not json.loads(stdout)["tool_calls"]
            if scenario == "cancel":
                assert time.monotonic() - start < 3
            return
        assert proc.returncode == 0, (provider, scenario, stderr, stdout[:200])
        report = json.loads(stdout)
        assert report["output"].strip() == "verified", report["output"]
        session, = (root / "sessions").glob("*.jsonl")
        assert KEY not in session.read_text() and PRIVATE not in session.read_text()
        counters = json.loads(session.read_text().splitlines()[-1])
        if scenario in ("breakpoint", "reject-breakpoint"):
            assert stderr.count("eirene.cache_breakpoint_rejected") == int(scenario == "reject-breakpoint")
            assert ROUTE not in stdout + stderr + session.read_text()
            metrics = [json.loads(line) for line in stderr.splitlines() if '"eirene.response"' in line]
            assert [row["cache_write_tokens"] for row in metrics] == [8, 8], metrics
        retries = int(scenario in ("overflow", "crash", "partial", "rate", "reject-breakpoint"))
        assert counters["retry_count"] == retries, counters
        assert count == 2 + int(scenario in ("overflow", "reject-breakpoint")), count
        assert counters["request_count"] == count - retries, counters
        if scenario in ("partial", "rate", "crash", "invalid", "duplicate"):
            assert not report["tool_calls"]
            if scenario in ("invalid", "duplicate"):
                assert counters["invalid_tool_calls"] == 1
            return
        assert len(report["tool_calls"]) == counters["tool_call_count"] == 2
        assert counters["compaction_count"] == int(scenario == "overflow"), counters
        assert counters["input_tokens"] == 2112 and counters["output_tokens"] == 24, counters
        assert counters["provider_total_tokens"] == 2136
        assert counters["context_tokens"] == 1088 and not counters["context_estimated"]
        assert counters["cache_reported"] == (provider not in OLLAMA)
        if provider not in OLLAMA:
            assert counters["cached_input_tokens"] == 960
        if provider not in (*OLLAMA, *ANTHROPIC):
            assert counters["reasoning_tokens"] == 8
        if provider not in (*OLLAMA, "gemini"):
            assert counters["cache_write_tokens"] == 16
        first = json.loads((root / "request-0.json").read_text())
        if scenario in ("effort", "responses"):
            if provider == "alibaba":
                assert first["enable_thinking"] is False
            elif provider in ZAI:
                assert first["thinking"] == {"type": "disabled"}
            elif provider in OLLAMA:
                assert first["think"] == "high"
            elif provider in ANTHROPIC:
                assert first["output_config"]["effort"] == "high" and first["thinking"]["type"] == "adaptive"
            elif provider == "gemini":
                assert first["generationConfig"]["thinkingConfig"]["thinkingLevel"] == "HIGH"
            elif provider in RESPONSES or provider == "openrouter" or scenario == "responses":
                assert first["reasoning"]["effort"] == "high"
            else:
                assert first["reasoning_effort"] == "high"
        if provider in MODELS:
            second = json.loads((root / "request-1.json").read_text())
            assert second["messages"][:len(first["messages"])] == first["messages"]
            assert second["tools"] == first["tools"]
            if provider == "alibaba":
                assert first["prompt_cache_options"] == second["prompt_cache_options"] == {"mode": "implicit"}
                assert first["stream_options"] == {"include_usage": True}
            if provider in ZAI:
                assert second["thinking"] == first["thinking"]
            if provider in ZAI and scenario != "effort":
                assert first["thinking"] == {"type": "enabled", "clear_thinking": False}
        if provider in ("chatgpt-plan", "chatgpt", "custom-openai"):
            assert uuid.UUID(first["prompt_cache_key"])
        if provider == "custom-openai":
            assert first["prompt_cache_key"] == session.stem
            assert ("stream_options" in first) == (scenario != "responses")
            if scenario != "responses":
                assert first["stream_options"] == {"include_usage": True}
        if provider == "chatgpt-plan":
            assert first["prompt_cache_key"] == session.stem
            assert counters["uncached_input_tokens"] == 1152
            assert round(counters["cache_hit_percent"], 2) == 45.45
            summary = subprocess.run([binary, "sessions", "usage", session.stem],
                                     cwd=work, env=env, text=True, capture_output=True, check=True)
            assert "Total tokens: 1176" in summary.stdout, summary.stdout
            if scenario == "automatic-cache":
                for path in root.glob("request-*.json"):
                    path.unlink()
                resumed = subprocess.run([*args[:-2], "--resume", session.stem, "-p", "Verify again."],
                                         cwd=work, env=env, text=True, capture_output=True, timeout=10)
                assert not (root / "failure").exists(), (root / "failure").read_text()
                assert resumed.returncode == 0, resumed.stderr
                followup = json.loads((root / "request-0.json").read_text())
                assert followup["prompt_cache_key"] == first["prompt_cache_key"]
                assert "Verify again." in str(followup["input"])
        if provider in ANTHROPIC:
            assert first["cache_control"] == first["system"][0]["cache_control"] == {"type": "ephemeral"}
        if provider in (*SHARED, "anthropic", "gemini", "xai"):
            assert counters["context_window"] == 1048576, counters
            cap = first.get("max_tokens", first.get("max_output_tokens",
                            first.get("generationConfig", {}).get("maxOutputTokens")))
            assert cap == 2048, cap
        if provider == "ollama-local":
            assert counters["context_window"] == first["options"]["num_ctx"] == 1048576, counters
            if scenario != "effort":
                assert "think" not in first
        if provider in ("huggingface", "openrouter"):
            assert first["parallel_tool_calls"] and first["tool_choice"] == "auto"
        if provider == "perplexity" or ("input" not in first and provider not in (*OLLAMA, *ANTHROPIC, "gemini")):
            assert counters["cost_usd"] == 0.0003

        if provider in ("huggingface", "chatgpt-plan") and scenario == "effort":
            # Use a second process to distinguish the disk cache from the in-process cache.
            cache = root / ("hf-model-limits.json" if provider == "huggingface" else "chatgpt-model-limits.json")
            assert all(value not in cache.read_text() for value in (KEY, PRIVATE, PROMPT, *EVIDENCE))
            for path in root.glob("request-*.json"):
                path.unlink()
            (root / "session").unlink(missing_ok=True)
            start = time.monotonic()
            repeated = subprocess.run(args, cwd=work, env=env, text=True, capture_output=True, timeout=10)
            warm = time.monotonic() - start
            if provider == "chatgpt-plan":
                fresh = json.loads((root / "request-0.json").read_text())
                assert fresh["prompt_cache_key"] != first["prompt_cache_key"]
            assert repeated.returncode == 0
            assert json.loads(repeated.stdout)["context_window"] == 1048576
            assert (root / "lookups").read_text().splitlines() == ["lookup"]
            print(f"{provider} synthetic catalog cold {cold:.3f}s, warm {warm:.3f}s, one lookup")


if __name__ == "__main__":
    if Path(sys.argv[0]).name == "curl":
        root = Path(os.environ["EIRENE_HOME"])
        try:
            curl(root)
        except Exception:
            (root / "failure").write_text(traceback.format_exc())
            sys.exit(22)
    else:
        binary = Path(sys.argv[1]).resolve()
        for scenario in ("automatic-cache", "breakpoint", "reject-breakpoint"):
            check(binary, "chatgpt-plan", scenario)
            print("chatgpt-plan", scenario, "passed")
        for provider in PROVIDERS:
            check(binary, provider)
            check(binary, provider, "effort")
            print(provider, "default and selected effort passed")
        for provider in ("custom-openai", "chatgpt", "perplexity"):
            check(binary, provider, "responses")
            print(provider, "Responses passed")
        for scenario in ("invalid", "duplicate", "partial", "rate", "quota", "budget", "overflow", "cancel", "crash"):
            check(binary, "custom-openai", scenario)
            print(scenario, "passed")
