#!/usr/bin/env python3
"""Exercise the advertised Unix headless tools through a simulated model and services."""

import os,sys,json,subprocess,tempfile,base64,re,time,traceback
from pathlib import Path
PNG="iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR42mNgAAAAAgABSK+kcQAAAABJRU5ErkJggg=="
ID="a"*32
URL="https://93.184.216.34/"
EXAMPLES=[
 ("read",{"path":"fixture.txt"},"hello world"),
 ("workspace_context",{"pattern":"world","path":".","context_lines":1},"fixture.txt:1"),
 ("read",{},"Missing required tool arguments: path"),
 ("read",{"path":"."},"fixture.txt"),
 ("glob",{"path":".","pattern":"*.txt"},"fixture.txt"),
 ("grep",{"path":".","pattern":"world"},"hello world"),
 ("grep",{"path":"fixture.txt","pattern":"world"},"hello world"),
 ("read",{"path":"fixture.txt","offset":1,"limit":1},"1: hello world"),
 ("read",{"path":"fixture.txt","offset":1,"limit":1},"1: hello world"),
 ("grep",{"path":"sample.txt","pattern":"middle","context":1,"limit":1},"3  after"),
 ("read",{"path":"large.log","offset":20001,"limit":1},"20001: last line"),
 ("read",{"path":"large.log","tail":True,"limit":1},"20001: last line"),
 ("read_image",{"path":"sample.png"},"Loaded workspace image"),
 ("read_attachment",{"attachment_id":ID},"attachment evidence"),
 ("write",{"path":"write.txt","content":"new file\n"},"Updated"),
 ("edit",{"path":"write.txt","oldString":"new file","newString":"first edit"},"Updated"),
 ("edit_files",{"edits":[{"path":"write.txt","old_string":"first edit","new_string":"batch edit"}]},"Updated"),
 ("shell",{"command":"pwd","workdir":"sample dir","timeout":30000},"sample dir"),
 ("shell",{"command":"printf 'command output\\n'"},"command output"),
 ("start_process",{"command":"sleep 8"},"Process started:"),
 ("list_processes",{},"sleep 8"),("poll_process",{},"sleep 8"),
 ("stop_process",{},"Stop requested"),
 ("plan",{"action":"set","objective":"fixture plan","steps":[{"text":"step one"}]},"fixture plan"),
 ("remember",{"fact":"This workspace is a fixture."},"note"),
 ("ask_agent",{"prompt":"child fixture"},"child responded"),
 ("delegate_tasks",{"tasks":[{"name":"Checker","prompt":"child fixture","read_only":True}]},"child responded"),
 ("mcp_0_0",{},"MCP fixture output"),
 ("web_search",{"query":"safe fixture"},"Tavily fixture"),
 ("web_search",{"query":"second fixture"},"Exa evidence"),
 ("web_search",{"query":"tavily fails"},"Exa evidence"),
 ("web_search",{"query":"exa empty"},"Tavily fixture"),
 ("web_fetch",{"url":URL},"fetch fixture"),
 ("http_request",{"url":URL,"method":"GET"},"HTTP fixture"),
 ("browser_inspect",{"url":URL},"browser fixture"),
 ("browser_interact",{"url":URL,"actions":[{"action":"text","selector":"body"}]},"browser fixture"),
 ("browser_screenshot",{"url":URL,"path":"screenshot.png"},"Saved"),
 ("language_diagnostics",{"path":"test.c"},"fixture diagnostic"),
 ("symbol_info",{"path":"test.c","line":1,"column":3},"definition fixture"),
 ("apply_patch",{"patch":"diff --git a/write.txt b/write.txt\n--- a/write.txt\n+++ b/write.txt\n@@ -1 +1 @@\n-batch edit\n+patch edit\ndiff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+new file\n"},"Applied patch"),
 ("apply_patch",{"patch":"*** Begin Patch\n*** Add File: nested folder/created.txt\n+first\n+old\n+last\n*** Add File: transient.txt\n+temporary\n*** End Patch"},"Applied patch"),
 ("apply_patch",{"patch":"*** Begin Patch\n*** Update File: nested folder/created.txt\n*** Move to: nested folder/moved.txt\n@@\n first\n-old\n+new\n last\n*** Delete File: transient.txt\n*** End Patch"},"Applied patch"),
 ("read",{"path":"nested folder/moved.txt"},"2: new"),
 ("start_process",{"command":"read -r line && printf 'stdin received %s\\n' \"$line\"","interactive":True},"Process started:"),
 ("write_stdin",{"input":"fixture text\n"},"Queued"),
 ("poll_process",{},"stdin received fixture text"),
 ("list_mcp_resources",{"server":"resources"},"fixture://note"),
 ("list_mcp_resource_templates",{"server":"fixture","cursor":"page-2"},"fixture://{name}"),
 ("read_mcp_resource",{"server":"fixture","uri":"fixture://note"},"resource contents"),
 ("manage_agent",{"action":"start","name":"Live","prompt":"slow child fixture"},"agent_id"),
 ("manage_agent",{"action":"send","prompt":"child follow-up fixture"},'"follow_up_queued":true'),
 ("manage_agent",{"action":"wait","wait_seconds":5},"follow-up responded"),
 ("manage_agent",{"action":"list"},"completed"),
 ("manage_agent",{"action":"start","name":"Writer","write_workspace":True,"prompt":"worktree writer fixture"},"agent_id"),
 ("manage_agent",{"action":"wait","wait_seconds":5},"worktree written"),
 ("manage_agent",{"action":"diff"},"+worktree content"),
]
def curl():
    args=sys.argv[1:]
    raw=sys.stdin.read()
    url=args[args.index("--url")+1] if "--url" in args else ""
    if url in {"https://api.tavily.com/search", "https://api.exa.ai/search"}:
        payload=json.loads(args[args.index("--data-binary")+1])
        with Path(os.environ["EIRENE_HOME"],"search-order").open("a") as log:
            print(url.split(".")[1], file=log)
        if url=="https://api.exa.ai/search":
            assert raw.strip()=="Authorization: Bearer exa-fixture-value"
            assert payload["numResults"]==5 and payload["contents"]["highlights"]
            if payload["query"]=="exa empty":
                print('{"results":[]}'); return
            print(json.dumps({"results":[{"title":"Exa fixture","url":URL,"highlights":["one","Exa evidence"]}]})); return
        assert raw.strip()=="Authorization: Bearer tvly-fixture-value"
        if payload["query"]=="tavily fails": sys.exit(22)
        print(json.dumps({"results":[{"title":"Tavily fixture","url":URL,"content":"evidence"}]})); return
    if url==URL:
        print("<body>fetch fixture</body>"); return
    if any(line.startswith('url = "https://93.') for line in raw.splitlines()):
        print("HTTP fixture\nHTTP 200"); return
    if url.startswith("http://127.0.0.1:"):
        route=url.split("/",3)[-1]
        if route=="session": value={"sessionId":"fixture"}
        elif route.endswith("/element"): value={"element-6066-11e4-a52e-4f735466cecf":"body"}
        elif route.endswith("/text"): value="browser fixture"
        elif route.endswith("/screenshot"): value=PNG
        else: value={}
        print(json.dumps({"value":value})); return
    if url.endswith(("/api/show", "/api/ps")) or (not raw and "/api/" in url):
        print("{}\nHTTP_STATUS=200"); return
    request=json.loads(raw)
    messages=request["messages"]
    prompt=next((m.get("content","") for m in reversed(messages) if m["role"]=="user"),"")
    if "worktree writer fixture" in prompt:
        if any(m["role"]=="tool" for m in messages):
            reply={"content":"worktree written"}
        else:
            reply={"content":"","tool_calls":[{"function":{"name":"write","arguments":{"path":"agent-new.txt","content":"worktree content\n"}}}]}
    elif "child fixture" in prompt:
        assert {t["function"]["name"] for t in request["tools"]} == {"read","grep","glob"}
        assert "This session has no shell" in str(messages)
        if "slow child fixture" in messages[-1].get("content",""): time.sleep(0.8)
        reply={"content":"child responded"}
    elif any("child follow-up fixture" in m.get("content","") for m in messages if m["role"]=="user"):
        assert any(m["role"]=="assistant" and m.get("content")=="child responded" for m in messages)
        reply={"content":"follow-up responded"}
    else:
        results=[m["content"] for m in messages if m["role"]=="tool" and m.get("tool_name")]
        # Keep fixture state independently of the model's rolling history.
        state=Path(os.environ["EIRENE_HOME"],"fixture-results.json")
        if state.exists():
            assert results, ("Missing latest tool result", len(json.loads(state.read_text())), prompt[:100],
                             [(m.get("role"), m.get("tool_name")) for m in messages[-8:]])
            results=json.loads(state.read_text()) + [results[-1]]
        state.write_text(json.dumps(results))
        if not results:
            names={t["function"]["name"] for t in request["tools"]}
            assert names=={row[0] for row in EXAMPLES},names
        for (name,_,expected),actual in zip(EXAMPLES,results):
            if expected.lower() not in actual.lower(): Path(os.environ["EIRENE_HOME"],"fixture-error").write_text(repr((name,expected,actual))); raise SystemExit(1)
        i=len(results)
        if i==len(EXAMPLES): reply={"content":"all fixture tools returned"}
        else:
            name,params,_=EXAMPLES[i]
            if name in ("poll_process","stop_process","write_stdin"):
                process=next(row for row in reversed(results) if row.startswith("Process started:"))
                params={**params,"process_id":re.search(r"Process started: (\S+)",process)[1]}
                if name=="poll_process" and i>25: time.sleep(0.1)
            if name=="manage_agent" and params["action"] in ("send","wait","diff"):
                agent=next(json.loads(row) for row in reversed(results) if row.startswith('{"agent_id":'))
                params={**params,"agent_id":agent["agent_id"]}
            reply={"content":"","tool_calls":[{"function":{"name":name,"arguments":params}}]}
    print(json.dumps({"message":reply,"done":True,"eval_count":3}))
    print("HTTP_STATUS=200",end="")
