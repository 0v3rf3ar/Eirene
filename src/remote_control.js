const el = (id) => document.getElementById(id);

let revision = "";
let previousPrompt = "";
let previousArtifacts = "";
let pending = 0;
let lastAction = Promise.resolve();
function showError(message) {
  el("problem").textContent = message;
  el("error").hidden = false;
}
el("clear").onclick = () => { el("error").hidden = true; };
let snapshot = null;

async function post(route, data) {
  const response = await fetch(route, {
    method: "POST",
    headers: {"Content-Type": "application/json"},
    body: JSON.stringify(data)
  });
  if (!response.ok) throw new Error(await response.text() || "Request failed");
}

async function action(data) {
  // Keep taps made during a resize or scroll, in the order they arrived.
  pending++;
  const request = lastAction.then(() => post("action", data));
  lastAction = request.catch(() => {});
  try {
    await request;
    return true;
  } catch (error) {
    showError(error.message);
    return false;
  } finally {
    pending--;
  }
}

const compact = matchMedia("(max-width:850px)");
const drawer = el("sidebar");
const shade = el("shade");
let swipe = null;
function resetSwipe() {
  swipe = null;
  drawer.removeAttribute("data-dragging");
  drawer.style.removeProperty("transform");
  shade.style.removeProperty("opacity");
}
function sidebar(open) {
  resetSwipe();
  drawer.hidden = !open;
  drawer.inert = !open;
  el("workspace").inert = open && compact.matches;
  el("nav").setAttribute("aria-expanded", String(open));
  if (open) drawer.focus({preventScroll:true});
  else if (document.activeElement === document.body || drawer.contains(document.activeElement)) {
    el("nav").focus({preventScroll:true});
  }
}
const nav = el("nav");
nav.onclick = () => sidebar(drawer.hidden);
// Handle taps directly so the first tap after a swipe also opens the drawer.
nav.addEventListener("touchend", event => {
  const point = event.changedTouches[0];
  if (!event.cancelable || event.touches.length || !point) return;
  event.preventDefault();
  if (nav.contains(document.elementFromPoint(point.clientX,point.clientY))) sidebar(drawer.hidden);
},{passive:false});
shade.onclick = () => sidebar(false);
el("chat").addEventListener("click", () => {
  if (!drawer.hidden && window.getSelection().isCollapsed) sidebar(false);
});
compact.onchange = () => sidebar(false);
document.addEventListener("keydown", event => {
  if (event.key === "Escape" && !drawer.hidden && !document.querySelector("dialog[open]")) sidebar(false);
});

// Wait for a horizontal gesture before capturing. Taps and vertical scrolling stay native.
drawer.addEventListener("pointerdown", event => {
  if (event.pointerType === "mouse" || !event.isPrimary) return;
  swipe = {id:event.pointerId,x:event.clientX,y:event.clientY,time:event.timeStamp,width:drawer.offsetWidth};
});
drawer.addEventListener("pointermove", event => {
  if (swipe?.id !== event.pointerId) return;
  const dx = swipe.x - event.clientX;
  if (!swipe.dragging) {
    if (Math.abs(event.clientY - swipe.y) > Math.max(8,dx) || dx < -8) return resetSwipe();
    if (dx < 9) return;
    drawer.setPointerCapture(event.pointerId);
    drawer.dataset.dragging = "";
    swipe.dragging = true;
  }
  drawer.style.transform = "translate3d(" + Math.min(0,-dx) + "px,0,0)";
  shade.style.opacity = String(Math.max(0,1-dx/swipe.width));
});
drawer.addEventListener("pointerup", event => {
  if (swipe?.id !== event.pointerId) return;
  const dx = swipe.x - event.clientX;
  const flick = dx > 35 && dx > (event.timeStamp - swipe.time)*0.45;
  if (swipe.dragging && (dx >= swipe.width*0.25 || flick)) sidebar(false);
  else resetSwipe();
});
drawer.addEventListener("pointercancel",resetSwipe);
drawer.addEventListener("lostpointercapture", event => {
  if (event.target === drawer && event.pointerId === swipe?.id) resetSwipe();
});

// WebKit may allow gesture zoom even with the mobile viewport locked.
document.addEventListener("gesturestart", event => {
  if (navigator.maxTouchPoints) event.preventDefault();
},{passive:false});

const theme = el("theme");
function applyTheme() {
  document.documentElement.style.colorScheme = theme.value === "system" ? "light dark" : theme.value;
  document.querySelector('meta[name="theme-color"]').content = getComputedStyle(document.documentElement).backgroundColor;
}
try { theme.value = localStorage.getItem("appearance") || "system"; } catch {}
theme.onchange = () => {
  applyTheme();
  try { localStorage.setItem("appearance", theme.value); } catch {}
};
matchMedia("(prefers-color-scheme:dark)").onchange = applyTheme;
applyTheme();

function node(tag, text) {
  const item = document.createElement(tag);
  if (text != null) item.textContent = text;
  return item;
}

for (const name of ["size","density","enter","tools","width"]) {
  const field = el(name);
  if (name === "enter" && matchMedia("(pointer: coarse)").matches) field.value = "newline";
  const apply = () => document.documentElement.dataset[name] = field.value;
  try { field.value = localStorage.getItem(name) || field.value; } catch {}
  field.onchange = () => {
    apply();
    if (name === "tools") {
      for (const details of el("rows").querySelectorAll("details")) details.open = field.value === "expanded";
    }
    try { localStorage.setItem(name,field.value); } catch {}
  };
  apply();
}

