import { $, T, UI, api, h, typeColor } from './core.js';
import { displayName } from './map.js';
import { select } from './panel.js';

// The Latent tab: entities placed by their embeddings, projected to 2D (PCA, server side).
// Nearby dots mean similar text, whatever the links in the graph say.

let L = null;       // /api/latent response
let shown = null;   // [{p, x, y}] screen positions of the last draw, for hit-testing
let hover = null;

export async function renderLatent() {
  const el = $('#latent');
  if (!el.firstChild) {
    const cv = h('canvas', { class: 'latent-canvas', 'aria-label': 'Entities placed by meaning: similar entities sit close together' });
    cv.addEventListener('pointermove', (ev) => { const p = hit(ev); if (p !== hover) { hover = p; cv.style.cursor = p ? 'pointer' : ''; draw(); } });
    cv.addEventListener('pointerleave', () => { hover = null; draw(); });
    cv.addEventListener('click', (ev) => { const p = hit(ev); if (p) select(p.id); });
    new ResizeObserver(() => draw()).observe(cv);
    el.replaceChildren(h('div', { class: 'latent-head' }), cv);
  }
  const q = UI.project ? '?project=' + encodeURIComponent(UI.project) : '';
  try { L = await api('/api/latent' + q); } catch (e) { L = { error: e.message, points: [] }; }
  head();
  draw();
}

function head() {
  const n = L.points.length;
  const pct = (v) => Math.round(100 * v) + '%';
  el('.latent-head').replaceChildren(
    h('h2', null, 'Latent space'),
    h('p', { class: 'muted small' }, L.error ? 'Could not load: ' + L.error
      : n < 3 ? 'Not enough embedded entities yet. They appear once meaning search has indexed them.'
        : `${n} entities placed by meaning: close together means similar text. ` +
          `The two axes hold ${pct(L.explained[0] + L.explained[1])} of the variation` +
          (L.model ? ` (${L.model}).` : '.')),
    h('p', { class: 'latent-key' }, [...new Set(L.points.map((p) => p.type))].sort().map((t) =>
      h('span', null, h('i', { style: { background: typeColor(t) } }), t))));
}

const el = (s) => $('#latent').querySelector(s);

function draw() {
  const cv = el('.latent-canvas');
  if (!cv || !L || $('#latent').hidden) return;
  const r = cv.getBoundingClientRect(), dpr = window.devicePixelRatio || 1;
  cv.width = r.width * dpr; cv.height = r.height * dpr;
  const c = cv.getContext('2d');
  c.setTransform(dpr, 0, 0, dpr, 0, 0);
  c.clearRect(0, 0, r.width, r.height);
  const pad = 40, s = Math.max(10, Math.min(r.width, r.height) / 2 - pad);
  shown = L.points.map((p) => ({ p, x: r.width / 2 + p.x * s, y: r.height / 2 - p.y * s }));
  const m = UI.matches;
  c.font = `12px ${T.font}`;
  for (const { p, x, y } of shown) {
    const lit = p.id === UI.sel || p === hover || (m && m.has(p.id));
    c.globalAlpha = m && !lit ? 0.2 : 1;
    c.beginPath(); c.arc(x, y, lit ? 6 : 4.5, 0, 2 * Math.PI);
    c.fillStyle = typeColor(p.type); c.fill();
    if (lit) { c.lineWidth = 2; c.strokeStyle = T.ink; c.stroke(); }
  }
  c.globalAlpha = 1;
  // Labels: highlighted ones first, then any other that fits without overlapping.
  const lit = (p) => p === hover || p.id === UI.sel || (m && m.has(p.id));
  const order = [...shown].sort((a, b) => lit(b.p) - lit(a.p));
  const boxes = [];
  c.textBaseline = 'middle';
  for (const { p, x, y } of order) {
    if (m && !lit(p)) continue;
    const text = displayName(p), w = c.measureText(text).width;
    const box = [x + 8, y - 8, x + 12 + w, y + 8];
    if (!lit(p) && boxes.some((o) => box[0] < o[2] && o[0] < box[2] && box[1] < o[3] && o[1] < box[3])) continue;
    boxes.push(box);
    c.fillStyle = lit(p) ? T.ink : T.slate;
    c.fillText(text, x + 8, y);
  }
}

function hit(ev) {
  if (!shown) return null;
  const r = ev.currentTarget.getBoundingClientRect(), mx = ev.clientX - r.left, my = ev.clientY - r.top;
  let best = null, bd = 100; // within 10px
  for (const { p, x, y } of shown) { const d = (x - mx) ** 2 + (y - my) ** 2; if (d < bd) { bd = d; best = p; } }
  return best;
}

/** Redraw for a new selection or search without refetching. */
export function redrawLatent() { draw(); }
