const themeButtons = [...document.querySelectorAll('[data-theme-choice]')];
const modes = themeButtons.map(button => button.dataset.themeChoice);
const systemTheme = matchMedia('(prefers-color-scheme: dark)');
let themeChoice = 'system';
function setThemeChoice(value) {
  themeChoice = modes.includes(value) ? value : 'system';
  applyTheme();
}
function applyTheme() {
  const theme = themeChoice === 'system' ? (systemTheme.matches ? 'dark' : 'light') : themeChoice;
  document.documentElement.dataset.theme = theme;
  for (const button of themeButtons) {
    button.setAttribute('aria-pressed', String(button.dataset.themeChoice === themeChoice));
  }
  document.querySelector('iframe')?.contentWindow?.postMessage({theme}, '*');
}
for (const button of themeButtons) {
  button.addEventListener('click', () => {
    setThemeChoice(button.dataset.themeChoice);
    try { localStorage.setItem('eirene-theme', themeChoice); } catch {}
  });
}
systemTheme.addEventListener('change', applyTheme);
document.querySelector('iframe')?.addEventListener('load', applyTheme);
addEventListener('storage', event => {
  if (event.key === 'eirene-theme') setThemeChoice(event.newValue);
});
try { setThemeChoice(localStorage.getItem('eirene-theme')); } catch { applyTheme(); }
