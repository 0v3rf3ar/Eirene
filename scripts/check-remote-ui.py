"""Run with python3 scripts/check-remote-ui.py and a local chromedriver on port 9515."""
import base64
import json
import os
import time
from pathlib import Path
import urllib.request

src = Path(__file__).resolve().parents[1] / "src"
driver = "http://127.0.0.1:" + os.getenv("CHROMEDRIVER_PORT", "9515") + "/session"


def request(path, data):
    with urllib.request.urlopen(urllib.request.Request(driver + path, json.dumps(data).encode(), {"Content-Type": "application/json"}), timeout=20) as response:
        return json.load(response)["value"]


def run(script):
    return request(session + "/execute/sync", {"script": script, "args": []})


html = (src / "remote_control.html").read_text().replace('<script src="app.js" defer></script>', '')
script = (src / "remote_control.js").read_text()
fixture = """
const frame = {buffered:true, back:0, rows:[], messages:[
  {id:0,role:"user",text:"How do I run the tests?"},
  {id:1,role:"tool",text:"Read Cargo.toml\\n[package]",state:"Done"},
  {id:2,role:"assistant",tokens:[["p"],"Run the ",["strong"],"Rust tests",null," from the project directory.",null,
    ["source","bash",[["#b48ead","cargo"],["#a3be8c"," test --locked"]]],["a","javascript:alert(1)"],"Unsafe link",null]}
]};
let sentState = false;
window.fetch = async route => route === "state" && sentState ? new Response(null,{status:304}) : new Response(JSON.stringify(route === "providers" ? [
  {provider:"Local",name:"Ollama Local",model:"Qwen"},
  {provider:"custom-openai",name:"Custom OpenAI-compatible",host:"localhost:7080",model:"gemma4"},
  {provider:"deepseek",name:"DeepSeek",model:"deepseek-chat"}
] : {status:(sentState=true,"ready"), title:"eirene", conversation:frame,frame:{rows:["TERMINAL"]},
  info:{model:"Qwen",mode:"Plan",provider:"Local",minutes:5,usage:{input_tokens:9281,output_tokens:573,context_percent:37}},
  commands:[["/btw","Ask a side question"],["/usage","Session usage"],["/plan","View the plan"],["/diff","Changes"],["/help","Help"]], artifacts:[["1","Preview"]]}));
"""
page = html.replace("</body>", "<script>" + fixture + script + "</script></body>")
url = "data:text/html;base64," + base64.b64encode(page.encode()).decode()


def capture(label, width):
    if os.getenv("RC_SCREENSHOTS"):
        Path(os.environ["RC_SCREENSHOTS"], f"{label}-{width}.png").write_bytes(
            base64.b64decode(json.load(urllib.request.urlopen(driver + session + "/screenshot"))["value"]))


def cdp(cmd, **params):
    return request(session + "/goog/cdp/execute", {"cmd": cmd, "params": params})


def touch(*steps):
    for index, points in enumerate(steps):
        cdp("Input.dispatchTouchEvent", type="touchStart" if index == 0 else "touchMove",
            touchPoints=[{"x": x, "y": y, "id": i} for i, (x, y) in enumerate(points)])
        time.sleep(.035)
    cdp("Input.dispatchTouchEvent", type="touchEnd", touchPoints=[])
    time.sleep(.25)


def keyboard_check():
    # Simulate iOS resizing the visual viewport, then panning it separately
    # to reveal the focused input. Leave the layout viewport at its full size.
    run("""
        el("message").focus();
        window.vv = visualViewport;
        window.setView = (height, top, event) => {
          Object.defineProperties(vv, {
            height:{configurable:true,value:height},
            offsetTop:{configurable:true,value:top}
          });
          vv.dispatchEvent(new Event(event));
        };
        setView(400,0,"resize");
    """)
    time.sleep(.1)
    run('el("message").value = "A long draft ".repeat(24); showCommands()')
    for offset in (185, 272, 0):
        run(f'setView(400,{offset},"scroll")')
        time.sleep(.1)
        gap, top = run("""
          return [vv.offsetTop+vv.height-el("compose").getBoundingClientRect().bottom,
            el("workspace").getBoundingClientRect().top-vv.offsetTop];
        """)
        assert 0 <= gap <= 17 and abs(top) <= 1, (gap, top)
    run('el("message").blur(); setView(innerHeight,185,"resize")')
    time.sleep(.1)
    assert run('return document.body.getBoundingClientRect().top === 0')
    run("""
        el("message").value = "";
        showCommands();
        delete vv.height;
        delete vv.offsetTop;
        vv.dispatchEvent(new Event("resize"));
    """)
    time.sleep(.5)
    assert run('return Math.abs(document.body.getBoundingClientRect().bottom - vv.height) < 2')