const commandStyles = {
  "/btw":["violet","M4 4h16v12H9l-5 4z M8 8h8M8 12h4"],
  "/usage":["green","M4 19V9m6 10V4m6 15v-7m5 7H2"],
  "/compact":["blue","M4 4l6 6m-6 0h6V4m10 16-6-6m6 0h-6v6"],
  "/goal":["rose","M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18m0 5a4 4 0 1 0 0 8 4 4 0 0 0 0-8"],
  "/help":["blue","M9 8a3 3 0 1 1 5 2l-2 2v1m0 4h.01M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18"],
  "/pwd":["amber","M3 6h7l2 2h9v11H3z"],
  "/plan":["violet","M4 6l2 2 3-4m3 2h8M4 15l2 2 3-4m3 2h8"],
  "/diff":["green","M3 8h8M7 4v8m6 4h8"],
  settings:["blue","M3 7h3m5 0h10M3 17h10m5 0h3M6 7a2.5 2.5 0 1 0 5 0 2.5 2.5 0 1 0-5 0m7 10a2.5 2.5 0 1 0 5 0 2.5 2.5 0 1 0-5 0"],
  approval:["amber","M12 3l8 3v6q0 5-8 9-8-4-8-9V6z M9 12l2 2 4-5"],
  tool:["blue","M8 6l-6 6 6 6m8-12 6 6-6 6M14 4l-4 16"]
};
function glyph(key) {
  const [tone,d] = commandStyles[key] || commandStyles["/btw"];
  const box = node("span");
  box.className = "glyph";
  box.style.setProperty("--tone","var(--" + tone + ")");
  const svg = document.createElementNS("http://www.w3.org/2000/svg","svg");
  const path = document.createElementNS(svg.namespaceURI,"path");
  for (const [attr,value] of Object.entries({width:19,height:19,viewBox:"0 0 24 24",fill:"none",stroke:"currentColor","stroke-width":1.8,"stroke-linecap":"round","stroke-linejoin":"round","aria-hidden":true})) svg.setAttribute(attr,value);
  path.setAttribute("d",d);
  svg.append(path);
  box.append(svg);
  return box;
}

function commandOption(command,help) {
  const option = node("button");
  option.className = "command";
  const icon = glyph(command);
  option.style.setProperty("--tone",icon.style.getPropertyValue("--tone"));
  option.append(icon,node("strong",command),node("small",help));
  option.onclick = () => selectCommand(command);
  return option;
}

// Serialize work so a transcript with many diagrams only needs one worker.
let diagramsReady = Promise.resolve();
function renderDiagram(box, bar, code) {
  if (!box.isConnected || code.textContent.length > 8192) return;
  diagramsReady = diagramsReady.then(() => new Promise(resolve => {
    if (!box.isConnected) return resolve();
    const worker = new Worker("mermaid.js");
    const timer = setTimeout(finish, 4000);
    function finish() {
      clearTimeout(timer);
      worker.terminate();
      resolve();
    }
    worker.onerror = finish;
    worker.onmessage = ({data:{svg,text}}) => {
      finish();
      if (!box.isConnected || !(svg || text)) return;
      const views = new Map();
      if (svg) {
        const image = node("img");
        image.alt = "Mermaid diagram";
        const url = URL.createObjectURL(new Blob([svg], {type:"image/svg+xml"}));
        image.onload = image.onerror = () => URL.revokeObjectURL(url);
        image.src = url;
        views.set("Diagram",image);
      }
      if (text) views.set("Text",node("pre",text));
      views.set("Source",code);
      bar.firstChild.remove();
      box.classList.add("mermaid");
      const tabs = node("span");
      bar.prepend(tabs);
      for (const [label,view] of views) {
        const button = node("button",label);
        button.onclick = () => {
          for (const child of tabs.children) child.setAttribute("aria-pressed",child === button);
          for (const panel of views.values()) panel.hidden = panel !== view;
        };
        tabs.append(button);
        box.append(view);
      }
      tabs.firstChild.click();
    };
    worker.postMessage(code.textContent);
  })).catch(() => {});
}

function sourceBlock(language,runs) {
  const box = node("div"), bar = node("div"), code = node("pre");
  box.className = "source";
  for (const [color,text] of runs) {
    const span = node("span",text);
    if (color) span.style.color = color;
    code.append(span);
  }
  const copy = node("button","Copy");
  copy.onclick = async () => {
    try {
      await navigator.clipboard.writeText(code.textContent);
      copy.textContent = "Copied";
    } catch {
      const range = document.createRange();
      range.selectNodeContents(code);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      copy.textContent = "Selected";
    }
    setTimeout(() => copy.textContent = "Copy",1600);
  };
  bar.append(node("span",language || "Code"),copy);
  box.append(bar,code);
  if (/^(?:mermaid|mmd)$/i.test(language)) setTimeout(() => renderDiagram(box,bar,code),250);
  return box;
}

const sideDialog = el("btwDialog"), usageDialog = el("usageDialog");
function openPopup(dialog) {
  if (dialog.open) return;
  if (compact.matches && !el("sidebar").hidden) sidebar(false);
  dialog.showModal();
}
for (const dialog of document.querySelectorAll(".popup")) {
  const close = () => {
    if (dialog.dataset.remote) action({action:"dismiss"}).then(ok => { if (!ok) openPopup(dialog); });
    dialog.close();
  };
  dialog.querySelector("header button").onclick = close;
  dialog.oncancel = event => { event.preventDefault(); close(); };
  dialog.onclick = event => {
    if (event.target !== dialog) return;
    const rect = dialog.getBoundingClientRect();
    if (event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom) close();
  };
}
el("openSettings").prepend(glyph("settings"));
el("openUsage").prepend(glyph("/usage"));
el("openSettings").onclick = () => openPopup(el("settingsDialog"));
el("openUsage").onclick = () => openPopup(usageDialog);

const models = el("models");
const searchModels = el("modelSearch");
const modelList = el("modelList");
const mobileSheet = matchMedia("(max-width:640px)");
let pickerPrompt = null;
let modelRows = [];
let providerRequest = 0;
let loadingProvider = false;
let waitingToGoBack = false;

function isModelPicker(prompt) {
  return prompt?.kind === "models" || prompt?.kind === "reasoning";
}

