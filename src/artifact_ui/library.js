const search = document.querySelector('#search');
const empty = document.querySelector('#empty');
const dialog = document.querySelector('dialog');
const status = dialog.querySelector('[role=status]');
const confirm = dialog.querySelector('[value=remove]');
const cancel = dialog.querySelector('[value=cancel]');
let selected;
function filter() {
  const term = search.value.trim().toLowerCase();
  let count = 0;
  for (const card of document.querySelectorAll('.card')) {
    card.hidden = !card.textContent.toLowerCase().includes(term);
    if (!card.hidden) count++;
  }
  empty.hidden = count > 0;
  empty.textContent = term ? 'No matching artifacts.' : 'No artifacts yet. Ask Eirene to create one.';
}
search.addEventListener('input', filter);
document.querySelector('.grid').addEventListener('click', event => {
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