session = "/" + request("", {"capabilities": {"alwaysMatch": {
    "browserName": "chrome", "goog:chromeOptions": {"args": ["--headless", "--disable-gpu"]}
}}})["sessionId"]
try:
    for width in (1280, 768, 390):
        request(session + "/goog/cdp/execute", {"cmd": "Emulation.setDeviceMetricsOverride",
                "params": {"width": width, "height": 844, "deviceScaleFactor": 1, "mobile": width < 500}})
        cdp("Emulation.setTouchEmulationEnabled", enabled=width < 850, maxTouchPoints=5)
        request(session + "/url", {"url": url})
        assert run('return !el("closeNav")')
        if width == 390:
            keyboard_check()
        if width < 850:
            touch([(120, 330), (180, 330)], [(80, 330), (220, 330)], [(45, 330), (260, 330)])
            assert run('return visualViewport.scale === 1')
            touch([(34, 30)])
            assert run('return !drawer.hidden && el("workspace").inert')
            touch([(180, 440)], [(177, 395)], [(171, 305)])
            assert run('return !drawer.hidden')
            touch([(250, 300)], [(210, 300)], [(135, 305)], [(50, 304)])
            assert run('return drawer.hidden && !el("workspace").inert')
            touch([(34, 30)])
            assert run('return !drawer.hidden')
            touch([(width-20, 350)])
            assert run('return drawer.hidden && !el("workspace").inert')
        else:
            run('sidebar(true); el("chat").click()')
            assert run('return drawer.hidden')
        run("""
          const dt = new DataTransfer();
          const canvas = document.createElement('canvas');
          canvas.width = canvas.height = 32;
          const ctx = canvas.getContext("2d");
          for (let i=0;i<8;i++) {
            ctx.fillStyle = 'hsl(' + i*40 + ',65%,50%)';
            ctx.fillRect(0,0,32,32);
            const bytes = Uint8Array.from(atob(canvas.toDataURL().split(",")[1]), c => c.charCodeAt(0));
            dt.items.add(new File([bytes],i+'.png',{type:'image/png'}));
          }
          el("file").files = dt.files;
          el("file").dispatchEvent(new Event('change'));
        """)
        assert run('return el("attachment").querySelector(".photos span").textContent === "+6"')
        run('el("attachment").querySelector(".photos span").click()')
        assert run('return viewer.open && el("photoDownload").download === "2.png"')
        assert run('return viewer.clientWidth === innerWidth && viewer.scrollWidth === viewer.clientWidth')
        if width == 390:
            touch([(280, 300)], [(190, 300)], [(90, 300)])
        else:
            run('el("photoNext").click()')
        assert run('return el("photoCount").textContent === "4 / 8"')
        run('el("photoRemove").click()')
        assert run('return el("photoCount").textContent === "4 / 7" && el("photoDownload").download === "4.png"')
        run('viewer.close(); while (uploads.length) removeUpload(uploads[0])')
        assert run('return el("attachment").hidden')
        assert run('return document.querySelectorAll("#rows article").length') == 3
        assert run('return !document.querySelector("article a").hasAttribute("href")')
        assert run('return el("workspace").scrollWidth === el("workspace").clientWidth')
        run('el("nav").click()')
        assert run('return el("sidebar").innerText.includes("Settings") && !el("sidebar").innerText.includes("/diff")')
        time.sleep(.22)
        capture("sidebar",width)
        run('el("openSession").click()')
        assert run('return el("sessionDialog").open && el("sessionModel").innerText === "Qwen"')
        capture("session",width)
        run('el("changeModel").click()')
        assert run('return models.open && modelRows.length === 3')
        capture("providers",width)
        run('searchModels.value="gemma"; renderModels()')
        assert run('return modelList.children.length === 1 && modelList.innerText.includes("localhost")')
        run('syncModels({...snapshot,prompt:{kind:"models",title:"Ollama models",id:"models1",choices:[["Qwen current","Qwen"],["Gemma","Gemma"]]}})')
        assert run('return models.open && modelList.querySelector(".active").innerText.includes("Qwen")')
        run('modelRows.push(...Array.from({length:500},(_,i)=>({label:"Other "+i}))); renderModels()')
        assert run('return modelList.children.length===60')
        run('modelList.scrollTop=modelList.scrollHeight; modelList.onscroll()')
        assert run('return modelList.children.length===120')
        run('searchModels.value="Other 499"; renderModels()')
        assert run('return modelList.children.length===1 && modelList.innerText.includes("499")')
        run('searchModels.value="gem"; renderModels()')
        assert run('return modelList.children.length===1 && modelList.innerText.includes("Gemma")')
        run('syncModels({...snapshot,prompt:{kind:"reasoning",title:"Reasoning level",id:"reason1",selected:1,choices:[["Low","low"],["High","high"]]}})')
        assert run('return modelList.querySelector(".active").innerText.includes("High")')
        run('syncModels(snapshot); if (compact.matches) sidebar(true); el("openSettings").click()')
        capture("settings",width)
        assert run('return getComputedStyle(el("settingsDialog")).borderWidth === "0px" && getComputedStyle(theme).borderWidth === "0px"')

        assert run('return el("settingsDialog").open && getComputedStyle(el("settingsDialog"),"::backdrop").backdropFilter.includes("blur")')
        run('el("settingsDialog").querySelector("button").click(); if (compact.matches) sidebar(true); el("openUsage").click()')
        assert run('return usageDialog.open && usageDialog.offsetHeight < 600')
        time.sleep(.16)
        capture("usage",width)
        assert run('return el("usage").innerText.includes("573") && el("info").textContent.includes("Local")')
        run('usageDialog.querySelector("button").click(); if (compact.matches) sidebar(false); document.querySelector("#rows summary").click()')
        run('frame.messages[2].tokens.push(" More"); showConversation(frame)')
        assert run('return document.querySelector("#rows details").open && el("rows").innerText.includes("More")')
        run('el("message").value="/di"; showCommands()')
        assert run('return el("commands").children.length === 1')
        run('el("message").value=""; showCommands()')
        capture("rc", width)
        run('el("message").value="/"; showCommands()')
        assert run('return new Set([...el("commands").querySelectorAll("strong")].map(b=>getComputedStyle(b).color)).size > 2')
        capture("commands",width)
        run('el("message").value=""; showCommands(); theme.value="dark"; theme.onchange(); showPrompt({id:1,kind:"approval",title:"Run cargo test --locked?",reason:"Check the updated parser before continuing.",choices:[["Allow once","yes"],["Always allow this tool","always"],["Deny","no"]]}); el("prompt").scrollIntoView()')
        assert run('return el("prompt").dataset.kind === "approval" && el("prompt").querySelector(".reason")')
        capture("approval",width)
        assert run('return !el("prompt").hidden && getComputedStyle(document.documentElement).colorScheme === "dark"')
        run('showPrompt(null); theme.value="light"; theme.onchange()')
        run('sidebar(false); showConversation({...frame,messages:[]})')
        capture("welcome", width)
        assert run('return !el("welcome").hidden')
        run('snapshot.panel={title:"Changes",files:[{path:"test.rs",added:1,removed:0,lines:[["+","new"]]}]}; showConversation(frame)')
        assert run('return el("panel").querySelector(".add").innerText.includes("new") && !document.body.innerText.includes("TERMINAL")')
        run('snapshot.panel=null; snapshot.prompt={id:"1",kind:"question",title:"Continue?",choices:[["Yes","yes"],["No","no"]],freeform:true}; showConversation(frame)')
        assert run('return el("chat").contains(el("prompt")) && el("prompt").querySelectorAll("button").length===3')
        run('frame.messages.push({id:3,role:"user",text:"X".repeat(140000)}); showConversation(frame)')
        assert run('return el("rows").lastChild.textContent.length===140000 && !document.querySelector(".row")')
        assert run('return document.querySelector(".assistant pre").textContent === "cargo test --locked"')
        run('snapshot.prompt=null; showConversation(frame); selectCommand("/btw")')
        assert run('return sideDialog.open && !el("ask").hidden')
        run('snapshot.panel={kind:"btw",title:"Side question",content:{tokens:[["p"],"Streaming",null]},pending:true};showConversation(frame)')
        assert run('return sideDialog.open && el("answer").innerText.includes("Streaming") && el("panel").hidden')
        run('sideDialog.querySelector("button").click(); snapshot.panel.pending=false; showConversation(frame)')
        assert run('return !sideDialog.open')
        print(f"Passed at {width}px")
finally:
    urllib.request.urlopen(urllib.request.Request(driver + session, method="DELETE"))