function placeModels() {
  if (!models.open) return;
  if (mobileSheet.matches) {
    models.removeAttribute("style");
    return;
  }
  const rect = el("selectModel").getBoundingClientRect();
  const height = window.visualViewport?.height || innerHeight;
  const offset = window.visualViewport?.offsetTop || 0;
  const above = rect.top - offset;
  const below = offset + height - rect.bottom;
  const useAbove = above >= 450 || above >= below;
  models.style.maxHeight = Math.min(480,Math.max(145,(useAbove ? above : below)-22)) + "px";
  models.style.left = Math.max(10,Math.min(innerWidth-models.offsetWidth-10,rect.right-models.offsetWidth)) + "px";
  models.style.top = useAbove ? "auto" : (rect.bottom+10) + "px";
  models.style.bottom = useAbove ? (innerHeight-rect.top+10) + "px" : "auto";
}
if (!window.visualViewport) window.addEventListener("resize",placeModels);

function renderModels() {
  const query = searchModels.value.trim().toLowerCase();
  const filtered = modelRows.filter(row => [row.label,row.description].join(" ").toLowerCase().includes(query));
  // Avoid constructing thousands of DOM nodes when a provider returns a large catalog.
  let count = 0;
  function appendBatch() {
    const buttons = filtered.slice(count,count+60).map(row => {
      const button = node("button");
      const text = node("span",row.label);
      if (row.description) text.append(node("small",row.description));
      button.append(text);
      if (row.active) {
        button.className = "active";
        button.setAttribute("aria-current","true");
        button.append(node("b","✓"));
      }
      if (row.provider) button.append(node("b","›"));
      button.onclick = row.choose;
      return button;
    });
    count += buttons.length;
    modelList.append(...buttons);
  }
  modelList.replaceChildren();
  appendBatch();
  modelList.onscroll = () => {
    if (count < filtered.length && modelList.scrollTop + modelList.clientHeight >= modelList.scrollHeight - 160) appendBatch();
  };
  if (!filtered.length) modelList.append(node("p",query ? "No matches" : "No configured providers. Use /connect on your computer first."));
  modelList.scrollTop = 0;
}

function pickerPage(title,placeholder,rows) {
  searchModels.disabled = false;
  modelRows = rows;
  searchModels.value = "";
  searchModels.placeholder = placeholder;
  el("modelHeading").textContent = title;
  el("modelBack").hidden = !pickerPrompt;
  if (!models.open) {
    if (compact.matches && !el("sidebar").hidden) sidebar(false);
    models.showModal();
  }
  el("selectModel").setAttribute("aria-expanded","true");
  renderModels();
  placeModels();
  if (!mobileSheet.matches) searchModels.focus();
}

async function openProviders() {
  const request = ++providerRequest;
  pickerPage("Configured providers","Find provider or model…",[]);
  modelList.replaceChildren(node("p","Reading connections…"));
  try {
    const response = await fetch("providers",{cache:"no-store"});
    if (!response.ok) throw new Error();
    const providers = await response.json();
    if (!models.open || request !== providerRequest || pickerPrompt) return;
    const info = snapshot.info;
    modelRows = providers.map(item => {
      const active = !item.profile && item.provider === info.provider;
      const label = item.host || item.name;
      const description = [item.host && item.name,active ? info.model : item.model].filter(Boolean).join(" · ");
      return {label,description,active,provider:true,choose:async () => {
        if (loadingProvider) return;
        loadingProvider = true;
        searchModels.disabled = true;
        modelList.replaceChildren(node("p","Loading models…"));
        const ok = await action({action:"models",provider:item.provider,profile:item.profile});
        if (!ok) {
          loadingProvider = false;
          searchModels.disabled = false;
          renderModels();
        } else setTimeout(refresh,100);
      }};
    }).sort((a,b) => Number(b.active)-Number(a.active));
    renderModels();
  } catch {
    if (request === providerRequest) modelList.replaceChildren(node("p","Couldn’t load your connections. Reopen the picker to retry."));
  }
}

function syncModels(next) {
  const prompt = isModelPicker(next.prompt) ? next.prompt : null;
  const canSwitch = next.info?.canSwitch ?? !next.busy;
  const name = next.info?.model || "Select model";
  el("modelName").textContent = el("sessionModel").textContent = name;
  el("sessionMode").textContent = next.info?.mode || "Default";
  el("selectModel").title = [next.info?.provider,name].filter(Boolean).join(" · ");
  el("selectModel").disabled = el("changeModel").disabled = el("changeMode").disabled = !canSwitch;
  el("switchHint").textContent = canSwitch ? "Choosing a model also updates Eirene’s default connection." : "Finish the current task before changing model or mode.";
  if (!prompt) {
    if (pickerPrompt) {
      pickerPrompt = null;
      if (waitingToGoBack && canSwitch) openProviders();
      else models.close();
      waitingToGoBack = false;
    } else if (loadingProvider && !next.busy) {
      loadingProvider = false;
      searchModels.disabled = false;
      if (next.notice && models.open) {
        renderModels();
        modelList.prepend(node("p",next.notice));
      } else models.close();
    } else if (models.open && !canSwitch && !loadingProvider) models.close();
    return;
  }
  if (loadingProvider && !models.open && prompt.kind === "models") {
    loadingProvider = false;
    action({action:"cancel_picker",prompt:prompt.id});
    return;
  }
  loadingProvider = false;
  if (pickerPrompt?.id === prompt.id) return;
  pickerPrompt = prompt;
  waitingToGoBack = false;
  const isReasoning = prompt.kind === "reasoning";
  const rows = prompt.choices.map(([label,choice],index) => ({
    label:isReasoning ? label : choice,
    description:prompt.hints?.[choice],
    active:isReasoning ? index === prompt.selected : label !== choice,
    choose:async () => {
      for (const button of modelList.children) button.disabled = true;
      if (await action({action:"choose",prompt:prompt.id,choice})) setTimeout(refresh,100);
      else renderModels();
    }
  }));
  pickerPage(prompt.title,isReasoning ? "Find reasoning level…" : "Find model…",rows);
}