def stdio():
    resources_only = "--resources-only" in sys.argv
    for line in sys.stdin:
        row=json.loads(line)
        if "id" not in row: continue
        result={"protocolVersion":"2024-11-05","capabilities":{"tools":{},"resources":{}}}
        if resources_only:
            result["capabilities"].pop("tools")
            assert not row["method"].startswith("tools/")
        if row["method"]=="tools/list": result={"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}
        if row["method"]=="tools/call": result={"content":[{"type":"text","text":"MCP fixture output"}]}
        if row["method"]=="resources/list": result={"resources":[{"uri":"fixture://note","name":"Note"}],"nextCursor":"page-2"}
        if row["method"]=="resources/templates/list":
            assert row["params"]=={"cursor":"page-2"}
            result={"resourceTemplates":[{"uriTemplate":"fixture://{name}","name":"Note template"}]}
        if row["method"]=="resources/read":
            assert row["params"]=={"uri":"fixture://note"}
            result={"contents":[{"uri":"fixture://note","text":"resource contents"}]}
        print(json.dumps({"jsonrpc":"2.0","id":row["id"],"result":result}),flush=True)
def lsp():
    while header:=sys.stdin.buffer.readline():
        size=int(header.split(b":",1)[1]); sys.stdin.buffer.readline()
        row=json.loads(sys.stdin.buffer.read(size))
        if "id" not in row: continue
        result={"capabilities":{"diagnosticProvider":{}}}
        if row["method"]=="textDocument/diagnostic": result={"items":[{"message":"fixture diagnostic"}]}
        if row["method"]=="textDocument/definition": result={"uri":"definition fixture"}
        body=json.dumps({"jsonrpc":"2.0","id":row["id"],"result":result}).encode()
        sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode()+body);sys.stdout.buffer.flush()
