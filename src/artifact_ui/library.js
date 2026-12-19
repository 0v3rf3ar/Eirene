const search = document.querySelector('#search');
const empty = document.querySelector('#empty');
const dialog = document.querySelector('dialog');
const status = dialog.querySelector('[role=status]');
const confirm = dialog.querySelector('[value=remove]');
const cancel = dialog.querySelector('[value=cancel]');
let selected;
const workspace = document.querySelector('#workspace');
const clearFilters = document.querySelector('#clear');
const workspaceOf = card => card.querySelector('.workspace').textContent;
function updateWorkspaces() {
  const previous = workspace.value;
  const paths = new Set([...document.querySelectorAll('.card')].map(workspaceOf).filter(Boolean));
  workspace.length = 1;
  for (const path of [...paths].sort()) workspace.add(new Option(path, path));
  if (paths.has(previous)) workspace.value = previous;
  workspace.hidden = paths.size < 2;
}
updateWorkspaces();
workspace.addEventListener('change', filter);
clearFilters.addEventListener('click', () => {
  search.value = workspace.value = '';
  filter();
  search.focus();
});
document.addEventListener('keydown', event => {
  if (event.key !== '/' || event.ctrlKey || event.metaKey || event.altKey ||
      dialog.open || event.target === search) return;
  event.preventDefault();
  search.focus();
});
function filter() {
  const term = search.value.trim().toLowerCase();
  const cards = document.querySelectorAll('.card');
  let count = 0;
  for (const card of cards) {
    card.hidden = (workspace.value && workspaceOf(card) !== workspace.value) ||
      !card.textContent.toLowerCase().includes(term);
    if (!card.hidden) count++;
  }
  const filtered = term || workspace.value;
  document.querySelector('#count').textContent = (filtered ? count + ' of ' : '') +
    cards.length + (cards.length === 1 ? ' artifact' : ' artifacts');
  empty.hidden = count > 0;
  clearFilters.hidden = !filtered;
  empty.querySelector('p').textContent = filtered ? 'No matching artifacts.' :
    'Your library is empty. Ask eirene to create your first artifact.';
}
search.addEventListener('input', filter);
const grid = document.querySelector('.grid');
const sizes = document.querySelectorAll('[data-size]');
function setSize(size) {
  grid.classList.toggle('compact', size === 'compact');
  for (const button of sizes) button.setAttribute('aria-pressed', String(button.dataset.size === size));
}
for (const button of sizes) button.addEventListener('click', () => {
  setSize(button.dataset.size);
  try { localStorage.setItem('eirene-card-size', button.dataset.size); } catch {}
});
try { if (localStorage.getItem('eirene-card-size') === 'compact') setSize('compact'); } catch {}
const order = document.querySelector('#order');
order.addEventListener('change', () => {
  const cards = [...grid.children];
  const key = card => order.value === 'name'
    ? card.querySelector('h2').textContent
    : Number(card.querySelector('time').dataset.ms);
  const items = cards.map(card => ({card, value: key(card)}));
  items.sort((a, b) => order.value === 'name'
    ? a.value.localeCompare(b.value, undefined, {numeric:true, sensitivity:'base'})
    : (a.value - b.value) * (order.value === 'recent' ? -1 : 1));
  grid.append(...items.map(item => item.card));
});
grid.addEventListener('click', event => {
  const button = event.target.closest('button[data-remove]');
  if (!button) return;
  selected = button.closest('.card');
  status.textContent = '';
  dialog.querySelector('strong').textContent = selected.querySelector('h2').textContent;
  dialog.showModal();
});
dialog.addEventListener('cancel', event => { if (confirm.disabled) event.preventDefault(); });
dialog.addEventListener('submit', async event => {
  if (event.submitter !== confirm) return;
  event.preventDefault();
  confirm.disabled = cancel.disabled = true;
  status.textContent = '';
  try {
    const response = await fetch('remove/' + selected.dataset.id, {
      method: 'POST',
      headers: {'Content-Type': 'application/json'},
      body: '{}',
    });
    if (!response.ok && response.status !== 404) throw new Error(await response.text());
    dialog.close();
    selected.remove();
    updateWorkspaces();
    filter();
    search.focus();
  } catch {
    status.textContent = 'Could not remove this artifact. Try again.';
  } finally {
    confirm.disabled = cancel.disabled = false;
  }
});
filter();

const thumbnailQueue = [];
let capturing = false;
async function loadThumbnails() {
  if (capturing) return;
  capturing = true;
  try {
    for (let image; (image = thumbnailQueue.shift());) {
      try {
        for (let attempt = 0; attempt < 6 && image.isConnected; attempt++) {
          const response = await fetch(image.dataset.thumbnail);
          if (response.status === 503) {
            await new Promise(resolve => setTimeout(resolve, 800));
            continue;
          }
          if (!response.ok) break;
          const url = URL.createObjectURL(await response.blob());
          image.addEventListener('load', () => { image.hidden = false; URL.revokeObjectURL(url); }, {once:true});
          image.addEventListener('error', () => URL.revokeObjectURL(url), {once:true});
          image.src = url;
          break;
        }
      } catch {}
    }
  } finally {
    capturing = false;
  }
}
const observer = new IntersectionObserver(entries => {
  for (const entry of entries) {
    if (!entry.isIntersecting) continue;
    observer.unobserve(entry.target);
    thumbnailQueue.push(entry.target.querySelector('[data-thumbnail]'));
  }
  loadThumbnails();
}, {rootMargin:'240px'});
for (const thumbnail of document.querySelectorAll('.thumbnail')) observer.observe(thumbnail);