async function closeModels(back = false) {
  if (pickerPrompt) {
    waitingToGoBack = back;
    if (await action({action:"cancel_picker",prompt:pickerPrompt.id})) setTimeout(refresh,100);
    else waitingToGoBack = false;
  } else {
    if (loadingProvider) action({action:"cancel_models"});
    models.close();
  }
}
models.onclose = () => {
  ++providerRequest;
  el("selectModel").setAttribute("aria-expanded","false");
};
models.oncancel = event => { event.preventDefault(); closeModels(); };
models.onclick = event => {
  if (event.target !== models) return;
  const rect = models.getBoundingClientRect();
  if (event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom) closeModels();
};
el("modelClose").onclick = () => closeModels();
el("modelBack").onclick = () => closeModels(true);
el("selectModel").onclick = openProviders;
searchModels.oninput = renderModels;
models.onkeydown = event => {
  if (event.key === "Enter" && event.target === searchModels) {
    event.preventDefault();
    modelList.querySelector("button")?.click();
  }
  if (!["ArrowDown","ArrowUp"].includes(event.key)) return;
  event.preventDefault();
  const down = event.key === "ArrowDown";
  const next = event.target === searchModels ? (down ? modelList.firstChild : modelList.lastChild)
    : (down ? event.target.nextElementSibling : event.target.previousElementSibling);
  (next?.tagName === "BUTTON" ? next : searchModels).focus();
};
el("openSession").prepend(glyph("/btw"));
el("openSession").onclick = () => openPopup(el("sessionDialog"));
el("changeModel").onclick = () => {
  el("sessionDialog").close();
  openProviders();
};
el("changeMode").onclick = async () => {
  el("sessionDialog").close();
  if (await action({action:"mode_picker"})) setTimeout(refresh,100);
};

function askSide(question = "") {
  el("answer").replaceChildren();
  el("ask").hidden = false;
  el("question").value = question;
  openPopup(sideDialog);
  el("question").focus();
}
el("ask").onsubmit = async event => {
  event.preventDefault();
  const question = el("question").value.trim();
  if (!question || el("ask").hidden) return;
  const text = "/btw " + question;
  if (new TextEncoder().encode(text).length > 16000) {
    el("answer").textContent = "Please shorten your question.";
    return;
  }
  el("ask").hidden = true;
  el("answer").replaceChildren(node("h3",question),node("small","Working…"));
  if (!await action({action:"send",text})) {
    el("ask").hidden = false;
    el("answer").textContent = "Could not send your question. Try again.";
  } else setTimeout(refresh,100);
};
el("question").onkeydown = event => {
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing && el("enter").value === "send") {
    event.preventDefault();
    el("ask").requestSubmit();
  }
};
function closePopups() {
  for (const dialog of document.querySelectorAll("dialog")) {
    delete dialog.dataset.remote;
    dialog.close();
  }
  panelKey = undefined;
  pickerPrompt = null;
  loadingProvider = false;
}
function remotePopup(panel) {
  const dialog = panel?.kind === "btw" ? sideDialog : panel?.usage ? usageDialog : null;
  for (const other of [sideDialog,usageDialog]) {
    if (other !== dialog && other.dataset.remote) {
      delete other.dataset.remote;
      other.close();
    }
  }
  if (!dialog) return false;
  if (!dialog.dataset.remote) {
    dialog.dataset.remote = "true";
    openPopup(dialog);
  }
  if (dialog === sideDialog) {
    const scroll = sideDialog.scrollTop;
    const answer = el("answer");
    el("ask").hidden = true;
    answer.replaceChildren(node("h3",panel.title));
    markdown(answer,panel.content.tokens);
    if (panel.pending) answer.append(node("small","Working…"));
    sideDialog.scrollTop = scroll;
  }
  return true;
}

function renderUsage(info, panel) {
  const usage = panel?.usage || info?.usage || {};
  const limits = panel?.limits || info?.limits || [];
  el("usage").replaceChildren(usageView(usage),...limits.map(line => node("p",line)));
  if (info?.estimating) el("usage").append(node("small","Output includes a live estimate"));
  const extra = el("breakdown");
  const expanded = new Set(Array.from(extra.querySelectorAll("details[open]"),row => row.firstChild.textContent));
  extra.replaceChildren();
  for (const [model,counts] of Object.entries(usage.by_model || {})) {
    const row = node("details");
    row.open = expanded.has(model);
    row.append(node("summary",model),usageView(counts));
    extra.append(row);
  }
  for (const line of [...panel?.rates || [], ...panel?.account?.flat() || []]) extra.append(node("p",line));
}

function markdown(root, tokens) {
  let parent = root;
  for (const token of tokens) {
    if (token === null) {
      parent = parent.parentNode;
    } else if (typeof token === "string") {
      parent.append(token);
    } else {
      const [tag, value] = token;
      if (tag === "source") { parent.append(sourceBlock(value,token[2])); continue; }
      const item = node(tag);
      parent.append(item);
      if (tag === "code") item.textContent = value;
      if (tag === "a" && /^https?:\/\//i.test(value)) {
        item.href = value;
        item.target = "_blank";
        item.rel = "noopener noreferrer";
      }
      if (tag === "ol") item.start = value;
      if (!["br", "hr", "code"].includes(tag)) parent = item;
    }
  }
}

function renderMessages(messages) {
  const rows = el("rows");
  const existing = new Map(Array.from(rows.children, child => [child.dataset.id, child]));
  messages.forEach((message, index) => {
    const {id, role, text, tokens, state} = message;
    const key = JSON.stringify(message);
    const old = existing.get(String(id));
    let entry = old;
    if (old?.messageKey !== key) {
      entry = node("article");
      entry.dataset.id = id;
      entry.className = role;
      entry.messageKey = key;
      if (tokens) {
        markdown(entry, tokens);
        if (state === "Streaming") entry.dataset.streaming = "";
      }
      else if (role === "tool" || role === "shell") {
        const details = node("details");
        details.open = old?.querySelector("details")?.open ?? (el("tools").value === "expanded");
        const title = text.split("\n", 1)[0].slice(0, 100);
        const summary = node("summary");
        summary.append(glyph("tool"),node("strong",title || "Output"));
        if (state) {
          const badge = node("span",state);
          badge.className = "badge";
          badge.style.setProperty("--tone",state === "Done" ? "var(--green)" : state === "Failed" ? "var(--rose)" : "var(--blue)");
          summary.append(badge);
        }
        details.append(summary,sourceBlock(role === "shell" ? "Shell" : "Tool call",message.runs || [[null,text]]));
        entry.append(details);
      } else if (role === "user" && message.photos?.length) {
        entry.append(gallery(message.photos.map(photo => ({name:photo.name,url:"photo/" + photo.id}))));
        if (text) {
          const caption = node("span",text);
          caption.className = "caption";
          entry.append(caption);
        }
      } else entry.textContent = text;
      old?.replaceWith(entry);
    }
    if (rows.children[index] !== entry) rows.insertBefore(entry, rows.children[index] || null);
  });
  while (rows.children.length > messages.length) rows.lastChild.remove();
}

