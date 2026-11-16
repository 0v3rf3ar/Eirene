/* Eirene web interface. No dependencies, nothing loaded from elsewhere. */
(() => {
'use strict';

// ---------------------------------------------------------------------------------------------
// small helpers
// ---------------------------------------------------------------------------------------------

const $ = (selector, root = document) => root.querySelector(selector);
const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

function el(tag, props, ...kids) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props || {})) {
    if (value === false || value == null) continue;
    if (key === 'class') node.className = value;
    else if (key === 'text') node.textContent = value;
    else if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    else node.setAttribute(key, value === true ? '' : value);
  }
  for (const kid of kids.flat()) {
    if (kid == null || kid === false) continue;
    node.append(kid.nodeType ? kid : document.createTextNode(String(kid)));
  }
  return node;
}

const ESC = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
const esc = (text) => String(text).replace(/[&<>"']/g, (c) => ESC[c]);

function debounce(fn, ms) {
  let timer = 0;
  return (...args) => { clearTimeout(timer); timer = setTimeout(() => fn(...args), ms); };
}

function ago(seconds) {
  const diff = Date.now() / 1000 - seconds;
  if (diff < 60) return 'just now';
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  if (diff < 86400 * 7) return `${Math.floor(diff / 86400)}d ago`;
  return new Date(seconds * 1000).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

function human(count) {
  if (count >= 1e6) return (count / 1e6).toFixed(1).replace(/\.0$/, '') + 'M';
  if (count >= 1e3) return (count / 1e3).toFixed(1).replace(/\.0$/, '') + 'k';
  return String(count);
}

function store(key, value) {
  try {
    if (value === undefined) return localStorage.getItem(key);
    if (value === null) localStorage.removeItem(key); else localStorage.setItem(key, value);
  } catch { /* private mode: the setting just does not persist */ }
  return null;
}

// ---------------------------------------------------------------------------------------------
// colours: every Eirene theme, derived the way the design derives them from Tokyo Night
// ---------------------------------------------------------------------------------------------

function rgb(hex) {
  let h = String(hex).replace('#', '');
  if (h.length === 3) h = [...h].map((c) => c + c).join('');
  const n = parseInt(h, 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}
const toHex = (c) => '#' + c.map((v) => Math.round(Math.max(0, Math.min(255, v))).toString(16).padStart(2, '0')).join('');
// mix(a, b, t): t of a over b
function mix(a, b, t) { const x = rgb(a), y = rgb(b); return toHex(x.map((v, i) => v * t + y[i] * (1 - t))); }

// WCAG contrast of two colours, and the least mix of fg into bg that reaches a wanted ratio.
function contrast(a, b) {
  const lum = (hex) => { const [r, g, bl] = rgb(hex).map((v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; }); return 0.2126 * r + 0.7152 * g + 0.0722 * bl; };
  const x = lum(a), y = lum(b);
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}
function readable(fg, bg, start, ratio = 4.5) {
  let t = start;
  while (t < 1 && contrast(mix(fg, bg, t), bg) < ratio) t += 0.02;
  return mix(fg, bg, Math.min(t, 1));
}

function applyTheme(theme) {
  const root = document.documentElement;
  const dark = theme.dark !== false;
  const v = {
    '--bg': theme.bg, '--fg': theme.fg, '--accent': theme.accent, '--ok': theme.ok, '--err': theme.err,
    '--warn': theme.warn, '--panel': theme.panel,
    '--muted': readable(theme.fg, theme.bg, 0.62), '--faint': readable(theme.fg, theme.bg, 0.4),
    '--line': mix(theme.accent, theme.bg, 0.38),
    '--user': mix(theme.panel, theme.fg, 0.93),
    '--side': dark ? mix('#000000', theme.bg, 0.24) : mix('#000000', theme.bg, 0.05),
    '--foot': mix(theme.fg, theme.bg, 0.05), '--hover': mix(theme.fg, theme.bg, 0.07),
    '--shell': theme.shell || '#ff4d4d',
  };
  for (const [key, value] of Object.entries(v)) root.style.setProperty(key, value);
  if (dark) root.removeAttribute('data-light'); else root.setAttribute('data-light', '');
  const meta = $('meta[name="theme-color"]');
  if (meta) meta.setAttribute('content', theme.bg);
}

// ---------------------------------------------------------------------------------------------
// markdown and code highlighting (small, and safe: everything is escaped before it is shaped)
// ---------------------------------------------------------------------------------------------

const KW = {
  py: 'and as assert async await break class continue def del elif else except finally for from global if import in is lambda nonlocal not or pass raise return try while with yield None True False self cls',
  js: 'async await break case catch class const continue debugger default delete do else export extends finally for from function if import in instanceof let new of return static super switch this throw try typeof var void while with yield null undefined true false interface type enum implements readonly public private protected as',
  sh: 'if then else elif fi for while do done case esac in function return local export source alias unset echo cd exit set shift test',
  rs: 'as break const continue crate else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while async await dyn',
  go: 'break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var nil true false',
  c: 'auto break case char const continue default do double else enum extern float for goto if inline int long register return short signed sizeof static struct switch typedef union unsigned void volatile while class public private protected namespace template typename using new delete this nullptr true false bool',
  java: 'abstract boolean break byte case catch char class const continue default do double else enum extends final finally float for if implements import instanceof int interface long native new package private protected public return short static super switch synchronized this throw throws try void volatile while null true false var',
  sql: 'select from where and or not insert into values update set delete create table drop alter index join left right inner outer on group by order having limit as distinct null is in like union all primary key foreign references',
  css: 'important',
  json: 'true false null', yaml: 'true false null', toml: 'true false',
};
const LANGS = {
  python: ['py', '#'], py: ['py', '#'], javascript: ['js', '//'], js: ['js', '//'], jsx: ['js', '//'], typescript: ['js', '//'], ts: ['js', '//'], tsx: ['js', '//'],
  bash: ['sh', '#'], sh: ['sh', '#'], shell: ['sh', '#'], zsh: ['sh', '#'], rust: ['rs', '//'], rs: ['rs', '//'], go: ['go', '//'],
  c: ['c', '//'], cpp: ['c', '//'], 'c++': ['c', '//'], h: ['c', '//'], java: ['java', '//'], kotlin: ['java', '//'], cs: ['java', '//'], csharp: ['java', '//'],
  sql: ['sql', '--'], css: ['css', null], json: ['json', null], yaml: ['yaml', '#'], yml: ['yaml', '#'], toml: ['toml', '#'], html: ['html', null], xml: ['html', null],
};
const sets = {};
function kwSet(name) { return sets[name] || (sets[name] = new Set((KW[name] || '').split(' '))); }

function highlight(code, lang) {
  const def = LANGS[(lang || '').toLowerCase()];
  if (!def) return esc(code);
  const [family, comment] = def;
  const words = kwSet(family);
  const n = code.length;
  let out = '', i = 0;
  const span = (cls, text) => `<span class="tk-${cls}">${esc(text)}</span>`;
  while (i < n) {
    const c = code[i];
    if (comment && code.startsWith(comment, i)) {
      let j = code.indexOf('\n', i); if (j < 0) j = n;
      out += span('c', code.slice(i, j)); i = j; continue;
    }
    if (comment === '//' && code.startsWith('/*', i)) {
      let j = code.indexOf('*/', i + 2); j = j < 0 ? n : j + 2;
      out += span('c', code.slice(i, j)); i = j; continue;
    }
    if (family === 'html' && code.startsWith('<!--', i)) {
      let j = code.indexOf('-->', i + 4); j = j < 0 ? n : j + 3;
      out += span('c', code.slice(i, j)); i = j; continue;
    }
    if (c === '"' || c === "'" || (c === '`' && family !== 'py' && family !== 'sh')) {
      let j = i + 1;
      const triple = family === 'py' && code.startsWith(c.repeat(3), i);
      if (triple) {
        j = code.indexOf(c.repeat(3), i + 3); j = j < 0 ? n : j + 3;
      } else {
        while (j < n && code[j] !== c && (code[j] !== '\n' || c === '`')) { if (code[j] === '\\') j++; j++; }
        j = Math.min(n, j + 1);
      }
      out += span('s', code.slice(i, j)); i = j; continue;
    }
    if (/[0-9]/.test(c) && !/[\w.]/.test(code[i - 1] || '')) {
      let j = i; while (j < n && /[0-9a-fA-FxX._]/.test(code[j])) j++;
      out += span('n', code.slice(i, j)); i = j; continue;
    }
    if (/[A-Za-z_$]/.test(c)) {
      let j = i; while (j < n && /[\w$]/.test(code[j])) j++;
      const word = code.slice(i, j);
      const next = code.slice(j).match(/^\s*(.)/);
      if (words.has(word) || (family === 'sql' && words.has(word.toLowerCase()))) out += span('k', word);
      else if (next && next[1] === '(' && family !== 'json') out += span('f', word);
      else if (/^[A-Z][a-z]/.test(word) && family !== 'json') out += span('t', word);
      else out += esc(word);
      i = j; continue;
    }
    out += esc(c); i++;
  }
  return out;
}

function inline(source) {
  const codes = [];
  let s = source.replace(/`([^`\n]+)`/g, (_, c) => { codes.push(c); return `\u0000${codes.length - 1}\u0000`; });
  s = esc(s);
  s = s.replace(/\[([^\]\n]+)\]\((https?:\/\/[^\s)]+|mailto:[^\s)]+)\)/g,
    (_, text, url) => `<a href="${url}" target="_blank" rel="noopener noreferrer">${text}</a>`);
  s = s.replace(/(^|[\s(])(https?:\/\/[^\s<)]+[^\s<).,;:!?])/g,
    (_, lead, url) => `${lead}<a href="${url}" target="_blank" rel="noopener noreferrer">${url}</a>`);
  s = s.replace(/\*\*([^*\n]+?)\*\*/g, '<strong>$1</strong>');
  s = s.replace(/(^|[^*\w])\*([^*\s][^*\n]*?)\*(?![*\w])/g, '$1<em>$2</em>');
  s = s.replace(/(^|[^\w])_([^_\s][^_\n]*?)_(?![\w])/g, '$1<em>$2</em>');
  s = s.replace(/~~([^~\n]+?)~~/g, '<del>$1</del>');
  return s.replace(/\u0000(\d+)\u0000/g, (_, i) => `<code>${esc(codes[Number(i)])}</code>`);
}

function renderList(items) {
  let html = '';
  const stack = [];
  for (const item of items) {
    while (stack.length && item.indent < stack[stack.length - 1].indent) html += `</li></${stack.pop().tag}>`;
    const top = stack[stack.length - 1];
    if (!top || item.indent > top.indent) {
      html += `<${item.tag} dir="auto">`;
      stack.push({ indent: item.indent, tag: item.tag });
    } else {
      html += '</li>';
    }
    html += `<li dir="auto">${inline(item.text)}`;
  }
  while (stack.length) html += `</li></${stack.pop().tag}>`;
  return html;
}

function markdown(src, streaming) {
  const lines = String(src).replace(/\r\n?/g, '\n').split('\n');
  let html = '';
  let i = 0;
  const isBlockStart = (line) => /^(#{1,6}\s|```|>\s?|\s*([-*+]|\d+[.)])\s+|(-{3,}|\*{3,}|_{3,})\s*$)/.test(line);
  while (i < lines.length) {
    const line = lines[i];
    const fence = /^\s*```\s*([\w+#.-]*)\s*$/.exec(line);
    if (fence) {
      const body = [];
      i++;
      while (i < lines.length && !/^\s*```\s*$/.test(lines[i])) body.push(lines[i++]);
      i++;
      const lang = fence[1];
      html += `<pre dir="ltr">${lang ? `<span class="lang">${esc(lang)}</span>` : ''}<button class="copy" type="button">copy</button><code>${highlight(body.join('\n'), lang)}</code></pre>`;
      continue;
    }
    if (!line.trim()) { i++; continue; }
    const heading = /^(#{1,6})\s+(.*)$/.exec(line);
    if (heading) { const level = Math.min(4, heading[1].length); html += `<h${level} dir="auto">${inline(heading[2])}</h${level}>`; i++; continue; }
    if (/^\s*(-{3,}|\*{3,}|_{3,})\s*$/.test(line)) { html += '<hr>'; i++; continue; }
    if (/^>\s?/.test(line)) {
      const quote = [];
      while (i < lines.length && /^>\s?/.test(lines[i])) quote.push(lines[i++].replace(/^>\s?/, ''));
      html += `<blockquote dir="auto">${markdown(quote.join('\n'))}</blockquote>`;
      continue;
    }
    if (/\|/.test(line) && i + 1 < lines.length && /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(lines[i + 1])) {
      const cells = (row) => row.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim());
      const head = cells(line);
      i += 2;
      const rows = [];
      while (i < lines.length && /\|/.test(lines[i]) && lines[i].trim()) rows.push(cells(lines[i++]));
      html += `<table dir="auto"><thead><tr>${head.map((c) => `<th>${inline(c)}</th>`).join('')}</tr></thead><tbody>${rows.map((r) => `<tr>${r.map((c) => `<td>${inline(c)}</td>`).join('')}</tr>`).join('')}</tbody></table>`;
      continue;
    }
    if (/^\s*([-*+]|\d+[.)])\s+/.test(line)) {
      const items = [];
      while (i < lines.length) {
        const m = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/.exec(lines[i]);
        if (m) { items.push({ indent: Math.floor(m[1].replace(/\t/g, '  ').length / 2), tag: /\d/.test(m[2]) ? 'ol' : 'ul', text: m[3] }); i++; }
        else if (lines[i].trim() && /^\s{2,}\S/.test(lines[i]) && items.length) { items[items.length - 1].text += ' ' + lines[i].trim(); i++; }
        else break;
      }
      html += renderList(items);
      continue;
    }
    const para = [line];
    i++;
    while (i < lines.length && lines[i].trim() && !isBlockStart(lines[i])) para.push(lines[i++]);
    html += `<p dir="auto">${para.map(inline).join('<br>')}</p>`;
  }
  return html;
}

