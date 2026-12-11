const el = (id) => document.getElementById(id);
let previousOverlay = "";
let revision = "";
let previousPrompt = "";
let previousArtifacts = "";
let pending = false;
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
  if (pending) return false;
  pending = true;
  try {
    await post("action", data);
    return true;
  } catch (error) {
    el("status").textContent = error.message;
    return false;
  } finally {
    pending = false;
  }
}

function rowElement(row) {
  const line = document.createElement("div");
  line.className = "row";
  if (!row) return line;
  if (row.surface) line.style.background = row.surface;
  if (row.border && row.column > 0) {
    line.dataset.border = "";
    line.style.setProperty("--border", row.border);
  }
  if (row.reverse) line.dataset.reverse = "";
  const content = document.createElement("span");
  content.style.marginLeft = `calc(${row.column} * var(--cell))`;
  for (const part of row.parts) {
    const span = document.createElement("span");
    span.textContent = part.text;
    if (part.color) span.style.color = part.color;
    if (part.background) span.style.background = part.background;
    if (part.bold) span.style.fontWeight = "bold";
    if (part.dim) span.style.opacity = ".72";
    if (part.italic) span.style.fontStyle = "italic";
    if (part.underline) span.style.textDecoration = "underline";
    content.append(span);
  }
  line.append(content);
  return line;
}

function updateRows(container, rows) {
  const existing = Array.from(container.children).filter((node) => node.classList.contains("row"));
  rows.forEach((row, index) => {
    const key = JSON.stringify(row);
    if (existing[index]?.rowKey === key) return;
    const element = rowElement(row);
    element.rowKey = key;
    if (existing[index]) existing[index].replaceWith(element);
    else container.insertBefore(element, container.querySelector(".overlay"));
  });
  existing.slice(rows.length).forEach((row) => row.remove());
}

function showConversation(frame) {
  const chat = el("chat");
  if (!frame) {
    chat.replaceChildren();
    previousOverlay = "";
    el("footer").replaceChildren();
    return;
  }
  document.documentElement.style.setProperty("--background", frame.background || "#101318");
  document.documentElement.style.setProperty("--foreground", frame.foreground || "#e7edf5");
  document.documentElement.style.setProperty("--accent", frame.accent || "#a5c9ff");
  document.documentElement.style.backgroundColor = "var(--background)";
  document.documentElement.style.color = "var(--foreground)";
  const main = frame.rows.slice(0, frame.composer == null ? undefined : frame.composer + 1);
  updateRows(chat, main);
  updateRows(el("footer"), frame.footer == null ? [] : frame.rows.slice(frame.footer));
  const overlayKey = JSON.stringify(frame.overlay);
  if (overlayKey === previousOverlay) return;
  previousOverlay = overlayKey;
  chat.querySelector(".overlay")?.remove();
  if (frame.overlay) {
    const overlay = document.createElement("pre");
    overlay.className = "overlay";
    overlay.textContent = frame.overlay.body.join("\n");
    overlay.style.left = `calc(${frame.overlay.left} * var(--cell))`;
    overlay.style.top = `calc(${frame.overlay.top} * var(--line))`;
    overlay.style.width = `calc(${frame.overlay.width} * var(--cell))`;
    overlay.style.background = frame.overlay.background || "var(--background)";
    overlay.style.color = frame.overlay.foreground || "inherit";
    overlay.style.borderColor = frame.overlay.border || "currentColor";
    chat.append(overlay);
  }
}

function showCommands() {
  const value = el("message").value;
  const list = el("commands");
  const matches = /^\/[\w-]*$/.test(value) ? (snapshot?.commands || []).filter(([command]) => command.startsWith(value)) : [];
  list.hidden = !matches.length;
  list.replaceChildren(...matches.map(([command, help]) => {
    const option = document.createElement("button");
    option.textContent = `${command}  ${help}`;
    option.addEventListener("click", () => {
      el("message").value = command + " ";
      list.hidden = true;
      el("message").focus();
    });
    return option;
  }));
}

let measured = "";
const measureContext = document.createElement("canvas").getContext("2d");
function fitScreen() {
  if (el("session").hidden) return;
  const style = getComputedStyle(el("chat"));
  const context = measureContext;
  context.font = `${style.fontSize} ${style.fontFamily}`;
  const cell = context.measureText("M").width;
  document.documentElement.style.setProperty("--cell", `${cell}px`);
  const columns = Math.floor(el("chat").clientWidth / cell);
  const frame = snapshot?.frame;
  const inputRows = frame?.footer != null && frame.composer != null
    ? frame.footer - frame.composer - 1 : 1;
  const lineHeight = parseFloat(style.lineHeight);
  const rows = Math.floor(el("chat").clientHeight / lineHeight)
    + Math.round(el("footer").clientHeight / lineHeight) + inputRows;
  const size = `${columns}x${rows}`;
  if (size === measured || pending) return;
  measured = size;
  action({action:"resize", columns, rows}).then((ok) => { if (!ok) measured = ""; });
}