let displayed = null;
let following = true;
const number = new Intl.NumberFormat();
function metrics(fields) {
  const list = node("dl");
  for (const [label,value] of Object.entries(fields)) {
    if (value == null || value === "") continue;
    list.append(node("dt",label),node("dd",typeof value === "number" ? number.format(value) : value));
  }
  return list;
}
function usageView(u = {}) {
  const box = node("div");
  const input = u.input_tokens || 0, output = u.output_tokens || 0;
  const totals = node("div");
  totals.className = "totals";
  for (const [label,value] of [["Input tokens",input],["Output tokens",output]]) {
    const card = node("div");
    card.append(node("small",label),node("strong",number.format(value)));
    totals.append(card);
  }
  box.append(totals,metrics({
    "Turns":u.recorded_turns, "Cached input":u.cached_input_tokens,
    "Reasoning":u.reasoning_tokens, "Tool calls":u.tool_call_count,
    "Requests":u.request_count, "Retries":u.retry_count,
    "Cost":u.cost_usd == null ? null : "$" + u.cost_usd.toFixed(4),
    "Context window":u.context_window
  }));
  if (u.context_percent != null) {
    const meter = node("progress");
    meter.max = 100;
    meter.value = u.context_percent;
    meter.setAttribute("aria-label","Context used");
    box.append(node("small","Context used · " + u.context_percent.toFixed(1) + "%"),meter);
  }
  return box;
}

let infoKey, panelKey;
function showInfo(info = {}) {
  const key = JSON.stringify([info,snapshot?.panel?.usage ? snapshot.panel : null]);
  if (key === infoKey) return;
  infoKey = key;
  el("info").replaceChildren(metrics({"Provider":info.provider,
    "Context window":info.usage?.context_window,"Access":info.access,"Duration":info.minutes == null ? null : info.minutes + " min"}));
  renderUsage(info,snapshot?.panel?.usage ? snapshot.panel : null);
}
function showPanel(panel) {
  const key = JSON.stringify(panel);
  if (key === panelKey) return false;
  panelKey = key;
  const box = el("panel");
  box.hidden = !panel;
  box.replaceChildren();
  if (remotePopup(panel)) { box.hidden = true; return false; }
  if (!panel) return false;
  box.append(node("h2",panel.title));
  if (panel.notice) box.append(node("p",panel.notice));
  if (panel.fields) box.append(metrics(panel.fields));
  if (panel.help) {
    for (const pair of snapshot.commands) box.append(commandOption(...pair));
  }
  if (panel.content) markdown(box,panel.content.tokens);
  if (panel.pending) box.append(node("small","Working…"));
  if (panel.output) box.append(node("pre",panel.output));
  if (panel.days) {
    const grid = node("div");
    grid.className = "heatmap";
    const max = Math.max(1,...panel.days);
    panel.days.forEach((value,i) => {
      const cell = node("span");
      cell.title = (83-i) + " days ago · " + number.format(value) + " tokens";
      cell.style.opacity = .08 + .92 * Math.sqrt(value/max);
      grid.append(cell);
    });
    box.append(node("p","Last 12 weeks"),grid);
  }
  for (const line of [...panel.facts || [], ...panel.rates || [], ...panel.limits || [], ...panel.account?.flat() || []]) {
    box.append(node("p",line));
  }
  for (const file of panel.files || []) {
    const details = node("details");
    details.open = panel.files.length === 1;
    details.append(node("summary",file.path + "  +" + file.added + " −" + file.removed));
    const code = node("pre");
    for (const [marker,line] of file.lines) {
      const span = node("span",marker + " " + line + "\n");
      span.className = marker === "+" ? "add" : marker === "-" ? "remove" : "";
      code.append(span);
    }
    details.append(file.lines.length ? code : node("p",file.note));
    box.append(details);
  }
  return true;
}

function showConversation(page) {
  if (!page) return;
  const changed = displayed?.end !== page.end && (!!displayed?.back || !!page.back);
  const oldTop = chat.scrollTop;
  const anchor = changed && Array.from(el("rows").children)
    .find(item => page.messages.some(m => String(m.id) === item.dataset.id));
  const before = anchor && anchor.getBoundingClientRect().top;
  const welcome = !page.messages.length && !snapshot.busy && (!snapshot.prompt || isModelPicker(snapshot.prompt)) && !snapshot.panel && !snapshot.local;
  el("workspace").classList.toggle("welcome",welcome);
  el("welcome").hidden = !welcome;
  el("older").hidden = !page.older;
  el("newer").hidden = !page.back;
  renderMessages(page.messages);
  const opened = showPanel(snapshot.panel);
  const inlinePrompt = isModelPicker(snapshot.prompt) ? null : snapshot.prompt;
  const asked = inlinePrompt && previousPrompt !== JSON.stringify(inlinePrompt);
  showPrompt(inlinePrompt);
  el("local").hidden = !snapshot.local;
  el("local").textContent = snapshot.local || "";
  if (asked) {
    if (compact.matches && !el("sidebar").hidden) sidebar(false);
    el("prompt").scrollIntoView({block:"start"});
  }
  else if (opened) el("panel").scrollIntoView({block:"start"});
  else if (following && !page.back) chat.scrollTop = chat.scrollHeight;
  else if (changed) {
    const match = anchor && el("rows").querySelector('[data-id="' + anchor.dataset.id + '"]');
    chat.scrollTop = match ? oldTop + match.getBoundingClientRect().top - before : 0;
  }
  displayed = page;
  trackPosition();
}