// ---------------------------------------------------------------------------------------------
// state and the server
// ---------------------------------------------------------------------------------------------

const S = {
  token: '', state: null, sessions: [], scope: 'folder', query: '', cur: null, status: {},
  themes: [], theme: null, running: false, readonly: false, decision: null,
  files: [], following: true, tools: 0, history: [], histAt: 0, shell: false, opening: 0, streamId: 0, abort: null,
  models: {}, menu: null, commands: [], prefs: { thinking: store('eirene.thinking') !== 'off', expand: store('eirene.expand') === 'on' },
};
const L = { reply: null, thought: null, tools: new Map(), plan: null, shell: null, compaction: null, aside: null, fresh: true };

async function api(path, { method = 'GET', body } = {}) {
  const res = await fetch('api/' + path, {
    method, headers: { 'X-Eirene-Token': S.token, ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}) },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  let data = null;
  try { data = await res.json(); } catch { /* no body */ }
  if (!res.ok) { const err = new Error((data && data.error) || res.statusText || 'request failed'); err.status = res.status; throw err; }
  return data;
}

function toast(text, bad) {
  const node = $('#toast');
  node.textContent = text; node.className = 'toast' + (bad ? ' bad' : ''); node.hidden = false;
  clearTimeout(toast.t); toast.t = setTimeout(() => { node.hidden = true; }, bad ? 5200 : 2600);
}

function setConn(kind, text) {
  const node = $('#conn');
  node.className = 'conn' + (kind === 'ok' ? '' : ' ' + kind);
  const labels = { ok: 'connected', work: 'working', warn: 'reconnecting', off: 'offline' };
  $('#connText').textContent = text || labels[kind] || kind;
}

// ---------------------------------------------------------------------------------------------
// transcript
// ---------------------------------------------------------------------------------------------

const scroller = $('#scroller');
const transcript = $('#transcript');

function atBottom() { return scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 90; }
function toBottom(force) {
  if (!force && !S.following) return;
  requestAnimationFrame(() => { scroller.scrollTop = scroller.scrollHeight; });
}
scroller.addEventListener('scroll', () => {
  S.following = atBottom();
  $('#jump').hidden = S.following;
}, { passive: true });
$('#jump').addEventListener('click', () => { S.following = true; toBottom(true); $('#jump').hidden = true; });

function put(node) {
  const welcome = $('.welcome', transcript);
  if (welcome) welcome.remove();
  transcript.append(node);
  toBottom();
  return node;
}

function clearTranscript() {
  closeFloats();
  transcript.replaceChildren();
  Object.assign(L, { reply: null, thought: null, plan: null, shell: null, compaction: null, aside: null, fresh: true });
  L.tools.clear();
  S.tools = 0;
}