function showPrompt(prompt) {
  const key = JSON.stringify(prompt);
  if (key === previousPrompt) return;
  previousPrompt = key;
  const panel = el("prompt");
  panel.hidden = !prompt;
  panel.replaceChildren();
  if (!prompt) return;
  const text = document.createElement("p");
  text.textContent = prompt.title;
  panel.append(text);
  for (const [label, choice] of prompt.choices) {
    const button = document.createElement("button");
    button.textContent = label;
    button.addEventListener("click", async () => {
      button.disabled = true;
      if (!await action({action:"choose", prompt:prompt.id, choice})) button.disabled = false;
    });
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
      button.disabled = true;
      if (!await action({action:"answer", prompt:prompt.id, text:input.value})) button.disabled = false;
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
  if (refreshing) return;
  refreshing = true;
  try {
    const headers = revision ? {"If-None-Match": revision} : {};
    const response = await fetch("state", {cache:"no-store", headers});
    if (response.status === 304) {
      fitScreen();
      return;
    }
    if (!response.ok) throw new Error("Remote control disconnected");
    revision = response.headers.get("ETag") || "";
    const next = await response.json();
    snapshot = next;
    el("pair").hidden = next.status !== "pair";
    el("session").hidden = next.status !== "ready";
    el("pairing").hidden = next.status === "ready";
    el("status").textContent = ({
      pair:"Name this phone and request access.",
      occupied:"Another pairing request is awaiting approval.",
      waiting:"Verify this code in Eirene: " + next.code,
      closed:"This pairing link is no longer available.",
      ready:next.busy ? "Eirene is working" : ""
    })[next.status] || "Connecting…";
    if (next.status === "ready") {
      document.title = next.title || "Eirene Remote";
      el("notice").hidden = !next.notice;
      el("notice").textContent = next.notice || "";
      el("dismiss").hidden = !next.frame?.dismissible;
      el("stop").hidden = !next.busy;
      el("send").disabled = next.busy;
      showConversation(next.frame);
      fitScreen();
      showPrompt(next.prompt);
      showArtifacts(next.artifacts);
    }
  } catch (error) {
    snapshot = null;
    revision = "";
    el("status").textContent = error.message;
    el("session").hidden = true;
    el("pairing").hidden = false;
  } finally {
    refreshing = false;
    refreshTimer = setTimeout(refresh, document.hidden ? 2500 : snapshot?.busy ? 400 : 800);
  }
}

el("pair").addEventListener("submit", async (event) => {
  event.preventDefault();
  try {
    await post("pair", {device:el("device").value});
  } catch (error) {
    el("status").textContent = error.message;
  }
});

const fileInput = el("file");
el("attach").addEventListener("click", () => fileInput.click());
fileInput.addEventListener("change", () => {
  const file = fileInput.files[0];
  el("attachment").hidden = !file;
  el("attachment").textContent = file ? `Attached: ${file.name}` : "";
});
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
  const file = fileInput.files[0];
  if (submitting || snapshot?.status !== "ready" || snapshot.busy || (!file && !field.value.trim())) return;
  submitting = true;
  try {
    if (file?.size > 2 * 1024 * 1024) throw new Error("Choose a file up to 2 MiB.");
    if (file && field.value.trim().startsWith("/")) throw new Error("Attach files to a message rather than a slash command.");
    const upload = file ? {name:file.name, data:await encodeFile(file)} : undefined;
    if (await action({action:"send", text:field.value, file:upload})) {
      field.value = "";
      fileInput.value = "";
      el("attachment").hidden = true;
      showCommands();
      setTimeout(refresh, 90);
    }
  } catch (error) {
    el("notice").textContent = error.message;
    el("notice").hidden = false;
  } finally {
    submitting = false;
  }
});

el("stop").addEventListener("click", () => action({action:"stop_turn"}));
el("message").addEventListener("input", showCommands);
el("message").addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    el("compose").requestSubmit();
  }
});
el("dismiss").addEventListener("click", () => action({action:"dismiss"}));
let scrollLines = 0;
let scrollTimer;
function queueScroll(lines) {
  scrollLines = Math.max(-48, Math.min(48, scrollLines + lines));
  if (scrollTimer == null) scrollTimer = setTimeout(flushScroll, 20);
}
async function flushScroll() {
  scrollTimer = null;
  if (!scrollLines) return;
  if (pending) {
    scrollTimer = setTimeout(flushScroll, 40);
    return;
  }
  const lines = Math.max(-12, Math.min(12, scrollLines));
  scrollLines -= lines;
  if (await action({action:"scroll", lines})) setTimeout(refresh, 28);
  if (scrollLines && scrollTimer == null) scrollTimer = setTimeout(flushScroll, 20);
}
el("chat").addEventListener("wheel", (event) => {
  event.preventDefault();
  if (event.deltaY) queueScroll(Math.sign(event.deltaY) * Math.max(1,
    Math.round(Math.abs(event.deltaY) / (event.deltaMode ? 1 : 19))));
}, {passive:false});
el("chat").addEventListener("keydown", (event) => {
  const lines = ({ArrowUp:-1, ArrowDown:1, PageUp:-10, PageDown:10})[event.key];
  if (lines) {
    event.preventDefault();
    queueScroll(lines);
  }
});
let touchPosition;
el("chat").addEventListener("touchstart", (event) => { touchPosition = event.touches[0]?.clientY; }, {passive:true});
el("chat").addEventListener("touchmove", (event) => {
  const next = event.touches[0]?.clientY;
  if (touchPosition == null || next == null) return;
  const lines = Math.trunc((touchPosition - next) / 14);
  if (!lines) return;
  touchPosition -= lines * 14;
  queueScroll(lines);
}, {passive:true});
new ResizeObserver(fitScreen).observe(el("chat"));
if (matchMedia("(pointer: coarse)").matches) {
  document.addEventListener("gesturestart", (event) => event.preventDefault(), {passive:false});
  document.addEventListener("touchmove", (event) => {
    if (event.touches.length > 1) event.preventDefault();
  }, {passive:false});
}
if (window.visualViewport) {
  const fitViewport = () => {
    document.documentElement.style.setProperty("--viewport-height", `${Math.floor(window.visualViewport.height)}px`);
  };
  window.visualViewport.addEventListener("resize", fitViewport);
  fitViewport();
}
refresh();