function selectCommand(command) {
  if (command === "/btw") {
    el("message").value = "";
    showCommands();
    askSide();
    return;
  }
  el("message").value = command + " ";
  showCommands();
  el("message").focus({preventScroll:true});
}

function updateSend() {
  const busy = snapshot?.busy && !snapshot.info?.loadingModels && !/^\/btw(?:\s|$)/.test(el("message").value.trim());
  el("send").disabled = !!snapshot?.info?.loadingModels;
  el("stop").hidden = !busy;
  el("send").hidden = !!busy;
}
function showCommands() {
  updateSend();
  const value = el("message").value;
  const field = el("message");
  field.style.height = "44px";
  field.style.height = field.scrollHeight + "px";
  el("slash").hidden = !!value && value !== "/";
  const list = el("commands");
  const matches = /^\/[\w-]*$/.test(value) ? (snapshot?.commands || []).filter(([command]) => command.startsWith(value)) : [];
  list.hidden = !matches.length;
  list.replaceChildren(...matches.map(pair => commandOption(...pair)));
}

function showPrompt(prompt) {
  const key = JSON.stringify(prompt);
  if (key === previousPrompt) return;
  previousPrompt = key;
  const panel = el("prompt");
  panel.hidden = !prompt;
  panel.replaceChildren();
  if (!prompt) return;
  panel.dataset.kind = prompt.kind || "choice";
  const heading = node("h3");
  const names = {approval:"Approval required",question:"Question",plan:"Plan",choice:"Choose an option"};
  heading.append(glyph(prompt.kind === "plan" ? "/plan" : prompt.kind),names[panel.dataset.kind]);
  panel.append(heading,node("p",prompt.title));
  if (prompt.reason) {
    const reason = node("p",prompt.reason);
    reason.className = "reason";
    panel.append(reason);
  }
  if (prompt.choices.length > 8) {
    const search = node("input");
    search.type = "search";
    search.placeholder = "Filter options";
    search.setAttribute("aria-label",search.placeholder);
    search.oninput = () => {
      for (const button of panel.querySelectorAll(":scope > button")) {
        button.hidden = !button.textContent.toLowerCase().includes(search.value.toLowerCase());
      }
    };
    panel.append(search);
  }
  async function respond(data) {
    const buttons = panel.querySelectorAll("button");
    buttons.forEach(button => button.disabled = true);
    if (!await action({...data,prompt:prompt.id})) {
      buttons.forEach(button => button.disabled = false);
    } else setTimeout(refresh,100);
  }
  for (const [index,[label, choice]] of prompt.choices.entries()) {
    const button = document.createElement("button");
    button.dataset.choice = choice;
    button.append(node("b",String(index+1).padStart(2,"0")),node("span",label));
    button.onclick = () => respond({action:"choose",choice});
    panel.append(button);
  }
  if (prompt.freeform) {
    const form = document.createElement("form");
    const input = document.createElement("input");
    input.required = true;
    input.maxLength = 4000;
    input.placeholder = "Your answer";
    input.setAttribute("aria-label", "Your answer");
    const button = document.createElement("button");
    button.textContent = "Send answer";
    form.append(input, button);
    panel.append(form);
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (!input.value.trim() || new TextEncoder().encode(input.value).length > 4000) {
        showError("Enter an answer of up to 4,000 bytes.");
        return;
      }
      await respond({action:"answer",text:input.value});
    });
  }
}

function showArtifacts(artifacts) {
  const key = JSON.stringify(artifacts);
  if (key === previousArtifacts) return;
  previousArtifacts = key;
  el("artifacts").hidden = !artifacts.length;
  const links = artifacts.map(([id, title]) => {
    const link = document.createElement("button");
    link.textContent = "⧉ " + title;
    link.addEventListener("click", () => {
      if (compact.matches) sidebar(false);
      el("artifact-preview").src = "artifact/" + id;
      el("artifact-dialog").showModal();
    });
    return link;
  });
  el("artifact-links").replaceChildren(...links);
}

let refreshTimer;
let refreshing = false;
async function refresh() {
  clearTimeout(refreshTimer);
  if (refreshing || document.hidden) return;
  refreshing = true;
  try {
    const headers = {"X-Eirene-View":"chat"};
    if (revision) headers["If-None-Match"] = revision;
    const response = await fetch("state", {cache:"no-store", headers});
    if (response.status === 304) return;
    if (!response.ok) throw new Error("Remote control disconnected");
    revision = response.headers.get("ETag") || "";
    const next = await response.json();
    if (!next) {
      revision = "";
      return;
    }
    const previous = snapshot?.status;
    snapshot = next;
    el("pair").hidden = next.status !== "pair";
    el("session").hidden = next.status !== "ready";
    el("pairing").hidden = next.status === "ready";
    el("code").hidden = next.status !== "waiting";
    el("code").textContent = next.code || "";
    const instructions = {
      pair: ["Pair this device", "Choose a name you’ll recognize in the terminal."],
      occupied: ["Pairing in progress", "Another device is waiting for approval. This page will update automatically."],
      waiting: ["Check the code", "Approve this device in eirene only if both codes match."],
      closed: ["Pairing closed", "Run /rc stop and then /rc on your computer to start a new link. This disconnects existing devices."]
    };
    if (previous !== next.status && instructions[next.status]) {
      [el("heading").textContent, el("status").textContent] = instructions[next.status];
      if (previous === "waiting" && next.status === "pair") el("status").textContent = "Access was declined. You can request access again.";
    }
    if (next.status !== "ready") closePopups();
    if (next.status === "ready") {
      document.title = next.title || "eirene Remote";
      el("title").textContent = document.title;
      el("activity").textContent = next.info?.loadingModels ? "Loading models" : next.prompt ? "Needs input" : next.busy ? "Working" : "Live";
      el("notice").hidden = !next.notice;
      el("notice").textContent = next.notice || "";
      el("dismiss").hidden = !next.panel || next.panel.kind === "btw" || !!next.panel.usage;
      if (sideDialog.open && el("ask").hidden && next.notice && !next.panel) {
        el("answer").textContent = next.notice;
        el("ask").hidden = false;
      }
      if (next.prompt && !isModelPicker(next.prompt)) el("sessionDialog").close();
      const wasHidden = el("compose").hidden;
      el("compose").hidden = !!((next.prompt && !isModelPicker(next.prompt)) || next.local);
      syncModels(next);
      if (el("compose").hidden) el("commands").hidden = true;
      else if (wasHidden || previous !== "ready") showCommands();
      updateSend();
      el("current").textContent = document.title;
      showInfo(next.info);
      showConversation(next.conversation);
      showArtifacts(next.artifacts || []);

    }
  } catch (error) {
    closePopups();
    snapshot = null;
    revision = "";
    el("heading").textContent = "Reconnecting…";
    el("status").textContent = "Check your network and make sure /rc is running. Retrying automatically.";
    el("code").hidden = el("pair").hidden = true;
    el("session").hidden = true;
    el("pairing").hidden = false;
  } finally {
    refreshing = false;
    if (!document.hidden) {
      const active = snapshot?.busy || snapshot?.panel?.pending;
      const delay = snapshot?.status !== "ready" ? 700 : !following && !active ? 1400 : active ? 300 : 900;
      refreshTimer = setTimeout(refresh, delay);
    }
  }
}