// Text direction. The first strong letter decides, the way the browser's own dir="auto" does, so a
// message in Arabic, Persian, Hebrew, Urdu … is laid out right-to-left and anything else stays as it was.
const RTL_LETTER = /[\u0590-\u08FF\u200F\u202B\uFB1D-\uFDFF\uFE70-\uFEFF]|\uD802[\uDC00-\uDFFF]|\uD803[\uDC00-\uDFFF]|\uD83A[\uDC00-\uDFFF]/;
const LTR_LETTER = /[A-Za-z\u00C0-\u024F\u0370-\u058F\u0900-\u1FFF\u2C00-\uD7FF\uF900-\uFB1C]/;
function textDir(text) {
  const sample = String(text || '').replace(/```[\s\S]*?(```|$)/g, ' ').replace(/https?:\/\/\S+|`[^`]*`/g, ' ').slice(0, 600);
  for (const ch of sample) {
    if (RTL_LETTER.test(ch)) return 'rtl';
    if (LTR_LETTER.test(ch)) return 'ltr';
  }
  return 'ltr';
}

function copyButton() { return el('button', { class: 'msgcopy', type: 'button', title: 'Copy this message', 'aria-label': 'Copy this message', text: 'copy' }); }

function userRow(text, files) {
  const node = el('div', { class: 'user', dir: textDir(text) }, el('span', { class: 'mark', text: '❯' }),
    el('div', { class: 'text', dir: 'auto' }, text), files && files.length ? el('div', { class: 'files' }, files.map((f) => el('span', { text: f }))) : null,
    copyButton());
  node._src = String(text || '');
  return node;
}

function replyNode(who) {
  const node = el('div', { class: 'reply' }, copyButton());
  if (who) node.append(el('div', { class: 'who' }, el('img', { src: 'eirene.png', alt: '', width: '18', height: '18' }), 'Eirene'));
  node.append(el('div', { class: 'md' }));
  return node;
}

function replyBlock(text, who) {
  const node = replyNode(who);
  $('.md', node).innerHTML = markdown(text);
  node.dir = textDir(text); node._src = String(text || '');
  return node;
}

transcript.addEventListener('click', (event) => {
  const whole = event.target.closest('.msgcopy');
  if (whole) {
    const src = whole.parentElement._src || whole.parentElement.textContent;
    navigator.clipboard.writeText(src).then(() => { whole.textContent = 'copied'; setTimeout(() => { whole.textContent = 'copy'; }, 1400); }, () => toast('could not copy', true));
    return;
  }
  const copy = event.target.closest('.copy');
  if (copy) {
    const code = copy.parentElement.querySelector('code');
    navigator.clipboard.writeText(code.textContent).then(() => { copy.textContent = 'copied'; setTimeout(() => { copy.textContent = 'copy'; }, 1400); }, () => toast('could not copy', true));
    return;
  }
  const fold = event.target.closest('.fold');
  if (fold) { fold.parentElement.classList.toggle('open'); renderDiffInto(fold.parentElement); return; }
  const think = event.target.closest('.thinking');
  if (think) { think.classList.toggle('open'); return; }
  const row = event.target.closest('.tool.has-out .row');
  if (row) {
    const out = row.parentElement.querySelector('.out');
    if (out) { out.hidden = !out.hidden; const more = row.querySelector('.more'); if (more) more.textContent = out.hidden ? '▸' : '▾'; }
  }
});

// ---- diffs ---------------------------------------------------------------------------------

const DIFF_FOLD = 26;

function diffBlock(diff) {
  const box = el('div', { class: 'diff' });
  box.dataset.diff = diff;
  renderDiffInto(box);
  return box;
}

function renderDiffInto(box) {
  let lines = String(box.dataset.diff || '').split('\n').filter((l) => !/^(---|\+\+\+) /.test(l) && l !== '');
  // One hunk needs no header: the tool line above already names the file. Several get a divider.
  const hunks = lines.filter((l) => l.startsWith('@@')).length;
  lines = hunks <= 1 ? lines.filter((l) => !l.startsWith('@@')) : lines.map((l) => (l.startsWith('@@') ? '@@ ⋯' : l));
  const open = box.classList.contains('open');
  const shown = open || lines.length <= DIFF_FOLD + 4 ? lines : lines.slice(0, DIFF_FOLD);
  box.replaceChildren();
  for (const line of shown) {
    const sign = line[0];
    let cls = 'ctx', text = line;
    if (sign === '+') { cls = 'add'; text = '+ ' + line.slice(1); }
    else if (sign === '-') { cls = 'del'; text = '- ' + line.slice(1); }
    else if (line.startsWith('@@')) { cls = 'hunk'; text = '⋯'; }
    else if (sign === ' ') { text = '  ' + line.slice(1); }
    box.append(el('span', { class: 'ln ' + cls, text }));
  }
  if (!open && shown.length < lines.length) box.append(el('button', { class: 'fold', type: 'button', text: `… ${lines.length - shown.length} more lines` }));
  else if (open && lines.length > DIFF_FOLD + 4) box.append(el('button', { class: 'fold', type: 'button', text: 'show less' }));
}

// ---- tools ---------------------------------------------------------------------------------

const SPIN = '⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏';
let spinAt = 0;
setInterval(() => {
  // The terminal's accessible settings apply here too: no spinner, a plain marker instead.
  const still = document.documentElement.hasAttribute('data-calm');
  spinAt = (spinAt + 1) % SPIN.length;
  for (const node of $$('.tool.run .ico')) node.textContent = still ? '*' : SPIN[spinAt];
}, 90);

function toolNode(info) {
  const node = el('div', { class: 'tool run' });
  node.dataset.id = info.id || '';
  const row = el('div', { class: 'row' },
    el('span', { class: 'ico', text: SPIN[0] }), el('span', { class: 'verb', text: info.verb || info.name || '' }),
    el('span', { class: 'label', text: info.label || '' }), el('span', { class: 'detail' }), el('span', { class: 'time' }),
    el('span', { class: 'more' }));
  node.append(row);
  return node;
}

function fillTool(node, info) {
  if (info.running) {
    // Handed to the background: the line stays live until the command reports back.
    node.classList.add('run'); node.classList.remove('ok', 'err');
    $('.detail', node).textContent = info.detail || 'running in the background';
    return;
  }
  node.classList.remove('run');
  node.classList.toggle('ok', !info.error);
  node.classList.toggle('err', !!info.error);
  $('.ico', node).textContent = info.error ? '✗' : '✓';
  if (info.label != null && info.label !== '') $('.label', node).textContent = info.label;
  $('.detail', node).textContent = info.detail || '';
  $('.time', node).textContent = info.seconds >= 2 ? `${Math.round(info.seconds)}s` : '';
  const output = (info.output || '').trim();
  const hasOut = output && !info.edit;
  let out = $('.out', node);
  if (hasOut) {
    if (!out) { out = el('pre', { class: 'out' }); out.hidden = !S.prefs.expand; node.append(out); }
    out.textContent = output;
    node.classList.add('has-out');
    $('.more', node).textContent = out.hidden ? '▸' : '▾';
  } else if (out) { out.remove(); node.classList.remove('has-out'); $('.more', node).textContent = ''; }
  if (info.diff && !$('.diff', node)) node.append(diffBlock(info.diff));
}

// ---- history ---------------------------------------------------------------------------------

function renderItems(items) {
  let fresh = true;
  for (const item of items) {
    if (item.k === 'user') { put(userRow(item.text, item.files)); fresh = true; }
    else if (item.k === 'assistant') { put(replyBlock(item.text, fresh)); fresh = false; }
    else if (item.k === 'tool') {
      const node = toolNode(item); fillTool(node, item); put(node); S.tools++;
    } else if (item.k === 'shell') { put(shellRow(item.command, item.output, item.exit, item.seconds, true)); fresh = true; }
  }
  L.fresh = fresh;
}

function shellRow(command, output, exit, seconds, done) {
  const bad = done && String(exit) !== '0';
  const head = el('div', { class: 'head' }, el('b', { text: '!' }), el('span', { text: command }),
    !done ? el('span', { class: 'detail', text: '…' }) : null,
    bad ? el('span', { class: 'bad', text: exit === 'killed' || exit == null ? 'killed' : `exit ${exit}` }) : null,
    done && seconds >= 2 ? el('span', { class: 'time', text: `${Math.round(seconds)}s` }) : null);
  const node = el('div', { class: 'shellrow' }, head);
  const text = String(output || '').replace(/\s+$/, '');
  if (text || !done) node.append(el('pre', { class: 'out', text }));
  else node.append(el('div', { class: 'detail note', text: '(no output)' }));
  return node;
}

// ---- live events ---------------------------------------------------------------------------

// What a screen reader hears: a streamed answer is announced once it is whole, not chunk by chunk.
function announce(text, urgent = false) {
  const node = $(urgent ? '#announceNow' : '#announce');
  if (!node) return;
  node.textContent = '';
  setTimeout(() => { node.textContent = String(text).replace(/\s+/g, ' ').trim().slice(0, 600); }, 30);
}
function endReply() {
  if (L.reply && L.reply.live && L.reply.text.trim()) announce('Eirene: ' + L.reply.text);
  L.reply = null;
}
function endThought() { if (L.thought) { L.thought.el.classList.remove('live'); if (!L.thought.text.trim()) L.thought.el.remove(); } L.thought = null; }

function paintReply() {
  const reply = L.reply;
  if (!reply || reply.queued) return;
  reply.queued = true;
  requestAnimationFrame(() => {
    reply.queued = false;
    $('.md', reply.el).innerHTML = markdown(reply.text, true);
    reply.el.dir = textDir(reply.text); reply.el._src = reply.text;
    toBottom();
  });
}

function apply(ev) {
  switch (ev.t) {
    case 'user': endReply(); endThought(); put(userRow(ev.text, ev.files)); L.fresh = true; S.running = true; chrome(); break;
    case 'phase':
      if (ev.name === 'thinking' && !L.thought && !L.reply) startThought('');
      break;
    case 'thought': {
      if (!L.thought) startThought('');
      L.thought.text += ev.text;
      const last = L.thought.text.trim().split(/\n+/).filter(Boolean).pop() || '';
      $('.what', L.thought.el).textContent = 'thinking… ' + last.slice(-160);
      if (L.thought.el.classList.contains('open')) $('.what', L.thought.el).textContent = 'thinking… ' + L.thought.text.trim();
      break;
    }
    case 'answer':
      endThought();
      if (!L.reply) {
        L.reply = { el: put(replyNode(L.fresh)), text: '', live: true, queued: false };
        L.fresh = false;
      }
      L.reply.text += ev.text;
      paintReply();
      break;
    case 'tool_preview': {
      endReply(); endThought();
      let node = L.tools.get(ev.id);
      if (!node) { node = toolNode(ev); L.tools.set(ev.id, node); put(node); S.tools++; crumb(); }
      if (ev.diff && !$('.diff', node)) node.append(diffBlock(ev.diff));
      break;
    }
    case 'tool_start': {
      endReply(); endThought();
      let node = L.tools.get(ev.id);
      if (!node) { node = toolNode(ev); L.tools.set(ev.id, node); put(node); S.tools++; crumb(); }
      else { $('.verb', node).textContent = ev.verb || $('.verb', node).textContent; if (ev.label) $('.label', node).textContent = ev.label; }
      node.dataset.shell = ev.shell ? '1' : '';
      break;
    }
    case 'tool_output': {
      const node = L.tools.get(ev.id);
      if (node && node.dataset.shell) {
        node._out = ((node._out || '') + ev.chunk).slice(-4000);
        const last = node._out.trim().split('\n').pop() || '';
        $('.detail', node).textContent = last.slice(0, 90);
      }
      break;
    }
    case 'tool_end': {
      let node = L.tools.get(ev.id);
      if (!node) { node = toolNode(ev); L.tools.set(ev.id, node); put(node); S.tools++; crumb(); }
      fillTool(node, { ...ev, edit: !!$('.diff', node) || ['write_file', 'edit_file', 'edit_files'].includes(ev.name) });
      toBottom();
      break;
    }
    case 'plan': renderPlan(ev); break;
    case 'notice':
      if (!ev.transient) {
        const note = el('div', { dir: 'auto', class: 'note' + (ev.kind === 'warn' ? ' warn' : ev.kind === 'fail' ? ' fail' : '') });
        if (ev.markdown) note.innerHTML = markdown(ev.text); else note.textContent = ev.text;
        put(note);
      }
      break;
    case 'panel': put(el('pre', { class: 'panel', text: ev.text })); break;
    case 'diff': {
      const box = el('div', { class: 'panel diffy' }, diffBlock(ev.text));
      put(box);
      if (ev.untracked && ev.untracked.length) put(el('div', { class: 'note', text: 'new files: ' + ev.untracked.join(', ') }));
      break;
    }
    case 'navigate': openSession(ev.session); break;
    case 'theme': { const t = S.themes.find((x) => x.key === ev.key); if (t && (!S.theme || S.theme.key !== t.key)) { S.theme = t; applyTheme(t); } break; }
    case 'cleared': clearTranscript(); hideDecision(); transcript.append(welcome()); crumb(); loadSessions(); break;
    case 'copy': navigator.clipboard.writeText(ev.text).then(() => toast('copied'), () => toast('could not copy', true)); break;
    case 'aside_start': {
      const win = floatWindow('btw', 'side question · not saved', true);
      const md = el('div', { class: 'reply flat md', 'aria-live': 'polite' });
      win.body.replaceChildren(el('div', { class: 'fl-q', dir: 'auto', text: ev.question }), md, el('div', { class: 'fl-wait', text: 'thinking…' }));
      L.aside = { win, md, text: '' }; break;
    }
    case 'aside':
      if (L.aside) {
        L.aside.text += ev.text;
        L.aside.md.innerHTML = markdown(L.aside.text); L.aside.md.dir = textDir(L.aside.text);
        const wait = $('.fl-wait', L.aside.win.body); if (wait) wait.remove();
      }
      break;
    case 'aside_end':
      if (L.aside) {
        const wait = $('.fl-wait', L.aside.win.body); if (wait) wait.remove();
        if (ev.error) L.aside.win.body.append(el('div', { class: 'note fail', text: ev.error }));
      }
      L.aside = null; break;
    case 'popup': floatWindow(ev.title || 'info', ev.title || 'info').body.replaceChildren(el('pre', { class: 'fl-pre', text: ev.text })); break;
    case 'usage': usageWindow(ev); break;
    case 'compaction':
      if (ev.stage === 'complete') { L.compaction?.remove(); L.compaction = null; }
      else if (!L.compaction) L.compaction = put(el('div', { class: 'note', text: 'compacting context…' }));
      break;
    case 'failed': endReply(); endThought(); put(el('div', { class: 'note fail', text: ev.text })); announce('Failed: ' + ev.text, true); break;
    case 'turn_done': endReply(); endThought(); break;
    case 'idle': endReply(); endThought(); S.running = false; chrome(); loadSessions(); break;
    case 'status': S.status = ev; footer(); chrome(); break;
    case 'renamed': if (S.cur) S.cur.name = ev.name; loadSessions(); document.title = ev.name + ' · Eirene'; break;
    case 'shell_start': L.shell = put(shellRow(ev.command, '', null, 0, false)); L.fresh = true; S.running = true; chrome(); break;
    case 'shell_output': if (L.shell) { const out = $('.out', L.shell); out.textContent = (out.textContent + ev.chunk).slice(-8000); toBottom(); } break;
    case 'shell_end': {
      const fresh = shellRow(ev.command, ev.output, ev.exit, ev.seconds, true);
      if (L.shell) L.shell.replaceWith(fresh); else put(fresh);
      L.shell = null; toBottom();
      break;
    }
    case 'approval': case 'choice': showDecision(ev); break;
    case 'decided': if (S.decision && S.decision.id === ev.id) hideDecision(); break;
    default: break;
  }
}

function startThought(text) {
  const node = el('div', { class: 'thinking live', title: 'click to show or hide the whole thought' },
    el('span', { class: 'star', text: '✻' }), el('span', { class: 'what', dir: 'auto', text: 'thinking…' }));
  L.thought = { el: node, text };
  put(node);
}

function renderPlan(ev) {
  const steps = ev.steps || [];
  if (!steps.length) { L.plan?.remove(); L.plan = null; return; }
  const icon = { completed: '✓', in_progress: '◐', pending: '○', blocked: '✗' };
  const cls = { completed: 'done', in_progress: 'doing', pending: 'todo', blocked: 'blocked' };
  const list = el('ul', null, steps.map((s) => el('li', { class: cls[s.status] || 'todo' }, el('span', { text: icon[s.status] || '○' }), el('span', { text: s.step || s.title || s.text || '' }))));
  const node = el('div', { class: 'planbox' }, el('h4', { text: 'plan' }), list);
  if (L.plan && L.plan.isConnected) L.plan.replaceWith(node); else put(node);
  L.plan = node;
}

// ---- floating windows (the terminal's pop-up: /usage, /btw, /sandbox …) ---------------------------

const FLOATS = new Map();

function floatWindow(key, title, centered = false) {
  let win = FLOATS.get(key);
  if (win && win.el.isConnected) {
    win.title.textContent = title; win.body.replaceChildren(); win.el.classList.remove('wide');
    return win;
  }
  const titleNode = el('span', { class: 'fl-title', text: title });
  const close = el('button', { class: 'fl-x', type: 'button', 'aria-label': 'Close', title: 'Close (esc)', text: '×', onclick: () => closeFloat(key) });
  const head = el('div', { class: 'fl-head' }, el('span', { class: 'fl-dot', 'aria-hidden': 'true', text: '◆' }), titleNode, close);
  const body = el('div', { class: 'fl-body' });
  const node = el('div', { class: 'float', role: 'dialog', 'aria-label': title, tabindex: '-1' }, head, body);
  win = { el: node, title: titleNode, body, key };
  FLOATS.set(key, win);
  if (centered) {
    // A side question takes the middle of the page, over a blurred veil; a click on the veil closes it.
    const veil = el('div', { class: 'float-veil' }, node);
    veil.addEventListener('pointerdown', (event) => { if (event.target === veil) closeFloat(key); });
    win.veil = veil; node.classList.add('centered');
    document.body.append(veil);
    node.addEventListener('keydown', (event) => { if (event.key === 'Escape') { event.stopPropagation(); closeFloat(key); } });
    node.focus({ preventScroll: true });
    return win;
  }
  document.body.append(node);
  const offset = (FLOATS.size - 1) * 28;
  node.style.left = Math.max(12, Math.round((innerWidth - node.offsetWidth) / 2) + offset) + 'px';
  node.style.top = Math.max(12, Math.round(innerHeight * 0.14) + offset) + 'px';
  head.addEventListener('pointerdown', (event) => {
    if (event.target.closest('button') || event.button !== 0) return;
    const box = node.getBoundingClientRect(), dx = event.clientX - box.left, dy = event.clientY - box.top;
    head.setPointerCapture(event.pointerId); node.classList.add('drag');
    const move = (e) => {
      node.style.left = Math.min(Math.max(8 - box.width + 80, e.clientX - dx), innerWidth - 80) + 'px';
      node.style.top = Math.min(Math.max(0, e.clientY - dy), innerHeight - 40) + 'px';
    };
    const done = () => { node.classList.remove('drag'); head.removeEventListener('pointermove', move); head.removeEventListener('pointerup', done); head.removeEventListener('pointercancel', done); };
    head.addEventListener('pointermove', move); head.addEventListener('pointerup', done); head.addEventListener('pointercancel', done);
  });
  node.addEventListener('pointerdown', () => { for (const other of FLOATS.values()) other.el.style.zIndex = ''; node.style.zIndex = '46'; });
  node.addEventListener('keydown', (event) => { if (event.key === 'Escape') { event.stopPropagation(); closeFloat(key); } });
  node.focus({ preventScroll: true });
  return win;
}

function closeFloat(key) {
  const win = FLOATS.get(key);
  if (!win) return;
  (win.veil || win.el).remove(); FLOATS.delete(key);
  if (key === 'btw') L.aside = null;
  if (!S.readonly && !S.decision && $('#modal').hidden) input.focus({ preventScroll: true });
}
function closeFloats() { for (const key of [...FLOATS.keys()]) closeFloat(key); }

function usageWindow(u) {
  const win = floatWindow('usage', 'usage');
  const n = (v) => Number(v || 0).toLocaleString('en-US');
  const short = (v) => v < 1000 ? String(v) : v < 1e6 ? (v / 1000).toFixed(1).replace(/\.0$/, '') + 'k' : (v / 1e6).toFixed(1).replace(/\.0$/, '') + 'M';
  const stat = (label, value, hint) => el('div', { class: 'us-stat', title: hint || '' }, el('span', { class: 'us-v', text: value }), el('span', { class: 'us-l', text: label }));
  const pct = Math.round((u.share || 0) * 100);
  const bar = el('div', { class: 'us-bar', role: 'img', 'aria-label': `${pct}% input, ${100 - pct}% output` },
    el('i', { class: 'in', style: `width:${u.total ? pct : 0}%` }), el('i', { class: 'out', style: `width:${u.total ? 100 - pct : 0}%` }));
  const parts = [
    el('div', { class: 'us-session' }, el('span', { class: 'us-l', text: 'session' }), el('code', { text: u.session })),
    el('div', { class: 'us-grid' }, stat('input', short(u.input), n(u.input) + ' tokens'), stat('output', short(u.output), n(u.output) + ' tokens'),
      stat('total', short(u.total), n(u.total) + ' tokens'), stat('turns', String(u.turns)),
      stat('context now', '~' + short(u.context), 'estimated size of the conversation sent next'), stat('open for', u.open_for)),
    el('div', { class: 'us-split' }, el('span', { text: u.total ? `${pct}% in` : '—' }), el('span', { text: u.total ? `${100 - pct}% out` : '—' })), bar,
  ];
  if (u.models && u.models.length) {
    parts.push(el('div', { class: 'us-h', text: 'models' }), ...u.models.map((m) => el('div', { class: 'us-model' },
      el('span', { class: 'us-mn', text: m.name }), el('span', { class: 'us-mv', text: `${short(m.input)} in · ${short(m.output)} out` }))));
  }
  parts.push(el('div', { class: 'us-foot' }, !u.sent ? el('span', { text: 'nothing sent yet' })
    : u.cost == null ? el('span', {}, 'cost unavailable ', el('em', { text: '(set model_costs in Settings)' }))
    : el('span', {}, 'estimated cost ', el('b', { text: '$' + u.cost.toFixed(u.cost < 1 ? 4 : 2) }))));
  win.el.classList.add('usage');
  win.body.replaceChildren(...parts);
}

// ---- welcome ---------------------------------------------------------------------------------

const STARTERS = [
  ['◈', 'Explore this project', 'Give me an overview of this project: what it does, how it is laid out, and where to start.'],
  ['✎', 'Fix a bug', 'Help me find and fix a bug. Here is what happens: '],
  ['◎', 'Review my changes', 'Review the uncommitted changes in this repository and point out problems.'],
  ['✓', 'Write tests', 'Write tests for the code I am working on and run them.'],
];

function welcome() {
  const where = (S.cur && S.cur.workspace) || (S.state && S.state.workspace) || '';
  const home = ((S.state && S.state.home) || '').replace(/\/+$/, '');
  const shown = home && (where === home || where.startsWith(home + '/')) ? '~' + where.slice(home.length) : where;
  return el('div', { class: 'welcome' },
    el('div', { class: 'halo' }, el('img', { class: 'face', src: 'eirene.png', alt: 'Eirene', width: '104', height: '104' })),
    el('pre', { class: 'ascii', 'aria-label': 'eirene', text: (S.state && S.state.banner) || 'e i r e n e' }),
    el('p', { class: 'tag', text: 'What are we working on?' }),
    shown ? el('div', { class: 'where', title: where }, el('span', { class: 'pin', 'aria-hidden': 'true', text: '▸' }), el('span', { class: 'wp', text: shown })) : null,
    el('div', { class: 'chips' }, STARTERS.map(([icon, title, prompt]) => el('button', {
      class: 'chip', type: 'button', onclick: () => { setInput(prompt); input.focus(); input.setSelectionRange(prompt.length, prompt.length); },
    }, el('span', { class: 'ci', 'aria-hidden': 'true', text: icon }), el('span', { class: 'ct' }, el('b', { text: title }), el('span', { class: 'cd', text: prompt.replace(/: $/, '…') }))))),
    el('div', { class: 'keys' }, [['/', 'commands'], ['@', 'files'], ['!', 'run a command'], ['shift+tab', 'change mode']].map(([k, d]) => el('span', { class: 'key' }, el('kbd', { text: k }), ' ' + d))));
}

// ---------------------------------------------------------------------------------------------
// chrome: header, footer, composer state
// ---------------------------------------------------------------------------------------------

function showWorkspace(path) {
  path = String(path || '');
  const home = ((S.state && S.state.home) || '').replace(/\/+$/, '');
  const shown = home && (path === home || path.startsWith(home + '/')) ? '~' + path.slice(home.length) : path;
  const parts = shown.split('/').filter(Boolean);
  const name = parts.length ? parts[parts.length - 1] : '/';
  const parent = parts.length > 1 ? shown.slice(0, shown.length - name.length - 1) : (shown.startsWith('/') ? '/' : '');
  $('#wname').textContent = name;
  $('#wpath').textContent = parent ? parent + '/' : '';
  $('#workspace').title = path;
}

function crumb() {
  const id = S.cur ? S.cur.id.slice(0, 4) : '—';
  $('#crumb').textContent = S.cur ? `session ${id} · ${S.tools} tool call${S.tools === 1 ? '' : 's'}` : 'no session';
}

function footer() {
  const s = S.status || {};
  const show = (id, text, cls) => {
    const node = $('#' + id);
    node.hidden = text == null || text === '';
    if (!node.hidden) { if (id === 'fBranch') $('span', node).textContent = text; else node.textContent = text; }
    node.classList.remove('warnc', 'errc'); if (cls) node.classList.add(cls);
  };
  show('fBranch', s.branch);
  show('fChanged', s.branch ? `${s.changed || 0} file${s.changed === 1 ? '' : 's'} changed` : '');
  show('fCtx', s.ctx != null ? `ctx ${s.ctx}%` : '', s.ctx >= 90 ? 'errc' : s.ctx >= 70 ? 'warnc' : '');
  show('fCost', s.cost != null ? (s.cost > 0 && s.cost < 0.01 ? '<$0.01' : '$' + s.cost.toFixed(2)) : (s.tokens ? `${human(s.tokens)} tok` : ''));
  const model = $('#fModel');
  const provider = (S.state?.providers || []).find((p) => p.key === s.provider);
  model.hidden = !s.model;
  model.textContent = s.model ? `${provider ? provider.label.replace(/ \(.*/, '') : s.provider} · ${s.model}` : '';
}

const MODE_LABEL = { manual: 'manual', accept: 'accept-edits', auto: 'auto', plan: 'plan' };

function chrome() {
  const input = $('#input');
  const mode = (S.status && S.status.mode) || (S.cur && S.cur.mode) || 'manual';
  const btn = $('#modeBtn');
  btn.textContent = MODE_LABEL[mode] || mode;
  btn.className = 'mode m-' + mode;
  const ready = !!(S.cur && S.cur.ready) || !!(S.status && S.status.ready);
  const blocked = S.readonly || (!ready && !S.shell);
  const banner = $('#banner');
  if (S.readonly) { banner.hidden = false; banner.className = 'banner info'; banner.textContent = 'This session is open in the terminal, so it is read-only here. Start a new session to work from the browser.'; }
  else if (!ready) { banner.hidden = false; banner.className = 'banner'; banner.textContent = 'No provider is connected. Run /connect in the terminal, then reload this page.'; }
  else banner.hidden = true;
  // A question with options is answered in this same box; every other decision is answered above it.
  const asking = !!S.decision && S.decision.kind === 'choice';
  input.disabled = S.readonly || (!!S.decision && !asking);
  input.placeholder = asking ? 'or type your own answer' : S.decision ? 'answer the question above…' : (S.shell ? 'run a shell command' : 'Ask anything...');
  $('#send').hidden = S.running && !asking;
  $('#stop').hidden = !S.running || asking;
  $('#send').disabled = blocked && !asking;
  $('#attach').disabled = S.readonly || !!S.decision;
  $('#composer').classList.toggle('shell', S.shell);
  $('#marker').textContent = S.shell ? '!' : '❯';
  $('#modeline').querySelector('.hint').textContent = S.shell
    ? ' · shell mode — enter runs it, esc or backspace leaves'
    : ' · shift+tab to change · ctrl+c to stop';
  setConn(S.running ? 'work' : (S.connState || 'ok'));
  crumb();
}

// ---------------------------------------------------------------------------------------------
// sessions list
// ---------------------------------------------------------------------------------------------

function groupOf(mtime) {
  const day = new Date(); day.setHours(0, 0, 0, 0);
  const t = mtime * 1000, d = day.getTime();
  if (t >= d) return 'Today';
  if (t >= d - 86400e3) return 'Yesterday';
  if (t >= d - 7 * 86400e3) return 'Previous 7 days';
  if (t >= d - 30 * 86400e3) return 'Previous 30 days';
  return 'Older';
}

function renderSessions() {
  const list = $('#sessionList');
  const rows = [...S.sessions];
  if (S.cur && !rows.some((r) => r.id === S.cur.id) && !S.query) {
    rows.unshift({ id: S.cur.id, name: S.cur.name || 'New session', mtime: Date.now() / 1000, turns: 0, workspace: S.cur.workspace, running: S.running });
  }
  list.replaceChildren();
  if (!rows.length) { list.append(el('div', { class: 'none', text: S.query ? 'Nothing matches.' : 'No sessions yet. Ask Eirene something.' })); return; }
  let group = '';
  for (const row of rows) {
    const g = groupOf(row.mtime);
    if (g !== group) { group = g; list.append(el('div', { class: 'grp', text: g })); }
    const here = S.cur && S.cur.id === row.id;
    const running = here ? S.running : row.running;
    const state = row.waiting ? el('span', { class: 'state ask', title: 'waiting for you', text: '●' })
      : running ? el('span', { class: 'state run', title: 'working', text: '●' })
      : row.terminal ? el('span', { class: 'state term', title: 'open in the terminal', text: '⌂' }) : null;
    const where = S.scope === 'all' && row.workspace ? row.workspace.split('/').filter(Boolean).pop() + ' · ' : '';
    const item = el('div', { class: 'sess' + (here ? ' on' : ''), role: 'button', tabindex: '0', 'data-id': row.id, title: row.name },
      el('div', { class: 'main2' }, el('span', { class: 'name', text: row.name }),
        row.snippets && row.snippets.length ? el('span', { class: 'snip', text: row.snippets[0] }) : null,
        el('span', { class: 'meta', text: `${where}${row.turns ? row.turns + (row.turns === 1 ? ' turn' : ' turns') + ' · ' : ''}${ago(row.mtime)}` })),
      state,
      el('button', { class: 'kebab', type: 'button', 'aria-label': 'Session menu', text: '⋯', onclick: (e) => { e.stopPropagation(); sessionMenu(row, e.currentTarget); } }));
    item.addEventListener('click', () => { closeDrawer(); if (!here) openSession(row.id); });
    item.addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); item.click(); } });
    list.append(item);
  }
}

const loadSessions = debounce(async () => {
  try {
    const data = await api(`sessions?scope=${S.scope}&q=${encodeURIComponent(S.query)}`);
    S.sessions = data.sessions;
    renderSessions();
  } catch (error) { if (error.status === 401) gate(); }
}, 120);

function sessionMenu(row, anchor) {
  closePops();
  const rect = anchor.getBoundingClientRect();
  const pop = el('div', { class: 'pop', role: 'menu' },
    el('button', { type: 'button', text: 'Rename', onclick: () => { closePops(); renameDialog(row); } }),
    el('button', { type: 'button', text: 'Export as Markdown', onclick: () => { closePops(); downloadExport(row.id, 'markdown'); } }),
    el('button', { type: 'button', text: 'Export as JSON', onclick: () => { closePops(); downloadExport(row.id, 'json'); } }),
    el('button', { type: 'button', class: 'danger', text: 'Delete', onclick: () => { closePops(); deleteDialog(row); } }));
  pop.style.top = Math.min(rect.bottom + 4, window.innerHeight - 100) + 'px';
  pop.style.left = Math.max(8, Math.min(rect.left, window.innerWidth - 180)) + 'px';
  document.body.append(pop);
  setTimeout(() => document.addEventListener('click', closePops, { once: true }), 0);
}
function closePops() { $$('.pop').forEach((p) => p.remove()); }

// ---------------------------------------------------------------------------------------------
// opening, creating, deleting sessions
// ---------------------------------------------------------------------------------------------

async function openSession(id) {
  const mine = ++S.opening;
  stopStream();
  let snap;
  try { snap = await api('sessions/' + id); } catch (error) {
    if (error.status === 401) return gate();
    toast(error.message, true); return;
  }
  if (mine !== S.opening) return;
  S.cur = snap; S.readonly = snap.readonly; S.running = snap.running; S.status = { mode: snap.mode, ready: snap.ready, provider: snap.provider, model: snap.model };
  clearTranscript(); hideDecision();
  renderItems(snap.items);
  if (!snap.items.length && !snap.live.length) transcript.append(welcome());
  for (const ev of snap.live) apply(ev);
  S.following = true; toBottom(true);
  history.replaceState(null, '', '#s=' + id);
  document.title = (snap.name && snap.name !== 'New session' ? snap.name + ' · ' : '') + 'Eirene';
  showWorkspace(snap.workspace); resetFiles();
  chrome(); footer(); renderSessions(); loadCommands();
  if (!snap.readonly) { subscribe(id, snap.cursor); refreshStatus(); }
  else setConn('ok', 'read-only');
  if (!S.readonly) $('#input').focus({ preventScroll: true });
}

async function newSession() {
  if (S.cur && !S.running && !transcript.querySelector('.user, .shellrow') && !S.readonly) { $('#input').focus(); return; }
  const mine = ++S.opening;
  stopStream();
  try {
    const snap = await api('sessions', { method: 'POST', body: {} });
    if (mine !== S.opening) return;
    S.cur = snap; S.readonly = false; S.running = false; S.status = { mode: snap.mode, ready: snap.ready, provider: snap.provider, model: snap.model };
    clearTranscript(); hideDecision(); transcript.append(welcome());
    history.replaceState(null, '', '#s=' + snap.id);
    document.title = 'Eirene';
    showWorkspace(snap.workspace); resetFiles();
    chrome(); footer(); renderSessions(); subscribe(snap.id, snap.cursor); refreshStatus(); loadCommands();
    $('#input').focus({ preventScroll: true });
  } catch (error) { if (error.status === 401) gate(); else toast(error.message, true); }
}

async function refreshStatus() {
  if (!S.cur || S.readonly) return;
  try { S.status = await api(`sessions/${S.cur.id}/status`, { method: 'POST', body: {} }); footer(); chrome(); } catch { /* the footer just stays as it was */ }
}

// ---------------------------------------------------------------------------------------------
// event stream
// ---------------------------------------------------------------------------------------------

function stopStream() { S.streamId++; if (S.abort) S.abort.abort(); S.abort = null; }

function subscribe(id, cursor) {
  const mine = ++S.streamId;
  const control = new AbortController();
  S.abort = control;
  (async () => {
    let after = cursor, wait = 500;
    while (!control.signal.aborted && S.streamId === mine) {
      try {
        const res = await fetch(`api/sessions/${id}/events?after=${after}`, { headers: { 'X-Eirene-Token': S.token }, signal: control.signal });
        if (!res.ok) {
          if ([401, 403, 404, 409].includes(res.status)) { S.connState = 'off'; setConn('off', res.status === 401 ? 'key expired' : 'offline'); if (res.status === 401) gate(); return; }
          throw new Error(String(res.status));
        }
        S.connState = 'ok'; setConn(S.running ? 'work' : 'ok'); wait = 500;
        const reader = res.body.getReader(), decoder = new TextDecoder();
        let buffer = '';
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          buffer += decoder.decode(value, { stream: true });
          let cut;
          while ((cut = buffer.indexOf('\n\n')) >= 0) {
            const frame = buffer.slice(0, cut); buffer = buffer.slice(cut + 2);
            let number = null, data = null;
            for (const line of frame.split('\n')) {
              if (line.startsWith('id:')) number = Number(line.slice(3));
              else if (line.startsWith('data:')) data = line.slice(5).trim();
            }
            if (data == null) continue;
            if (number != null) after = number + 1;
            if (S.streamId !== mine) return;
            try { apply(JSON.parse(data)); } catch (error) { console.error(error); }
          }
        }
      } catch (error) { if (control.signal.aborted) return; }
      if (control.signal.aborted || S.streamId !== mine) return;
      S.connState = 'warn'; setConn('warn', 'reconnecting');
      await sleep(wait); wait = Math.min(wait * 1.7, 5000);
    }
  })();
}

// ---------------------------------------------------------------------------------------------
// composer
// ---------------------------------------------------------------------------------------------

const input = $('#input');

function composerDir() {
  const dir = input.value.trim() ? textDir(input.value) : 'ltr';
  if (input.dir !== dir) { input.dir = dir; $('#composer').dir = dir; $('#marker').textContent = dir === 'rtl' ? '❮' : '❯'; }
  return dir;
}
function autosize() { composerDir(); input.style.height = 'auto'; input.style.height = Math.min(input.scrollHeight, 200) + 'px'; queueCaret(); }
function setInput(text) { input.value = text; autosize(); closeMenu(); }

// The caret is a block, drawn where the real one is. The browser's own thin caret is switched off in
// the stylesheet, so there is one cursor, and it is the fat one.
const fieldBox = $('.field'), caretBox = $('#caret');
const mirror = el('div', { 'aria-hidden': 'true' });
mirror.style.cssText = 'position:absolute;visibility:hidden;pointer-events:none;top:0;left:-9999px;white-space:pre-wrap;overflow-wrap:break-word;word-break:break-word;padding:0;border:0;';
document.body.append(mirror);
let caretQueued = false, typingTimer = 0;
function queueCaret() { if (caretQueued) return; caretQueued = true; requestAnimationFrame(() => { caretQueued = false; placeCaret(); }); }
function placeCaret() {
  const focused = document.activeElement === input && !input.disabled;
  fieldBox.classList.toggle('focus', focused);
  if (!focused) return;
  if (input.selectionStart !== input.selectionEnd) { caretBox.style.visibility = 'hidden'; return; }
  caretBox.style.visibility = '';
  const style = getComputedStyle(input);
  const rtl = composerDir() === 'rtl';
  mirror.style.direction = rtl ? 'rtl' : 'ltr';
  mirror.style.width = input.clientWidth + 'px';
  // Copied property by property: the `font` shorthand reads back empty in some browsers, and the
  // mirror would then be measured in the page font instead of the input's.
  for (const name of ['fontFamily', 'fontSize', 'fontWeight', 'fontStyle', 'fontStretch', 'fontVariantLigatures', 'fontKerning',
                      'letterSpacing', 'wordSpacing', 'lineHeight', 'tabSize', 'textTransform', 'textIndent']) mirror.style[name] = style[name];
  const at = input.selectionStart;
  mirror.textContent = input.value.slice(0, at);
  const next = input.value.slice(at, at + 1);
  const marker = el('span', { text: next && next !== '\n' ? next : '\u200b' });
  mirror.append(marker);
  const width = marker.getBoundingClientRect().width;
  caretBox.style.width = width > 2 ? width + 'px' : '';
  const shift = rtl && width <= 2 ? caretBox.offsetWidth : 0;       // at the end of right-to-left text the block sits left of the point
  caretBox.style.transform = `translate(${marker.offsetLeft - shift}px, ${marker.offsetTop - input.scrollTop}px)`;
}
for (const type of ['keyup', 'keydown', 'click', 'mouseup', 'focus', 'blur', 'scroll']) input.addEventListener(type, queueCaret);
document.addEventListener('selectionchange', () => { if (document.activeElement === input) queueCaret(); });
window.addEventListener('resize', queueCaret);
if (document.fonts) document.fonts.addEventListener('loadingdone', queueCaret);   // widths change when a font arrives
input.addEventListener('input', () => {
  fieldBox.classList.add('typing'); clearTimeout(typingTimer);
  typingTimer = setTimeout(() => fieldBox.classList.remove('typing'), 700);
});

function setShell(on) {
  if (S.shell === on) return;
  S.shell = on; closeMenu(); chrome();
}

// The commands are the terminal's own, fetched from the server so the two lists never differ.
async function loadCommands() {
  if (!S.cur || S.readonly) return;
  try { S.commands = (await api('commands?session=' + S.cur.id)).commands; } catch { /* the menu stays as it was */ }
}

function closeMenu() { S.menu = null; const m = $('#menu'); m.hidden = true; m.replaceChildren(); }

function openMenu(kind, entries, query) {
  const menu = $('#menu');
  S.menu = { kind, entries, at: 0, query };
  menu.replaceChildren();
  if (!entries.length) { menu.append(el('div', { class: 'empty', text: kind === 'file' ? 'no matching files' : 'no such command' })); menu.hidden = false; return; }
  entries.forEach((entry, index) => {
    let label;
    if (kind === 'file') {
      label = el('span', { class: 'nm' });
      const at = query ? entry.toLowerCase().indexOf(query.toLowerCase()) : -1;
      if (at >= 0) label.append(entry.slice(0, at), el('em', { text: entry.slice(at, at + query.length) }), entry.slice(at + query.length));
      else label.textContent = entry;
    } else {
      label = el('span', { class: 'nm' }, '/' + entry.name, entry.terminal ? el('span', { class: 'tag', text: 'terminal', title: entry.reason }) : null);
    }
    const row = el('button', { class: 'opt' + (kind === 'file' ? ' file' : '') + (entry.terminal ? ' off' : '') + (index === 0 ? ' sel' : ''), type: 'button', role: 'option' },
      label, kind === 'file' ? null : el('span', { class: 'ds', text: entry.summary }));
    row.addEventListener('mousedown', (e) => { e.preventDefault(); S.menu.at = index; acceptMenu(true); });
    menu.append(row);
  });
  menu.hidden = false;
}

function moveMenu(delta) {
  const rows = $$('#menu .opt');
  if (!rows.length) return;
  S.menu.at = (S.menu.at + delta + rows.length) % rows.length;
  rows.forEach((r, i) => r.classList.toggle('sel', i === S.menu.at));
  rows[S.menu.at].scrollIntoView({ block: 'nearest' });
}

function acceptMenu(run) {
  const menu = S.menu;
  if (!menu) return false;
  const entry = menu.entries[menu.at];
  if (!entry) { closeMenu(); return false; }
  if (menu.kind === 'slash') {
    // As in the terminal: a command that needs no argument runs, one that wants words waits for them.
    if (run && !entry.args && !entry.terminal) { setInput('/' + entry.name); sendNow(); return true; }
    setInput('/' + entry.name + (entry.args ? ' ' : '')); input.focus();
  } else {
    const caret = input.selectionStart;
    const before = input.value.slice(0, caret).replace(/@([^\s@]*)$/, '@' + entry + ' ');
    input.value = before + input.value.slice(caret);
    input.selectionStart = input.selectionEnd = before.length;
    autosize(); closeMenu(); input.focus();
  }
  return true;
}

const fileLookup = debounce(async (query) => {
  if (!S.cur) return;
  try {
    const data = await api(`files?q=${encodeURIComponent(query)}&root=${encodeURIComponent(S.cur.workspace || '')}`);
    const stillThere = /(^|\s)@([^\s@]*)$/.exec(input.value.slice(0, input.selectionStart));
    if (stillThere && stillThere[2] === query) openMenu('file', data.files, query);
  } catch { closeMenu(); }
}, 90);

function updateMenu() {
  const text = input.value;
  if (S.shell) { closeMenu(); return; }
  if (/^\/[^\s]*$/.test(text)) {
    const typed = text.slice(1).toLowerCase();
    // Terminal-only commands stay out of the menu; typed in full they still explain themselves.
    openMenu('slash', S.commands.filter((c) => !c.terminal && c.name.startsWith(typed)), '');
    return;
  }
  const at = /(^|\s)@([^\s@]*)$/.exec(text.slice(0, input.selectionStart));
  if (at) { fileLookup(at[2]); return; }
  closeMenu();
}

input.addEventListener('input', () => { autosize(); updateMenu(); });
input.addEventListener('click', updateMenu);
input.addEventListener('blur', () => setTimeout(closeMenu, 120));
input.addEventListener('paste', (event) => {
  const pasted = event.clipboardData && event.clipboardData.files;
  if (pasted && pasted.length) { event.preventDefault(); attachFiles(pasted); return; }
  const text = event.clipboardData && event.clipboardData.getData('text');
  if (!S.shell && !input.value && text && text.startsWith('!') && text.length > 1) { event.preventDefault(); setShell(true); setInput(text.slice(1)); }
});

input.addEventListener('keydown', (event) => {
  if (event.isComposing) return;
  const key = event.key;
  if (S.menu && !$('#menu').hidden) {
    if (key === 'ArrowDown') { event.preventDefault(); moveMenu(1); return; }
    if (key === 'ArrowUp') { event.preventDefault(); moveMenu(-1); return; }
    if (key === 'Tab' && !event.shiftKey) { event.preventDefault(); acceptMenu(false); return; }
    if (key === 'Enter' && !event.shiftKey && S.menu.entries.length) {
      // A command typed in full runs as typed; a partial one is completed or run from the menu.
      const typed = input.value.trim().toLowerCase();
      const complete = S.menu.kind === 'slash' && S.commands.some((c) => '/' + c.name === typed && !c.args);
      if (!complete) { event.preventDefault(); acceptMenu(true); return; }
    }
    if (key === 'Escape') { event.preventDefault(); closeMenu(); return; }
  }
  if (key === 'Tab' && event.shiftKey) { event.preventDefault(); cycleMode(); return; }
  if (key === '!' && !S.shell && !input.value) { event.preventDefault(); setShell(true); return; }
  if (key === 'Backspace' && S.shell && !input.value) { event.preventDefault(); setShell(false); return; }
  if (key === 'Escape') {
    if (S.shell) { event.preventDefault(); setShell(false); }
    else if (S.running) { event.preventDefault(); stopTurn(); }
    return;
  }
  if (key === 'c' && event.ctrlKey && !event.metaKey && S.running && input.selectionStart === input.selectionEnd) { event.preventDefault(); stopTurn(); return; }
  if (key === 'Enter' && !event.shiftKey && !event.altKey) { event.preventDefault(); sendNow(); return; }
  if (key === 'ArrowUp' && input.selectionStart === 0 && input.selectionEnd === 0 && S.history.length) { event.preventDefault(); recall(-1); return; }
  if (key === 'ArrowDown' && input.selectionStart === input.value.length && S.histAt < S.history.length) { event.preventDefault(); recall(1); return; }
});

function recall(delta) {
  const at = S.histAt + delta;
  if (at < 0 || at > S.history.length) return;
  if (S.histAt === S.history.length) S.draft = (S.shell ? '!' : '') + input.value;
  S.histAt = at;
  const text = at === S.history.length ? (S.draft || '') : S.history[at];
  const shell = text.startsWith('!');
  setShell(shell);
  setInput(shell ? text.slice(1) : text);
  input.selectionStart = input.selectionEnd = input.value.length;
}

$('#send').addEventListener('click', sendNow);
$('#stop').addEventListener('click', stopTurn);
$('#composer').addEventListener('click', (event) => { if (!event.target.closest('button')) input.focus(); });

async function sendNow() {
  const raw = input.value.trim();
  if (S.decision && S.decision.kind === 'choice') {
    if (raw) { setInput(''); S.decision.answer(raw); }
    return;
  }
  const files = S.files.filter((f) => f.id);
  if ((!raw && !files.length) || S.readonly || S.decision) return;
  if (S.files.some((f) => !f.id)) { toast('wait for the files to finish uploading', true); return; }
  if (files.length && (S.shell || raw.startsWith('/') || raw.startsWith('!'))) { toast('files go with a message, not a command', true); return; }
  if (!S.shell && raw.startsWith('/')) { if (await slash(raw)) return; }
  if (!S.cur) return;
  if (S.running && !raw.startsWith('/')) { toast('this session is still working: wait, or stop it', true); return; }
  const text = (S.shell ? '!' : '') + raw;
  S.history.push(text); S.histAt = S.history.length; S.draft = '';
  const wasShell = S.shell;
  setShell(false);
  setInput('');
  S.following = true;
  try {
    await api(`sessions/${S.cur.id}/send`, { method: 'POST', body: { text, mode: (S.status && S.status.mode) || '', files: files.map((f) => f.id) } });
    resetFiles();
  } catch (error) {
    setShell(wasShell); setInput(raw); toast(error.message, true);
    if (error.status === 401) gate();
  }
}

// ---- attachments -----------------------------------------------------------------------------

const MAX_FILES = 10;
function resetFiles() { S.files = []; trayRender(); }
function sizeText(n) { return n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(n < 10240 ? 1 : 0) + ' KB' : (n / 1048576).toFixed(1) + ' MB'; }

function trayRender() {
  const tray = $('#tray');
  tray.hidden = !S.files.length;
  tray.replaceChildren(...S.files.map((f) => el('span', { class: 'file' + (f.id ? '' : ' up'), title: f.name },
    el('span', { class: 'nm', text: f.name }), el('span', { class: 'sz', text: f.id ? sizeText(f.size) : 'uploading…' }),
    el('button', { class: 'x', type: 'button', 'aria-label': 'Remove ' + f.name, text: '×', onclick: () => dropFile(f) }))));
}

async function dropFile(f) {
  S.files = S.files.filter((x) => x !== f); trayRender(); input.focus();
  if (f.id && S.cur) { try { await api(`sessions/${S.cur.id}/attachments?id=${f.id}`, { method: 'DELETE' }); } catch { /* it is only unsent */ } }
}

async function attachFiles(list) {
  const picked = [...list].filter((f) => f && f.name !== undefined);
  if (!picked.length) return;
  if (!S.cur || S.readonly) { toast('open or start a session first', true); return; }
  const limit = (S.state && S.state.attachLimit) || 20000000;
  const session = S.cur.id;
  for (const file of picked) {
    if (S.files.length >= MAX_FILES) { toast(`attach up to ${MAX_FILES} files per message`, true); break; }
    if (file.size > limit) { toast(`${file.name} is over the ${sizeText(limit)} limit`, true); continue; }
    if (!file.size) { toast(`${file.name} is empty`, true); continue; }
    const entry = { name: file.name, size: file.size, id: '' };
    S.files.push(entry); trayRender();
    try {
      const res = await fetch(`api/sessions/${session}/attachments?name=${encodeURIComponent(file.name)}`,
        { method: 'POST', headers: { 'X-Eirene-Token': S.token, 'Content-Type': 'application/octet-stream' }, body: file });
      let data = null; try { data = await res.json(); } catch { /* no body */ }
      if (!res.ok) throw new Error((data && data.error) || res.statusText || 'upload failed');
      if (S.cur && S.cur.id !== session) continue;
      entry.id = data.id; entry.size = data.size;
    } catch (error) {
      S.files = S.files.filter((x) => x !== entry); toast(`${file.name}: ${error.message}`, true);
    }
    trayRender();
  }
  input.focus();
}

$('#attach').addEventListener('click', () => $('#picker').click());
$('#picker').addEventListener('change', (event) => { const list = [...event.target.files]; event.target.value = ''; attachFiles(list); });

let dragDepth = 0;
const hasFiles = (event) => event.dataTransfer && [...(event.dataTransfer.types || [])].includes('Files');
window.addEventListener('dragenter', (event) => { if (hasFiles(event)) { event.preventDefault(); dragDepth++; $('#drop').hidden = false; } });
window.addEventListener('dragover', (event) => { if (hasFiles(event)) { event.preventDefault(); event.dataTransfer.dropEffect = 'copy'; } });
window.addEventListener('dragleave', (event) => { if (hasFiles(event) && --dragDepth <= 0) { dragDepth = 0; $('#drop').hidden = true; } });
window.addEventListener('drop', (event) => {
  if (!hasFiles(event)) return;
  event.preventDefault(); dragDepth = 0; $('#drop').hidden = true;
  attachFiles(event.dataTransfer.files);
});

async function stopTurn() {
  if (!S.cur || !S.running) return;
  try { await api(`sessions/${S.cur.id}/stop`, { method: 'POST', body: {} }); } catch (error) { toast(error.message, true); }
}

// ---- modes -----------------------------------------------------------------------------------

const MODES = ['manual', 'accept', 'auto', 'plan'];
async function setMode(mode) {
  if (!S.cur || S.readonly) return;
  try {
    const data = await api(`sessions/${S.cur.id}/mode`, { method: 'POST', body: { mode } });
    S.status = data.status; footer(); chrome();
  } catch (error) { toast(error.message, true); }
}
function cycleMode() {
  const now = (S.status && S.status.mode) || 'manual';
  setMode(MODES[(MODES.indexOf(now) + 1) % MODES.length]);
}
$('#modeBtn').addEventListener('click', cycleMode);

// ---- slash commands --------------------------------------------------------------------------

async function slash(raw) {
  const [name, ...rest] = raw.split(/\s+/);
  const arg = rest.join(' ').trim();
  switch (name.toLowerCase()) {
    case '/help': case '/keybindings': setInput(''); helpDialog(); return true;
    case '/theme': setInput(''); themeDialog(); return true;
    case '/model': if (!arg) { setInput(''); modelDialog(); return true; } return false;
    case '/config': setInput(''); settingsDialog(); return true;
    default: return false;   // the same handler the terminal uses runs it
  }
}

// ---------------------------------------------------------------------------------------------
// approvals and questions
// ---------------------------------------------------------------------------------------------

function showDecision(ev) {
  hideDecision(true);
  const box = $('#decision');
  box.replaceChildren(); box.className = 'decision' + (ev.t === 'choice' ? ' question' : '');
  const send = async (value, tab) => {
    try { await api(`decisions/${S.cur.id}/${ev.id}`, { method: 'POST', body: { value, tab: tab || 0 } }); } catch (error) { toast(error.message, true); }
  };
  announce(ev.t === 'approval' ? `Approval needed: ${ev.verb || ''} ${ev.label || ''}. ${ev.reason || ''}` : `Question: ${ev.question || ''}`, true);
  if (ev.t === 'approval') {
    // A command is shown once, in its own block below; everything else names its target here.
    box.append(el('div', { class: 'hd' }, el('span', { class: 'tag', text: '⚠ allow?' }),
      el('span', { class: 'what' }, el('b', { text: ev.verb }), ev.shell ? '' : ' ' + (ev.label || ''))));
    if (ev.reason) box.append(el('div', { class: 'why', text: ev.reason }));
    if (ev.edit) {
      // The change is already drawn in the conversation above; the card only asks.
    } else if (ev.preview) {
      if (/^(---|@@)/m.test(ev.preview)) box.append(el('div', { class: 'body' }, diffBlock(ev.preview)));
      else box.append(el('pre', { class: 'cmd', text: ev.preview }));
    } else if (ev.shell && ev.label) box.append(el('pre', { class: 'cmd', text: ev.label }));
    const acts = el('div', { class: 'acts' },
      el('button', { class: 'go', type: 'button', onclick: () => send('yes') }, 'Allow', el('kbd', { text: 'y' })),
      ev.edit ? el('button', { type: 'button', onclick: () => send('always') }, 'Allow edits this session', el('kbd', { text: 'a' }))
        : el('button', { type: 'button', onclick: () => send('always') }, `Always allow ${ev.verb || 'this'}`, el('kbd', { text: 'a' })),
      el('button', { class: 'no', type: 'button', onclick: () => send('no') }, 'Deny', el('kbd', { text: 'n' })));
    box.append(acts);
    S.decision = { id: ev.id, answer: send, kind: 'approval' };
  } else if (ev.t === 'text') {
    box.append(el('div', { class: 'hd' }, el('span', { class: 'tag', text: '? ' + (ev.secret ? 'secret' : 'answer') }), el('span', { class: 'what', text: ev.question })));
    const field = el('input', { type: ev.secret ? 'password' : 'text', 'aria-label': ev.question, autocomplete: 'off', spellcheck: 'false', placeholder: ev.secret ? 'typed here, never shown or saved in the conversation' : '' });
    const go = () => send(field.value);
    field.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); go(); } else if (e.key === 'Escape') { e.preventDefault(); send(''); } });
    box.append(el('div', { class: 'ask' }, field, el('button', { class: 'btn-solid go', type: 'button', text: 'OK', onclick: go }),
      el('button', { class: 'btn-solid', type: 'button', text: 'Cancel', onclick: () => send('') })));
    S.decision = { id: ev.id, answer: send, kind: 'text', field };
    setTimeout(() => field.focus(), 30);
  } else if (ev.items || ev.tabs) {
    const tabs = ev.tabs || [{ label: '', items: ev.items, header: '' }];
    let tab = Math.min(Math.max(ev.tab || 0, 0), tabs.length - 1), at = 0, filter = '';
    box.append(el('div', { class: 'hd' }, el('span', { class: 'tag', text: '? choose' }), el('span', { class: 'what', text: ev.question })));
    const tabBar = el('div', { class: 'tabs' });
    const header = el('div', { class: 'hdr' });
    const search = el('input', { class: 'filter', type: 'search', placeholder: 'Type to filter', 'aria-label': 'Filter', autocomplete: 'off' });
    search.hidden = tabs.every((t) => t.items.length < 9);
    const list = el('div', { class: 'items', role: 'listbox' });
    const visible = () => tabs[tab].items.filter((item) => !filter || (item.label + ' ' + item.value + ' ' + item.hint).toLowerCase().includes(filter.toLowerCase()));
    const draw = () => {
      tabBar.replaceChildren(...tabs.map((t, i) => el('button', { type: 'button', class: i === tab ? 'on' : '', text: t.label, onclick: () => { tab = i; at = 0; draw(); } })));
      tabBar.hidden = tabs.length < 2;
      header.textContent = tabs[tab].header || ''; header.hidden = !tabs[tab].header;
      const rows = visible();
      at = Math.min(at, Math.max(rows.length - 1, 0));
      list.replaceChildren(...rows.map((item, i) => {
        const chosen = ev.selected && item.value === ev.selected;
        const row = el('button', { type: 'button', class: 'opt' + (i === at ? ' sel' : ''), role: 'option' },
          el('span', { class: 'nm' }, chosen ? el('span', { class: 'ck', text: '✓ ' }) : null, item.label), el('span', { class: 'ds', text: item.hint }));
        row.addEventListener('click', () => send(item.value, tab));
        return row;
      }));
      if (!rows.length) list.append(el('div', { class: 'note', text: 'Nothing matches.' }));
      list.children[at]?.scrollIntoView({ block: 'nearest' });
    };
    search.addEventListener('input', () => { filter = search.value; at = 0; draw(); });
    const onKey = (e) => {
      const rows = visible();
      if (e.key === 'ArrowDown') { e.preventDefault(); at = Math.min(at + 1, rows.length - 1); draw(); }
      else if (e.key === 'ArrowUp') { e.preventDefault(); at = Math.max(at - 1, 0); draw(); }
      else if (e.key === 'Enter') { e.preventDefault(); if (rows[at]) send(rows[at].value, tab); }
      else if (e.key === 'Escape') { e.preventDefault(); send('', tab); }
      else if (e.key === 'Tab' && tabs.length > 1) { e.preventDefault(); tab = (tab + (e.shiftKey ? tabs.length - 1 : 1)) % tabs.length; at = 0; draw(); }
    };
    search.addEventListener('keydown', onKey);
    box.tabIndex = -1; box.addEventListener('keydown', (e) => { if (e.target === box) onKey(e); });
    box.append(tabBar, header, search, list);
    if (ev.footer) box.append(el('div', { class: 'dfoot', text: ev.footer }));
    box.append(el('div', { class: 'acts' }, el('button', { class: 'cancel', type: 'button', text: 'Cancel', onclick: () => send('', tab) })));
    draw();
    S.decision = { id: ev.id, answer: send, kind: 'pick', field: search };
    setTimeout(() => (search.hidden ? box : search).focus({ preventScroll: true }), 30);
  } else {
    box.append(el('div', { class: 'hd' }, el('span', { class: 'tag', text: '? question' }), el('span', { class: 'what', text: ev.question })));
    const acts = el('div', { class: 'acts' }, (ev.options || []).map((option) => el('button', { type: 'button', text: option, onclick: () => send(option) })));
    box.append(acts);
    S.decision = { id: ev.id, answer: send, kind: 'choice' };
    setTimeout(() => input.focus({ preventScroll: true }), 30);
  }
  box.hidden = false; chrome(); toBottom(true);
  document.title = '● waiting · Eirene';
}

function hideDecision(keepTitle) {
  S.decision = null;
  const box = $('#decision'); box.hidden = true; box.replaceChildren();
  if (!keepTitle) document.title = (S.cur && S.cur.name && S.cur.name !== 'New session' ? S.cur.name + ' · ' : '') + 'Eirene';
  chrome();
}

document.addEventListener('keydown', (event) => {
  const d = S.decision;
  if (!d) return;
  if (d.kind !== 'approval') {
    if (event.key === 'Escape' && (d.kind === 'choice' || !(event.target.closest && event.target.closest('input')))) { event.preventDefault(); d.answer(''); }
    return;
  }
  if (event.target.closest && event.target.closest('input, textarea')) return;
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  const k = event.key.toLowerCase();
  if (k === 'y' || k === 'enter') { event.preventDefault(); d.answer('yes'); }
  else if (k === 'a') { event.preventDefault(); d.answer('always'); }
  else if (k === 'n' || k === 'escape') { event.preventDefault(); d.answer('no'); }
});

// Typing anywhere on the page goes to the message box, as in a terminal: after a click on the
// transcript or the background, the next key lands in the input instead of nowhere.
document.addEventListener('keydown', (event) => {
  if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey || event.isComposing) return;
  if (event.key.length !== 1 || S.readonly || input.disabled || document.activeElement === input) return;
  if (!$('#modal').hidden) return;
  const target = event.target;
  if (target && target.closest && target.closest('input, textarea, select, button, a, summary, [contenteditable], [role="option"], [role="listbox"]')) return;
  input.focus({ preventScroll: true });
});

// ---------------------------------------------------------------------------------------------
// dialogs
// ---------------------------------------------------------------------------------------------

function openModal(build) {
  const modal = $('#modal'), sheet = $('#sheet');
  sheet.replaceChildren();
  build(sheet);
  modal.hidden = false;
  const first = $('input, button.row, .swatch', sheet);
  if (first) setTimeout(() => first.focus(), 20);
}
function closeModal() { $('#modal').hidden = true; $('#sheet').replaceChildren(); if (!S.readonly && !S.decision) input.focus({ preventScroll: true }); }
$('#modal').addEventListener('mousedown', (event) => { if (event.target.id === 'modal') closeModal(); });

function renameDialog(row) {
  if (!row) return;
  openModal((sheet) => {
    const field = el('input', { type: 'text', value: row.name === 'New session' ? '' : row.name, 'aria-label': 'Session name', maxlength: '80' });
    const save = async () => {
      const name = field.value.trim(); if (!name) return;
      try { const r = await api(`sessions/${row.id}/rename`, { method: 'POST', body: { name } }); if (S.cur && S.cur.id === row.id) { S.cur.name = r.name; document.title = r.name + ' · Eirene'; } closeModal(); loadSessions(); }
      catch (error) { toast(error.message, true); }
    };
    field.addEventListener('keydown', (e) => { if (e.key === 'Enter') save(); });
    sheet.append(el('h2', { text: 'Rename session' }), el('div', { class: 'sb' }, field),
      el('div', { class: 'ft' }, el('button', { class: 'btn-solid', type: 'button', text: 'Cancel', onclick: closeModal }), el('button', { class: 'btn-solid go', type: 'button', text: 'Save', onclick: save })));
    setTimeout(() => { field.focus(); field.select(); }, 30);
  });
}

function deleteDialog(row) {
  if (!row) return;
  openModal((sheet) => {
    sheet.append(el('h2', { text: 'Delete session?' }),
      el('div', { class: 'msg', text: `“${row.name}” and its history will be removed from this computer. This cannot be undone.` }),
      el('div', { class: 'ft' }, el('button', { class: 'btn-solid', type: 'button', text: 'Cancel', onclick: closeModal }),
        el('button', { class: 'btn-solid danger', type: 'button', text: 'Delete', onclick: async () => {
          try {
            await api('sessions/' + row.id, { method: 'DELETE' }); closeModal();
            if (S.cur && S.cur.id === row.id) { S.cur = null; await newSession(); } loadSessions(); toast('deleted');
          } catch (error) { toast(error.message, true); }
        } })));
  });
}

async function chooseTheme(theme) {
  const before = S.theme;
  S.theme = theme; applyTheme(theme);
  try { await api('settings', { method: 'POST', body: { theme: theme.key } }); }
  catch (error) { S.theme = before; applyTheme(before); toast(error.message, true); }
}

function themeDialog() {
  openModal((sheet) => {
    const grid = el('div', { class: 'swatches' }, S.themes.map((t) => {
      const node = el('button', { class: 'swatch' + (S.theme && S.theme.key === t.key ? ' on' : ''), type: 'button' },
        el('div', { class: 'chips' }, [t.bg, t.panel, t.accent, t.ok, t.err].map((c) => { const i = el('i'); i.style.background = c; return i; })),
        el('div', { class: 'nm', text: t.label }));
      node.addEventListener('click', () => { chooseTheme(t); $$('.swatch', grid).forEach((n) => n.classList.remove('on')); node.classList.add('on'); });
      return node;
    }));
    sheet.append(el('h2', { text: 'Theme' }), el('div', { class: 'msg', text: 'This is the theme in your Eirene config file, so the terminal uses it too.' }), el('div', { class: 'bd' }, grid),
      el('div', { class: 'ft' }, el('button', { class: 'btn-solid', type: 'button', text: 'Done', onclick: closeModal })));
  });
}

function helpDialog() {
  const groups = [
    ['Writing', [['enter', 'send'], ['shift+enter', 'new line'], ['↑ ↓', 'earlier messages'], ['/', 'commands, same as the terminal'], ['@', 'a file in this folder'], ['!', 'run a shell command yourself']]],
    ['Running', [['shift+tab', 'change mode'], ['ctrl+c · esc', 'stop the running turn']]],
    ['Navigation', [['ctrl+k', 'new session'], ['ctrl+b', 'show or hide sessions'], ['ctrl+t', 'themes']]],
  ];
  openModal((sheet) => {
    const grid = (rows) => el('div', { class: 'helpgrid' }, rows.flatMap(([k, d]) => [el('span', { class: 'k', text: k }), el('span', { class: 'd', text: d })]));
    const commands = S.commands.map((c) => [`/${c.name}`, c.summary + (c.terminal ? ` (terminal only: ${c.reason})` : '')]);
    sheet.append(el('h2', { text: 'Help' }),
      el('div', { class: 'bd' },
        ...groups.flatMap(([name, rows]) => [el('div', { class: 'setgrp', text: name }), grid(rows)]),
        el('div', { class: 'setgrp', text: 'Commands' }), grid(commands)),
      el('div', { class: 'ft' }, el('button', { class: 'btn-solid', type: 'button', text: 'Close', onclick: closeModal })));
  });
}

async function modelDialog() {
  if (!S.cur || S.readonly) return;
  const providers = (S.state && S.state.providers) || [];
  if (!providers.length) { toast('no providers are connected; run /connect in the terminal', true); return; }
  let current = (S.status && S.status.provider) || providers[0].key;
  openModal((sheet) => {
    const filter = el('input', { type: 'search', placeholder: 'Filter models', 'aria-label': 'Filter models', autocomplete: 'off' });
    const body = el('div', { class: 'bd' });
    const render = async () => {
      body.replaceChildren(el('div', { class: 'msg', text: 'Loading models…' }));
      let names = S.models[current];
      if (!names) { try { names = (await api('models?provider=' + encodeURIComponent(current))).models; S.models[current] = names; } catch (error) { body.replaceChildren(el('div', { class: 'msg', text: error.message })); return; } }
      const q = filter.value.trim().toLowerCase();
      body.replaceChildren();
      const shown = names.filter((n) => !q || n.toLowerCase().includes(q));
      if (!shown.length) body.append(el('div', { class: 'msg', text: 'No models match.' }));
      for (const name of shown) {
        const active = (S.status && S.status.model) === name && (S.status.provider === current);
        body.append(el('button', { class: 'row' + (active ? ' sel' : ''), type: 'button', onclick: async () => {
          try { const r = await api(`sessions/${S.cur.id}/model`, { method: 'POST', body: { provider: current, model: name } }); S.status = r.status; footer(); chrome(); closeModal(); toast(`using ${name}`); loadCommands(); }
          catch (error) { toast(error.message, true); }
        } }, el('span', { class: 'ck', text: active ? '✓' : '' }), el('span', { class: 'nm', text: name })));
      }
    };
    const tabs = el('div', { class: 'scope' }, providers.map((p) => {
      const b = el('button', { type: 'button', class: p.key === current ? 'on' : '', text: p.label.replace(/ \(.*/, '') });
      b.addEventListener('click', () => { current = p.key; $$('button', tabs).forEach((x) => x.classList.remove('on')); b.classList.add('on'); render(); });
      return b;
    }));
    tabs.style.gridTemplateColumns = `repeat(${Math.min(providers.length, 3)}, 1fr)`;
    filter.addEventListener('input', render);
    sheet.append(el('h2', { text: 'Model' }), el('div', { class: 'sb' }, tabs), el('div', { class: 'sb' }, filter), body,
      el('div', { class: 'ft' }, el('button', { class: 'btn-solid', type: 'button', text: 'Close', onclick: closeModal })));
    render();
  });
}

// ---- export -----------------------------------------------------------------------------------

async function downloadExport(id, format) {
  if (!id) return;
  try {
    const res = await fetch(`api/sessions/${id}/export?format=${format}`, { headers: { 'X-Eirene-Token': S.token } });
    if (!res.ok) {
      let message = 'nothing to export yet';
      try { message = (await res.json()).error || message; } catch { /* no body */ }
      toast(message, true); return;
    }
    const blob = await res.blob();
    const named = /filename="([^"]+)"/.exec(res.headers.get('Content-Disposition') || '');
    const link = el('a', { href: URL.createObjectURL(blob), download: named ? named[1] : `eirene-chat.${format === 'json' ? 'json' : 'md'}` });
    document.body.append(link); link.click(); link.remove();
    setTimeout(() => URL.revokeObjectURL(link.href), 4000);
    toast(`exported ${named ? named[1] : 'the chat'}`);
  } catch (error) { toast(error.message, true); }
}

$('#exportBtn').addEventListener('click', (event) => {
  if (!S.cur) return;
  closePops();
  const rect = event.currentTarget.getBoundingClientRect();
  const pop = el('div', { class: 'pop', role: 'menu' },
    el('button', { type: 'button', text: 'Export as Markdown', onclick: () => { closePops(); downloadExport(S.cur.id, 'markdown'); } }),
    el('button', { type: 'button', text: 'Export as JSON', onclick: () => { closePops(); downloadExport(S.cur.id, 'json'); } }));
  pop.style.top = rect.bottom + 6 + 'px';
  pop.style.left = Math.max(8, Math.min(rect.right - 190, window.innerWidth - 200)) + 'px';
  document.body.append(pop);
  event.stopPropagation();
  setTimeout(() => document.addEventListener('click', closePops, { once: true }), 0);
});

// ---- settings ---------------------------------------------------------------------------------

function setPref(name, on) {
  S.prefs[name] = on;
  store('eirene.' + name, on ? 'on' : 'off');
  document.body.classList.toggle('no-thinking', !S.prefs.thinking);
}

async function settingsDialog() {
  let data;
  try { data = await api('settings'); } catch (error) { toast(error.message, true); return; }
  openModal((sheet) => {
    const mark = el('span', { class: 'saved', text: 'saved' });
    const save = async (key, value, revert) => {
      try {
        await api('settings', { method: 'POST', body: { [key]: value } });
        mark.classList.add('on'); setTimeout(() => mark.classList.remove('on'), 1400);
        if (key === 'mode') refreshStatus();
        if (key === 'fast_mode' || key === 'auto_compact' || key === 'context_warning') refreshStatus();
      } catch (error) { toast(error.message, true); if (revert) revert(); }
    };
    const body = el('div', { class: 'bd' });
    let group = '';
    const row = (label, help, control) => el('div', { class: 'setrow' }, el('div', { class: 'lb' }, el('b', { text: label }), help ? el('span', { text: help }) : null), control);
    const toggle = (on, change) => {
      const button = el('button', { class: 'switch', type: 'button', role: 'switch', 'aria-checked': String(!!on) });
      button.addEventListener('click', () => { const next = button.getAttribute('aria-checked') !== 'true'; button.setAttribute('aria-checked', String(next)); change(next, () => button.setAttribute('aria-checked', String(!next))); });
      return button;
    };
    const fastOk = /^(anthropic|openai|chatgpt)/.test((S.status && S.status.provider) || '');
    for (const item of data.settings) {
      if (item.key === 'fast_mode' && !fastOk) continue;
      if (item.group !== group) { group = item.group; body.append(el('div', { class: 'setgrp', text: group })); }
      let control;
      if (item.kind === 'bool') control = toggle(item.value, (v, revert) => save(item.key, v, revert));
      else if (item.kind === 'int') {
        control = el('input', { type: 'number', value: String(item.value), min: String(item.min), max: String(item.max), step: '1', 'aria-label': item.label });
        let last = String(item.value);
        control.addEventListener('change', () => { const v = control.value; save(item.key, Number(v), () => { control.value = last; }); last = v; });
      } else if (item.kind === 'choice') {
        control = el('select', { 'aria-label': item.label }, item.choices.map(([value, text]) => el('option', { value, text, selected: value === item.value })));
        let last = item.value;
        control.addEventListener('change', () => { const v = control.value; save(item.key, v, () => { control.value = last; }); last = v; });
      } else if (item.kind === 'theme') {
        control = el('select', { 'aria-label': 'Theme' }, S.themes.map((t) => el('option', { value: t.key, text: t.label, selected: t.key === (S.theme && S.theme.key) })));
        control.addEventListener('change', () => { const t = S.themes.find((x) => x.key === control.value); if (t) { chooseTheme(t); mark.classList.add('on'); setTimeout(() => mark.classList.remove('on'), 1400); } });
      }
      body.append(row(item.label, item.help, control));
    }
    body.append(el('div', { class: 'setgrp', text: 'This page only' }),
      row('Show the model’s thinking', 'The “thinking…” lines while it works.', toggle(S.prefs.thinking, (v) => setPref('thinking', v))),
      row('Open tool output by default', 'Show what each command and read returned, not just a summary.', toggle(S.prefs.expand, (v) => setPref('expand', v))));
    sheet.append(el('h2', {}, 'Settings', mark), body, el('div', { class: 'ft' }, el('button', { class: 'btn-solid', type: 'button', text: 'Close', onclick: closeModal })));
  });
}
$('#settingsBtn').addEventListener('click', settingsDialog);

// ---------------------------------------------------------------------------------------------
// drawer, shortcuts, gate
// ---------------------------------------------------------------------------------------------

function openDrawer() { $('#app').classList.add('drawer'); $('#scrim').hidden = false; }
function closeDrawer() { $('#app').classList.remove('drawer'); $('#scrim').hidden = true; }
function toggleSide() {
  const app = $('#app');
  if (window.innerWidth <= 820) { (app.classList.contains('drawer') ? closeDrawer : openDrawer)(); return; }
  const closed = app.classList.toggle('collapsed');
  $('#menuBtn').setAttribute('aria-expanded', String(!closed));
  queueCaret();
}
// The sessions panel always starts closed; the button opens it for this visit.
if (window.innerWidth > 820) $('#app').classList.add('collapsed');
$('#menuBtn').setAttribute('aria-expanded', String(!$('#app').classList.contains('collapsed')));
$('#menuBtn').addEventListener('click', toggleSide);
$('#menuBtn').addEventListener('mousedown', (event) => event.preventDefault());
$('#modeBtn').addEventListener('mousedown', (event) => event.preventDefault());
$('#scrim').addEventListener('click', closeDrawer);
$('#newBtn').addEventListener('click', () => { closeDrawer(); newSession(); });
$('#fModel').addEventListener('click', modelDialog);
$('#fTheme').addEventListener('click', themeDialog);
$('#fHelp').addEventListener('click', helpDialog);

$('#search').addEventListener('input', (event) => { S.query = event.target.value; loadSessions(); });
$$('.scope button').forEach((button) => button.addEventListener('click', () => {
  S.scope = button.dataset.scope;
  $$('.scope button', $('.side-head')).forEach((b) => b.classList.toggle('on', b === button));
  loadSessions();
}));

document.addEventListener('keydown', (event) => {
  const mod = event.ctrlKey || event.metaKey;
  if (event.key === 'Escape') {
    if (!$('#modal').hidden) { closeModal(); return; }
    if ($('#app').classList.contains('drawer')) { closeDrawer(); return; }
    closePops();
    return;
  }
  if (mod && event.key.toLowerCase() === 'k') { event.preventDefault(); newSession(); }
  else if (mod && event.key.toLowerCase() === 'b') { event.preventDefault(); toggleSide(); }
  else if (mod && event.key.toLowerCase() === 't') { event.preventDefault(); themeDialog(); }
  else if (event.shiftKey && event.key === 'Tab' && document.activeElement !== input && $('#modal').hidden) { event.preventDefault(); cycleMode(); }
  else if (event.ctrlKey && event.key === 'c' && S.running && !String(getSelection())) { event.preventDefault(); stopTurn(); }
  else if (!mod && !event.altKey && event.key.length === 1 && document.activeElement === document.body && !input.disabled && $('#modal').hidden && !S.decision) { input.focus(); }
});

document.addEventListener('visibilitychange', () => { if (!document.hidden) { loadSessions(); refreshStatus(); } });
// Crossing the breakpoint resets the sessions panel: closed on a wide page, a hidden drawer on a narrow one.
let wasWide = window.innerWidth > 820;
window.addEventListener('resize', () => {
  const wide = window.innerWidth > 820;
  if (wide === wasWide) return;
  wasWide = wide;
  closeDrawer();
  if (wide) { $('#app').classList.add('collapsed'); $('#menuBtn').setAttribute('aria-expanded', 'false'); }
  queueCaret();
});

function gate() {
  stopStream();
  setConn('off', 'locked');
  clearTranscript();
  transcript.append(el('div', { class: 'welcome' }, el('img', { class: 'face', src: 'eirene.png', alt: 'Eirene', width: '104', height: '104' }),
    el('div', { class: 'where', text: 'This page needs the private link Eirene prints when you run /webui in the terminal.' })));
  input.disabled = true; $('#send').disabled = true;
}

// ---------------------------------------------------------------------------------------------
// start
// ---------------------------------------------------------------------------------------------

async function start() {
  const hash = new URLSearchParams(location.hash.replace(/^#/, ''));
  S.token = hash.get('t') || store('eirene.key') || '';
  if (hash.get('t')) { store('eirene.key', S.token); }
  const wanted = hash.get('s') || '';
  history.replaceState(null, '', wanted ? '#s=' + wanted : location.pathname);
  if (!S.token) { gate(); return; }
  try {
    const [state, themes] = await Promise.all([api('state'), api('themes')]);
    S.state = state; S.themes = themes;
    document.documentElement.toggleAttribute('data-calm', !!state.calm);
    S.theme = themes.find((t) => t.key === state.theme) || themes.find((t) => t.key === 'default') || themes[0];
    document.body.classList.toggle('no-thinking', !S.prefs.thinking);
    applyTheme(S.theme);
    showWorkspace(state.workspace);
  } catch (error) { gate(); if (error.status !== 401) toast(error.message, true); return; }
  setConn('ok');
  try { S.sessions = (await api(`sessions?scope=${S.scope}`)).sessions; } catch { /* the list fills in later */ }
  renderSessions();
  const mine = ((S.state && S.state.terminal) || [])[0];
  if (wanted) await openSession(wanted).catch(() => newSession());
  else if (mine) await openSession(mine).catch(() => newSession());
  else await newSession();
}

// a reply that finished while this tab was hidden may have changed the list
setInterval(() => { if (!document.hidden && S.token && S.state) loadSessions(); }, 15000);
start();
})();
