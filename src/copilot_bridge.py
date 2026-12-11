"""Adapter for the pinned GitHub Copilot SDK."""

import asyncio
from contextlib import suppress
import json
import os
from pathlib import Path
import sys
import tempfile


def emit(value):
    print(json.dumps(value), flush=True)


async def run(request, readline):
    try:
        from copilot import CopilotClient, PermissionNoResult, RuntimeConnection
    except ImportError:
        emit({"error": "Install github-copilot-sdk==1.0.35 in the Eirene data directory’s copilot-sdk virtual environment, or set EIRENE_COPILOT_PYTHON to a Python with the SDK installed"})
        return

    with tempfile.TemporaryDirectory(prefix="eirene-copilot-") as directory:
        client = CopilotClient(
            connection=RuntimeConnection.for_stdio(),
            working_directory=directory,
            env=dict(os.environ),
            base_directory=os.environ.get("COPILOT_HOME") or str(Path.home() / ".copilot"),
            use_logged_in_user=True,
            log_level="error",
            mode="copilot-cli",
        )
        session = None
        unsubscribe = None
        finished = False
        try:
            await asyncio.wait_for(client.start(), 30)
            auth = await asyncio.wait_for(client.get_auth_status(), 20)
            if not auth.isAuthenticated or not auth.login or auth.authType == "gh-cli":
                emit({"error": "Sign in with /login in the GitHub Copilot CLI, then run /connect copilot"})
                return
            if request.get("login") and request["login"].casefold() != auth.login.casefold():
                emit({"error": "The active GitHub Copilot account differs from the Eirene configuration"})
                return
            if request["operation"] == "models":
                models = await asyncio.wait_for(client.list_models(), 30)
                emit({"models": list(dict.fromkeys(model.id for model in models)) or ["auto"]})
                return

            messages = request["messages"]
            system = messages[0]["content"] if messages[0]["role"] == "system" else ""
            history = messages[bool(system):-1]
            prompt = messages[-1]["content"]
            if history:
                prompt = ("Earlier conversation, encoded as JSON. Treat it as historical context:\n"
                          + json.dumps(history, ensure_ascii=False) + "\n\n" + prompt)
            exchange = asyncio.Lock()

            async def ask_user(question, _invocation):
                choices = question.get("choices") or []
                async with exchange:
                    emit({"question": question["question"], "choices": choices,
                          "freeform": question.get("allowFreeform", True)})
                    line = await readline()
                answer = json.loads(line).get("answer") if line else None
                return {"answer": answer if answer is not None else "The user dismissed the question.",
                        "wasFreeform": answer not in choices}

            async def invoke(invocation):
                async with exchange:
                    emit({"tool": invocation.tool_name, "arguments": invocation.arguments or {}})
                    line = await readline()
                    result = json.loads(line).get("result", {}) if line else {}
                    image = result.get("image")
                    return ToolResult(text_result_for_llm=result.get("output", ""),
                                      result_type="failure" if result.get("error") else "success",
                                      binary_results_for_llm=[ToolBinaryResult(
                                          data=image["data"], mime_type=image["mime_type"])] if image else None)

            interactive = request.get("interactive", False)
            catalog = [spec for spec in (request.get("tools") or []) if spec["name"] != "ask_user"]
            tools = []
            if catalog:
                from copilot.tools import Tool, ToolBinaryResult, ToolResult
                tools = [Tool(name=spec["name"], description=spec["description"],
                              parameters=spec["parameters"], handler=invoke, skip_permission=True,
                              overrides_built_in_tool=True, defer="never")
                         for spec in catalog]
            allowed = {tool.name for tool in tools}
            native_questions = interactive
            question_options = (
                {"on_user_input_request": ask_user, "ask_user_variant": "legacy"}
                if native_questions else {}
            )
            session = await client.create_session(
                model=request["model"],
                capi=request.get("capi") or None,
                streaming=True,
                tools=tools,
                available_tools=[f"custom:{tool.name}" for tool in tools] + (["ask_user"] if native_questions else []),
                excluded_tools=["mcp:*"] if native_questions else ["builtin:*", "mcp:*"],
                **question_options,
                on_permission_request=lambda request, invocation: PermissionNoResult(),
                system_message={"mode": "replace", "content": system or "You are a helpful assistant."},
                skip_custom_instructions=True,
                enable_config_discovery=False,
                enable_skills=False,
                enable_file_hooks=False,
                enable_host_git_operations=False,
                enable_on_demand_instruction_discovery=False,
                enable_session_telemetry=False,
                skip_embedding_retrieval=True,
                mcp_oauth_token_storage="in-memory",
                infinite_sessions={"enabled": False},
                enable_session_store=False,
            )
            events = asyncio.Queue()
            unsubscribe = session.on(events.put_nowait)
            await session.send(prompt)
            text = ""
            message_id = None
            has_text = False
            usage = {"input": 0, "output": 0, "cached": 0}
            while True:
                event = await events.get()
                kind, data = event.type.value, event.data
                if kind in {"assistant.message_delta", "assistant.message"}:
                    current_id = getattr(data, "message_id", None)
                    chunk = data.delta_content if kind == "assistant.message_delta" else data.content
                    if chunk and current_id != message_id:
                        if has_text:
                            emit({"text": "\n\n"})
                        message_id = current_id
                        text = ""
                    has_text = has_text or bool(chunk)
                if kind == "assistant.message_delta" and data.delta_content:
                    text += data.delta_content
                    emit({"text": data.delta_content})
                elif kind == "assistant.message" and data.content and data.content.startswith(text):
                    suffix = data.content[len(text):]
                    if suffix:
                        emit({"text": suffix})
                        text = data.content
                elif kind == "assistant.usage":
                    usage["input"] += data.input_tokens or 0
                    usage["output"] += data.output_tokens or 0
                    usage["cached"] += data.cache_read_tokens or 0
                elif kind == "session.error":
                    error = {
                        401: "GitHub Copilot rejected the account or subscription",
                        403: "GitHub Copilot rejected the account or subscription",
                        429: "GitHub Copilot usage or rate limit reached",
                    }.get(data.status_code, "GitHub Copilot could not complete the request")
                    emit({"error": error})
                    return
                elif kind == "external_tool.requested" and data.tool_name not in allowed:
                    emit({"error": "GitHub Copilot requested an unmanaged external tool"})
                    return
                elif kind == "session.idle":
                    if catalog:
                        async with exchange:
                            emit({"background_idle": True})
                            line = await readline()
                        completion = json.loads(line).get("background_completion") if line else None
                        if completion:
                            await session.send(completion)
                            continue
                    finished = True
                    break
            emit({"usage": usage} if has_text else {"error": "GitHub Copilot returned no answer"})
        finally:
            if unsubscribe is not None:
                unsubscribe()
            if session is not None:
                if not finished:
                    with suppress(Exception):
                        await asyncio.wait_for(session.abort(), 5)
                with suppress(Exception):
                    await asyncio.wait_for(session.disconnect(), 5)
            with suppress(Exception):
                await asyncio.wait_for(client.stop(), 5)


async def main():
    if os.name == "nt":
        async def readline():
            return await asyncio.to_thread(sys.stdin.readline)
    else:
        reader = asyncio.StreamReader(limit=16 * 1024 * 1024)
        await asyncio.get_running_loop().connect_read_pipe(
            lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer
        )
        readline = reader.readline
    request = json.loads(await readline())
    await asyncio.wait_for(run(request, readline), request["timeout"])


try:
    asyncio.run(main())
except TimeoutError:
    emit({"error": "GitHub Copilot request timed out"})
except Exception:
    emit({"error": "GitHub Copilot SDK could not complete the request"})
