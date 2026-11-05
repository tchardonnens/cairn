import { $, UI, canvas, darkScheme, readSaved, readTheme } from './core.js';
import { poll } from './data.js';
import { drag, fit, frame, resize } from './map.js';
import { clearSearch, refresh, renderLegend, renderPanel, runSearch, select } from './panel.js';
import { setTab } from './today.js';

// Wiring and start-up.

$('#tabMap').onclick = () => setTab('map');
$('#tabUsage').onclick = () => setTab('usage');
$('#tabTimeline').onclick = () => setTab('timeline');

// ------------------------------------------------------------------ panel width

const PANEL_MIN = 300;
function setPanelWidth(w, save) {
  const max = Math.max(PANEL_MIN, Math.round(window.innerWidth * 0.7));
  const v = Math.round(Math.min(max, Math.max(PANEL_MIN, w)));
  document.documentElement.style.setProperty('--panel-w', v + 'px');
  const sep = $('#panelResize');
  sep.setAttribute('aria-valuenow', v); sep.setAttribute('aria-valuemin', PANEL_MIN); sep.setAttribute('aria-valuemax', max);
  if (save) try { localStorage.setItem('cairn.panelWidth', String(v)); } catch { /* storage unavailable */ }
}
{
  const sep = $('#panelResize');
  const saved = Number(readSaved('cairn.panelWidth'));
  setPanelWidth(saved > 0 ? saved : 400, false);
  let drag = null;
  sep.addEventListener('pointerdown', (ev) => {
    sep.setPointerCapture(ev.pointerId);
    drag = { x: ev.clientX, w: $('#panel').getBoundingClientRect().width };
    sep.classList.add('dragging'); document.body.classList.add('resizing');
  });
  // The panel is on the right, so dragging left widens it.
  sep.addEventListener('pointermove', (ev) => { if (drag) setPanelWidth(drag.w + drag.x - ev.clientX, false); });
  const end = () => {
    if (!drag) return;
    drag = null;
    sep.classList.remove('dragging'); document.body.classList.remove('resizing');
    setPanelWidth($('#panel').getBoundingClientRect().width, true);
  };
  sep.addEventListener('pointerup', end);
  sep.addEventListener('pointercancel', end);
  sep.addEventListener('dblclick', () => setPanelWidth(400, true));
  sep.addEventListener('keydown', (ev) => {
    const step = ev.shiftKey ? 80 : 20, w = $('#panel').getBoundingClientRect().width;
    if (ev.key === 'ArrowLeft') setPanelWidth(w + step, true);
    else if (ev.key === 'ArrowRight') setPanelWidth(w - step, true);
    else return;
    ev.preventDefault();
  });
  window.addEventListener('resize', () => setPanelWidth($('#panel').getBoundingClientRect().width, false));
}

// ------------------------------------------------------------------ search box

const form = $('#searchForm');
const input = $('#q');
let debounce;
input.addEventListener('input', () => {
  clearTimeout(debounce);
  debounce = setTimeout(() => {
    UI.query = input.value;
    if (!UI.query.trim()) clearSearch(); else runSearch();
  }, 220);
});
form.addEventListener('submit', (ev) => { ev.preventDefault(); clearTimeout(debounce); UI.query = input.value; if (UI.query.trim()) runSearch(); });
document.addEventListener('keydown', (ev) => {
  const typing = /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement.tagName);
  if (ev.key === '/' && !typing) { ev.preventDefault(); input.focus(); input.select(); }
  else if (ev.key === 'Escape') {
    if (UI.editing) { UI.editing = null; renderPanel(); }
    else if (UI.sel) { select(null); }
    else if (UI.search) { clearSearch(); input.blur(); }
  }
});

// ------------------------------------------------------------------ start

readTheme();
darkScheme.addEventListener('change', () => { readTheme(); renderLegend(); renderPanel(); UI.dirty = true; });
new ResizeObserver(resize).observe(canvas);
resize();
requestAnimationFrame(frame);
refresh().then(() => { fit(false); poll(); });
setInterval(poll, 2000);