document.addEventListener("visibilitychange", () => {
  clearTimeout(refreshTimer);
  if (!document.hidden) refresh();
});

el("pair").addEventListener("submit", async (event) => {
  event.preventDefault();
  const device = el("device").value.trim();
  if (!device) {
    el("status").textContent = "Enter a device name.";
    return;
  }
  const button = el("pair").querySelector("button");
  button.disabled = true;
  try {
    await post("pair", {device});
    refresh();
  } catch (error) {
    el("status").textContent = error.message;
  } finally {
    button.disabled = false;
  }
});

const fileInput = el("file");
const viewer = el("photoViewer");
const uploads = [];
let album = [], currentPhoto = 0;
function viewPhoto(photos, index) {
  album = photos;
  currentPhoto = (index + album.length) % album.length;
  const photo = album[currentPhoto];
  el("photoImage").alt = photo.name;
  el("photoImage").src = photo.url;
  el("photoDownload").href = photo.url;
  el("photoDownload").download = photo.name;
  el("photoCount").textContent = (currentPhoto + 1) + " / " + album.length;
  el("photoNext").hidden = el("photoPrev").hidden = album.length === 1;
  el("photoRemove").hidden = !uploads.includes(photo);
  if (!viewer.open) viewer.showModal();
}
viewer.onclose = () => {
  album = [];
  el("photoImage").removeAttribute("src");
  el("photoDownload").removeAttribute("href");
};
el("photoClose").onclick = () => viewer.close();
el("photoNext").onclick = () => viewPhoto(album, currentPhoto + 1);
el("photoPrev").onclick = () => viewPhoto(album, currentPhoto - 1);
el("photoRemove").onclick = () => {
  if (submitting) return;
  removeUpload(album[currentPhoto]);
  album.splice(currentPhoto,1);
  if (album.length) viewPhoto(album, Math.min(currentPhoto,album.length-1));
  else viewer.close();
};
viewer.onkeydown = event => {
  if (event.key === "ArrowRight") el("photoNext").click();
  if (event.key === "ArrowLeft") el("photoPrev").click();
};
let photoStart;
viewer.ontouchstart = event => { photoStart = event.touches.length === 1 ? event.touches[0] : null; };
viewer.ontouchend = event => {
  if (!photoStart) return;
  const dx = event.changedTouches[0].clientX - photoStart.clientX;
  const dy = event.changedTouches[0].clientY - photoStart.clientY;
  photoStart = null;
  if (Math.abs(dx) > Math.max(45, Math.abs(dy))) viewPhoto(album,currentPhoto + (dx < 0 ? 1 : -1));
};
function gallery(photos, draft = false) {
  const group = node("div");
  group.className = "photos";
  photos.slice(0,3).forEach((photo,index) => {
    const tile = node("div");
    const open = node("button");
    open.type = "button";
    const more = index === 2 && photos.length > 3;
    open.setAttribute("aria-label",more ? "View " + (photos.length-2) + " more photos" : "Preview " + photo.name);
    const img = node("img");
    img.alt = photo.name;
    img.loading = "lazy";
    img.src = photo.url;
    open.append(img);
    if (more) open.append(node("span","+" + (photos.length-2)));
    open.onclick = () => viewPhoto(photos,index);
    tile.append(open);
    if (draft && !more) tile.append(removeButton(photo));
    group.append(tile);
  });
  return group;
}
function removeButton(item) {
  const button = node("button","×");
  button.type = "button";
  button.className = "discard";
  button.setAttribute("aria-label","Remove " + item.name);
  button.onclick = () => removeUpload(item);
  return button;
}
function removeUpload(item) {
  if (submitting || !uploads.includes(item)) return;
  uploads.splice(uploads.indexOf(item),1);
  if (item.url) URL.revokeObjectURL(item.url);
  renderUploads();
}
function renderUploads() {
  const tray = el("attachment");
  tray.hidden = !uploads.length;
  tray.replaceChildren();
  const photos = uploads.filter(item => item.url);
  if (photos.length) tray.append(gallery(photos,true));
  for (const item of uploads.filter(item => !item.url)) {
    const chip = node("div");
    chip.className = "fileChip";
    chip.append(node("span",item.name),removeButton(item));
    tray.append(chip);
  }
}
el("attach").addEventListener("click", () => fileInput.click());
fileInput.addEventListener("change", () => {
  addUploads(Array.from(fileInput.files));
  fileInput.value = "";
});
el("message").addEventListener("paste", event => {
  const files = Array.from(event.clipboardData?.files || []);
  if (!files.length) return;
  event.preventDefault();
  addUploads(files);
});
function addUploads(files) {
  if (submitting) return;
  if (uploads.length + files.length > 12 ||
      uploads.reduce((n,item) => n + item.file.size,0) + files.reduce((n,file) => n + file.size,0) > 20000000) {
    return showError("Choose up to 12 files totaling 20 MB or less.");
  }
  el("error").hidden = true;
  for (const file of files) {
    const photo = /\.(png|jpe?g|gif|webp)$/i.test(file.name);
    uploads.push({file,name:file.name,url:photo ? URL.createObjectURL(file) : null});
  }
  renderUploads();
}
function encodeFile(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error("Could not read the file."));
    reader.onload = () => resolve(reader.result.split(",", 2)[1]);
    reader.readAsDataURL(file);
  });
}
let submitting = false;
el("compose").addEventListener("submit", async (event) => {
  event.preventDefault();
  const field = el("message");
  const hasFiles = uploads.length > 0;
  if (!hasFiles && /^\/btw(?:\s|$)/.test(field.value.trim()) && snapshot?.status === "ready") {
    const question = field.value.trim().slice(4).trim();
    field.value = "";
    showCommands();
    askSide(question);
    if (question) el("ask").requestSubmit();
    return;
  }
  if (submitting || snapshot?.status !== "ready" || snapshot.busy || (!hasFiles && !field.value.trim())) return;
  submitting = true;
  field.readOnly = true;
  el("attach").disabled = el("slash").disabled = true;
  el("error").hidden = true;
  try {
    if (hasFiles && field.value.trim().startsWith("/")) throw new Error("Attach files to a message rather than a slash command.");
    const files = await Promise.all(uploads.map(async item => ({name:item.name,data:await encodeFile(item.file)})));
    if (await action({action:"send", text:field.value, files})) {
      following = true;
      field.value = "";
      if (viewer.open && album.some(item => uploads.includes(item))) viewer.close();
      for (const item of uploads.splice(0)) if (item.url) URL.revokeObjectURL(item.url);
      renderUploads();
      showCommands();
      setTimeout(refresh, 90);
    }
  } catch (error) {
    showError(error.message);
  } finally {
    submitting = false;
    field.readOnly = false;
    el("attach").disabled = el("slash").disabled = false;
  }
});