def main(binary):
    binary=Path(binary).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp); workspace=root/"work"; workspace.mkdir(); home=root/"data"; home.mkdir()
        (workspace/"sample dir").mkdir()
        (workspace/"sample.txt").write_text("before\nmiddle\nafter\n")
        (workspace/"fixture.txt").write_text("hello world")
        (workspace/"large.log").write_text("another line\n"*20000+"last line")
        (workspace/"sample.png").write_bytes(base64.b64decode(PNG))
        (workspace/"test.c").write_text("int x;\n")
        subprocess.run(["git","init","-q",workspace],check=True)
        subprocess.run(["git","-C",workspace,"add","fixture.txt","test.c"],check=True)
        subprocess.run(["git","-C",workspace,"-c","user.name=Fixture","-c","user.email=fixture@example.test","commit","-qm","Fixture"],check=True)
        for name in ("curl","mcp-fixture","chromedriver","clangd"):
            path=(workspace if name=="clangd" else root)/name
            path.write_text("#!/usr/bin/python3\n"+Path(__file__).read_text()); path.chmod(0o755)
        (home/"attachments").mkdir(); (home/"attachments"/(ID+".bin")).write_text("attachment evidence")
        (home/"sessions").mkdir()
        (home/"sessions/audit.jsonl").write_text("\n".join(map(json.dumps,[
            {"t":"meta","id":"audit","sandbox":str(workspace)},
            {"t":"user","content":"attachment","files":[{"id":ID,"name":"fixture.txt","mime_type":"text/plain"}]},
            {"t":"assistant","content":"attached"}]))+"\n")
        (home/"config.json").write_text(json.dumps({
            "connection":{"provider":"ollama-local","model":"fixture","providers":{"ollama-local":{"base_url":"http://localhost:11434"}}},
            "providers":{"ollama-local":{"request_compression":"off"}},
            "mcp_servers":{
                "fixture":{"command":[str(root/"mcp-fixture")]},
                "resources":{"command":[str(root/"mcp-fixture"),"--resources-only"]},
            },
            "mcp_enabled":{"fixture":True,"resources":True}}))
        env=dict(os.environ,EIRENE_HOME=str(home),TAVILY_API_KEY="tvly-fixture-value",EXA_API_KEY="exa-fixture-value",
                 PATH=f"{root}:{workspace}:{os.environ['PATH']}")
        for name in ("fixture","resources"):
            subprocess.run([binary,"mcp","trust",name],cwd=workspace,env=env,input="1\n",text=True,check=True,capture_output=True)
        result=subprocess.run([binary,"--tools","read,edit,commands,web,mcp,agents","--resume","audit","--mode","auto","--access","full-access","--mcp","fixture,resources","--max-steps","64","--timeout","75","-p","audit fixture","--json"],
                              cwd=workspace,env=env,capture_output=True,text=True,timeout=85)
        if result.returncode:
            row=json.loads(result.stdout)
            print([(t.get("name"),t.get("output")) for t in row.get("tool_calls",[])][-4:])
            print(result.stderr); print((home/"fixture-error").read_text() if (home/"fixture-error").exists() else "no fixture assertion"); raise SystemExit(1)
        report=json.loads(result.stdout)
        assert report["output"]=="all fixture tools returned",result.stdout
        assert (home/"search-order").read_text().split()==["tavily","exa","tavily","exa","exa","tavily"]
        assert report["invalid_tool_calls"]==1, report
        assert {"write.txt", "new.txt", "nested folder/created.txt", "nested folder/moved.txt",
                "transient.txt"}.issubset(report["files_edited"]), report["files_edited"]
        assert report["verification"]["successful_edit_calls"] >= 6
        assert report["verification"]["unresolved_checks"] == 0
        assert (workspace/"screenshot.png").read_bytes().startswith(b"\x89PNG")
        assert (workspace/"write.txt").read_text()=="patch edit\n"
        assert (workspace/"new.txt").read_text()=="new file\n"
        assert (workspace/"nested folder/moved.txt").read_text()=="first\nnew\nlast\n"
        assert not (workspace/"nested folder/created.txt").exists()
        assert not (workspace/"transient.txt").exists()
        assert not (workspace/"agent-new.txt").exists()
        assert list((home/"agent-worktrees").glob("*/agent-new.txt"))[0].read_text()=="worktree content\n"
        print(f"Passed {len(EXAMPLES)} headless tool calls across {len({name for name, _, _ in EXAMPLES})} tool names")
if __name__=="__main__":
    match Path(sys.argv[0]).name:
        case "curl":
            try:
                curl()
            except Exception:
                (Path(os.environ["EIRENE_HOME"])/"fixture-error").write_text(traceback.format_exc())
                raise
        case "mcp-fixture": stdio()
        case "clangd": lsp()
        case "chromedriver": os.execl("/bin/sleep","sleep","80")
        case _: main(sys.argv[1])
