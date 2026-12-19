const el = (id) => document.getElementById(id);
let previousOverlay = "";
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
  const keys = rows.map(row => JSON.stringify(row));
  // A streaming reply can push the entire window up by a few lines.
  // Drop only the departing nodes, then reuse the aligned rows below.
  if (existing.length && existing[0].rowKey !== keys[0]) {
    const shift = existing.findIndex((node, i) => node.rowKey === keys[0]
      && existing[i + 1]?.rowKey === keys[1] && existing[i + 2]?.rowKey === keys[2]);
    if (shift > 0) existing.splice(0, shift).forEach(node => node.remove());
  }
  rows.forEach((row, index) => {
    const key = keys[index];
    if (existing[index]?.rowKey === key) return;
    const element = rowElement(row);
    element.rowKey = key;
    if (existing[index]) existing[index].replaceWith(element);
    else container.append(element);
  });
  existing.slice(rows.length).forEach((row) => row.remove());
}

// Keep the currently visible page stable while the user reads. Polling can
// still deliver approvals and live status without replacing the rows.
let displayed = null;
let following = true;
function showConversation(frame) {
  const chat = el("chat");
  if (!frame) {
    el("rows").replaceChildren();
    chat.querySelector(".overlay")?.remove();
    chat.className = "";
    displayed = null;
    el("older").hidden = el("newer").hidden = el("latest").hidden = true;
    previousOverlay = "";
    el("footer").replaceChildren();
    return;
  }
  document.documentElement.style.setProperty("--background", frame.background || "#101318");
  document.documentElement.style.setProperty("--foreground", frame.foreground || "#e7edf5");
  document.documentElement.style.setProperty("--accent", frame.accent || "#a5c9ff");
  document.documentElement.style.backgroundColor = "var(--background)";
  document.documentElement.style.color = "var(--foreground)";
  const previous = displayed;
  const buffered = frame.buffered;
  const samePage = buffered && previous?.buffered && frame.back === previous.back;
  if (samePage && !following && frame.width === previous.width) return;
  const oldTop = chat.scrollTop;
  displayed = frame;
  chat.className = buffered ? "local" : "";
  el("older").hidden = !buffered || !frame.older;
  el("newer").hidden = !buffered || !frame.back;
  const end = buffered || frame.composer == null ? undefined : frame.composer + 1;
  updateRows(el("rows"), frame.rows.slice(0, end));
  updateRows(el("footer"), buffered || frame.footer == null ? [] : frame.rows.slice(frame.footer));
  if (buffered) {
    // Adjacent pages overlap. Start near the same text after either button.
    if (previous?.buffered && previous.back !== frame.back && !following) {
      const delta = frame.back - previous.back;
      const line = parseFloat(getComputedStyle(chat).lineHeight);
      const shift = (frame.rows.length - previous.rows.length + delta) * line;
      chat.scrollTop = oldTop + shift;
    } else if (!samePage || following) {
      chat.scrollTop = chat.scrollHeight;
    }
    following = !frame.back && chat.scrollHeight - chat.clientHeight - chat.scrollTop < 4;
  } else {
    chat.scrollTop = 0;
    following = true;
  }
  el("latest").hidden = following;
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
  const field = el("message");
  field.style.height = "44px";
  field.style.height = field.scrollHeight + "px";
  el("slash").hidden = !!value && value !== "/";
  const list = el("commands");
  const matches = /^\/[\w-]*$/.test(value) ? (snapshot?.commands || []).filter(([command]) => command.startsWith(value)) : [];
  list.hidden = !matches.length;
  list.replaceChildren(...matches.map(([command, help]) => {
    const option = document.createElement("button");
    option.textContent = `${command}  ${help}`;
    option.addEventListener("click", () => {
      el("message").value = command + " ";
      showCommands();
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
  // Keyboard, composer and prompt height changes need no server layout for chat.
  const rows = frame?.buffered ? 36 : Math.floor(el("chat").clientHeight / lineHeight)
    + Math.round(el("footer").clientHeight / lineHeight) + inputRows;
  const size = `${columns}x${rows}`;
  if (size === measured || columns < 1) return;
  if (pending) {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(fitScreen, 180);
    return;
  }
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
  if (refreshing || document.hidden) return;
  refreshing = true;
  try {
    const headers = revision ? {"If-None-Match": revision} : {};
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
    if (next.status === "ready") {
      document.title = next.title || "eirene Remote";
      el("title").textContent = document.title;
      el("activity").textContent = next.prompt ? "Needs input" : next.busy ? "Working" : "Live";
      el("notice").hidden = !next.notice;
      el("notice").textContent = next.notice || "";
      el("dismiss").hidden = !next.frame?.dismissible;
      el("stop").hidden = !next.busy;
      el("send").hidden = next.busy;
      showConversation(next.frame);
      showPrompt(next.prompt);
      showArtifacts(next.artifacts || []);
      fitScreen();
    }
  } catch (error) {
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
      const delay = snapshot?.status !== "ready" ? 800 : !following ? 1400 : snapshot.busy ? 450 : 1100;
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
el("attach").addEventListener("click", () => fileInput.click());
fileInput.addEventListener("change", () => {
  const file = fileInput.files[0];
  el("attachment").hidden = !file;
  el("filename").textContent = file ? `[${file.name}]` : "";
});
el("remove").addEventListener("click", () => {
  fileInput.value = "";
  el("attachment").hidden = true;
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
  field.readOnly = true;
  el("attach").disabled = el("remove").disabled = el("slash").disabled = true;
  el("error").hidden = true;
  try {
    if (file?.size > 2 * 1024 * 1024) throw new Error("Choose a file up to 2 MiB.");
    if (file && field.value.trim().startsWith("/")) throw new Error("Attach files to a message rather than a slash command.");
    const upload = file ? {name:file.name, data:await encodeFile(file)} : undefined;
    if (await action({action:"send", text:field.value, file:upload})) {
      following = true;
      field.value = "";
      fileInput.value = "";
      el("attachment").hidden = true;
      showCommands();
      setTimeout(refresh, 90);
    }
  } catch (error) {
    showError(error.message);
  } finally {
    submitting = false;
    field.readOnly = false;
    el("attach").disabled = el("remove").disabled = el("slash").disabled = false;
  }
});

el("stop").addEventListener("click", () => action({action:"stop_turn"}));
el("slash").onclick = () => {
  const field = el("message");
  field.value = field.value === "/" ? "" : "/";
  showCommands();
  field.focus();
};
el("message").addEventListener("input", showCommands);
el("message").addEventListener("keydown", (event) => {
  if (!matchMedia("(pointer: coarse)").matches && event.key === "Enter" && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    el("compose").requestSubmit();
  }
});
el("dismiss").addEventListener("click", () => action({action:"dismiss"}));
const chat = el("chat");
chat.addEventListener("scroll", () => {
  if (!displayed?.buffered) return;
  following = !displayed.back && chat.scrollHeight - chat.clientHeight - chat.scrollTop < 4;
  el("latest").hidden = following;
  if (following && displayed !== snapshot?.frame && snapshot?.frame) showConversation(snapshot.frame);
}, {passive:true});

async function navigatePage(data) {
  if (await action(data)) setTimeout(refresh, 90);
}
el("older").onclick = () => navigatePage({action:"scroll", lines:-80});
el("newer").onclick = () => navigatePage({action:"scroll", lines:80});
el("latest").onclick = () => {
  following = true;
  if (displayed?.back) navigatePage({action:"latest"});
  else showConversation(snapshot?.frame);
};

// Only fixed-size terminal panels need server-side navigation.
let scrollLines = 0;
let scrollTimer;
function queueScroll(lines) {
  scrollLines = Math.max(-48, Math.min(48, scrollLines + lines));
  if (scrollTimer == null) scrollTimer = setTimeout(flushScroll, 70);
}
async function flushScroll() {
  scrollTimer = null;
  if (displayed?.buffered || !displayed) {
    scrollLines = 0;
    return;
  }
  if (!scrollLines) return;
  if (pending) {
    scrollTimer = setTimeout(flushScroll, 40);
    return;
  }
  const lines = Math.max(-12, Math.min(12, scrollLines));
  scrollLines -= lines;
  if (await action({action:"scroll", lines})) setTimeout(refresh, 28);
  if (scrollLines && scrollTimer == null) scrollTimer = setTimeout(flushScroll, 70);
}
el("chat").addEventListener("wheel", (event) => {
  if (displayed?.buffered) return;
  event.preventDefault();
  if (event.deltaY) queueScroll(Math.sign(event.deltaY) * Math.max(1,
    Math.round(Math.abs(event.deltaY) / (event.deltaMode ? 1 : 19))));
}, {passive:false});
el("chat").addEventListener("keydown", (event) => {
  if (displayed?.buffered) return;
  const lines = ({ArrowUp:-1, ArrowDown:1, PageUp:-10, PageDown:10})[event.key];
  if (lines) {
    event.preventDefault();
    queueScroll(lines);
  }
});
let touchPosition;
el("chat").addEventListener("touchstart", (event) => { touchPosition = event.touches[0]?.clientY; }, {passive:true});
el("chat").addEventListener("touchmove", (event) => {
  if (displayed?.buffered) return;
  const next = event.touches[0]?.clientY;
  if (event.touches.length !== 1 || touchPosition == null || next == null) return;
  const lines = Math.trunc((touchPosition - next) / 14);
  if (!lines) return;
  touchPosition -= lines * 14;
  queueScroll(lines);
}, {passive:true});
let resizeTimer;
new ResizeObserver(() => {
  if (displayed?.buffered && following) chat.scrollTop = chat.scrollHeight;
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(fitScreen, 180);
}).observe(el("chat"));
if (window.visualViewport) {
  const fitViewport = () => {
    const viewport = window.visualViewport;
    if (viewport.scale === 1) {
      document.documentElement.style.setProperty("--viewport-height", `${Math.floor(viewport.height)}px`);
    }
  };
  window.visualViewport.addEventListener("resize", fitViewport);
  fitViewport();
}
refresh();
