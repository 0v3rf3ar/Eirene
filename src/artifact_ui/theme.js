const themeButton = document.querySelector('.theme-switch');
const themeChoices = document.querySelectorAll('[data-theme-choice]');
const modes = ['system', 'light', 'dark'];
const nextTheme = () => modes[(modes.indexOf(themeChoice) + 1) % modes.length];
const systemTheme = matchMedia('(prefers-color-scheme: dark)');
let themeChoice = 'system';
function setThemeChoice(value) {
  themeChoice = modes.includes(value) ? value : 'system';
  applyTheme();
}
function applyTheme() {
  const theme = themeChoice === 'system' ? (systemTheme.matches ? 'dark' : 'light') : themeChoice;
  document.documentElement.dataset.theme = theme;
  for (const button of themeChoices) {
    button.setAttribute('aria-pressed', String(button.dataset.themeChoice === themeChoice));
  }
  if (themeButton) {
    themeButton.dataset.mode = themeChoice;
    const label = themeChoice[0].toUpperCase() + themeChoice.slice(1);
    themeButton.querySelector('.theme-name').textContent = label;
    themeButton.title = label + ' theme · Switch to ' + nextTheme();
    themeButton.setAttribute('aria-label', themeButton.title);
  }
  document.querySelector('iframe')?.contentWindow?.postMessage({theme}, '*');
}
function chooseTheme(mode) {
  setThemeChoice(mode);
  try { localStorage.setItem('eirene-theme', themeChoice); } catch {}
}
themeButton?.addEventListener('click', () => chooseTheme(nextTheme()));
for (const button of themeChoices) {
  button.addEventListener('click', () => chooseTheme(button.dataset.themeChoice));
}
systemTheme.addEventListener('change', applyTheme);
document.querySelector('iframe')?.addEventListener('load', applyTheme);
addEventListener('storage', event => {
  if (event.key === 'eirene-theme') setThemeChoice(event.newValue);
});
try { setThemeChoice(localStorage.getItem('eirene-theme')); } catch { applyTheme(); }
