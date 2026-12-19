const settings = document.querySelector('#settings');
const sizeButton = document.querySelector('#size');
const stage = document.querySelector('#stage');
const device = document.querySelector('#device');
// Keep the preview out of narrow desktop windows and landscape phones.
const wide = matchMedia('(min-width: 820px) and (min-height: 600px), (pointer: fine) and (min-width: 720px) and (min-height: 480px)');
function fitDevice() {
  if (!stage.classList.contains('phone')) return;
  const scale = Math.min(1, (stage.clientWidth - 52) / device.offsetWidth,
    (stage.clientHeight - 52) / device.offsetHeight);
  device.style.setProperty('--scale', String(Math.max(0, scale)));
}
function setPhone(active) {
  stage.classList.toggle('phone', active);
  sizeButton.setAttribute('aria-pressed', String(active));
  fitDevice();
}
function syncAvailability() {
  sizeButton.hidden = !wide.matches;
  if (!wide.matches) setPhone(false);
}
wide.addEventListener('change', syncAvailability);
syncAvailability();
new ResizeObserver(fitDevice).observe(stage);
sizeButton.onclick = () => {
  setPhone(wide.matches && !stage.classList.contains('phone'));
  settings.hidePopover();
};
const expand = document.querySelector('#expand');
expand.hidden = !document.fullscreenEnabled;
expand.onclick = () => {
  settings.hidePopover();
  frame.requestFullscreen().catch(() => { expand.hidden = true; });
};
const versions = document.querySelector('#versions');
versions.onchange = () => {
  settings.hidePopover();
  frame.src = 'frame?revision=' + versions.value;
  document.querySelector('#export').href = 'download/' + versions.value;
};