el("stop").addEventListener("click", () => action({action:"stop_turn"}));
el("slash").onclick = () => {
  const field = el("message");
  field.value = field.value === "/" ? "" : "/";
  showCommands();
  field.focus({preventScroll:true});
};
el("message").addEventListener("input", showCommands);
el("message").addEventListener("keydown", (event) => {
  const menu = el("commands");
  if (!menu.hidden && event.key === "Escape") {
    menu.hidden = true;
    return;
  }
  if (!menu.hidden && event.key === "ArrowDown") {
    event.preventDefault();
    menu.firstChild.focus();
    return;
  }
  if (!menu.hidden && event.key === "Tab" && !event.shiftKey) {
    event.preventDefault();
    menu.firstChild.click();
    return;
  }
  if (el("enter").value === "send" && event.key === "Enter" && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    el("compose").requestSubmit();
  }
});
el("commands").onkeydown = event => {
  const item = event.target;
  if (event.key === "Escape") {
    el("commands").hidden = true;
    el("message").focus({preventScroll:true});
  } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault();
    const next = event.key === "ArrowDown" ? item.nextElementSibling : item.previousElementSibling;
    (next || el("message")).focus();
  }
};
el("dismiss").addEventListener("click", () => action({action:"dismiss"}));
const chat = el("chat");
function trackPosition() {
  following = !displayed?.back && chat.scrollHeight - chat.clientHeight - chat.scrollTop < 5;
  el("latest").hidden = following;
}
chat.addEventListener("scroll",trackPosition,{passive:true});
async function navigatePage(data) {
  if (await action(data)) setTimeout(refresh,90);
}
el("older").onclick = () => navigatePage({action:"page",end:Math.max(32,displayed.end-24)});
el("newer").onclick = () => navigatePage({action:"page",end:displayed.end+24});
el("latest").onclick = () => {
  following = true;
  if (displayed?.back) navigatePage({action:"latest"});
  else chat.scrollTop = chat.scrollHeight;
};
new ResizeObserver(() => {
  if (following) chat.scrollTop = chat.scrollHeight;
}).observe(chat);
// The iPhone keyboard can pan the visual viewport after it resizes.
// Follow both events without moving the conversation's own scroll position.
const viewport = window.visualViewport;
if (viewport) {
  const root = document.documentElement;
  let frame = 0;
  let settleTimer;
  function fitViewport() {
    frame = 0;
    if (viewport.height <= 0 || Math.abs(viewport.scale - 1) > 0.01) return;
    const height = Math.round(viewport.height);
    // Safari can restore the full height before it clears the previous offset.
    const inset = Math.max(0, innerHeight - height);
    const top = Math.min(inset, Math.max(0, Math.round(viewport.offsetTop)));
    const bottom = inset - top;
    root.style.setProperty("--viewport-height", height + "px");
    root.style.setProperty("--viewport-top", top + "px");
    root.style.setProperty("--viewport-bottom", bottom + "px");
    root.toggleAttribute("data-keyboard", inset > 100);
    placeModels();
  }
  function scheduleViewport() {
    if (!frame) frame = requestAnimationFrame(fitViewport);
  }
  function settleViewport() {
    scheduleViewport();
    // WebKit can report intermediate geometry until the keyboard animation ends.
    clearTimeout(settleTimer);
    settleTimer = setTimeout(scheduleViewport, 400);
  }
  viewport.addEventListener("resize",scheduleViewport);
  viewport.addEventListener("scroll",scheduleViewport,{passive:true});
  window.addEventListener("resize",settleViewport);
  window.addEventListener("pageshow",settleViewport);
  document.addEventListener("focusin",settleViewport);
  document.addEventListener("focusout",settleViewport);
  fitViewport();
}
refresh();
