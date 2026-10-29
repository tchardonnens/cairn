'use strict';
// cairn UI. All graph text comes from agents, so it is only ever inserted as text
// (textContent / createTextNode), never as HTML.

const TOKEN = document.querySelector('meta[name="cairn-token"]').content;
const $ = (s) => document.querySelector(s);
const reduceMotion = matchMedia('(prefers-reduced-motion: reduce)');
const darkScheme = matchMedia('(prefers-color-scheme: dark)');

// ------------------------------------------------------------------ helpers

function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  if (props) {
    for (const [k, v] of Object.entries(props)) {
      if (v == null || v === false) continue;
      if (k === 'class') el.className = v;
      else if (k === 'text') el.textContent = v;
      else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
      else if (k === 'style') Object.assign(el.style, v); // CSSOM: allowed by our CSP, unlike style attributes
      else if (v === true) el.setAttribute(k, '');
      else el.setAttribute(k, String(v));
    }
  }
  for (const c of kids.flat(Infinity)) {
    if (c == null || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

async function api(path) {
  const r = await fetch(path, { cache: 'no-store' });
  const j = await r.json().catch(() => ({ error: r.statusText }));
  if (!r.ok) throw new Error(j.error || r.statusText);
  return j;
}

async function tool(name, args) {
  const r = await fetch('/api/tool/' + name, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Cairn-Token': TOKEN },
    body: JSON.stringify(args),
  });
  const j = await r.json().catch(() => ({ error: r.statusText }));
  if (!r.ok || j.error) throw new Error(j.error || r.statusText);
  return j.text;
}

function hash(s) {
  let x = 2166136261;
  for (let i = 0; i < s.length; i++) { x ^= s.charCodeAt(i); x = Math.imul(x, 16777619); }
  return x >>> 0;
}
function rand(s) { return (hash(s) % 100000) / 100000; }

function ago(ts) {
  const s = Math.max(0, Date.now() / 1000 - ts);
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  if (s < 86400 * 14) { const d = Math.floor(s / 86400); return d === 1 ? 'yesterday' : `${d} days ago`; }
  return new Date(ts * 1000).toLocaleDateString();
}

const relText = (r) => r.replace(/_/g, ' ');
const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;

let toastTimer;
function toast(msg, isError) {
  const t = $('#toast');
  t.textContent = msg;
  t.classList.toggle('error', !!isError);
  t.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.remove('show'), isError ? 6000 : 2200);
}

async function act(fn, done) {
  try {
    await fn();
    if (done) toast(done);
    await refresh();
  } catch (e) {
    toast(e.message, true);
  }
}

// ------------------------------------------------------------------ theme

const STONES = {
  light: ['#7f97a5', '#ab9275', '#7f9d85', '#a08193', '#b49a6a', '#6f889b', '#8f9c6b', '#a87f6d', '#86969a', '#9a90b5', '#6f9c9a', '#b28a8a'],
  dark: ['#6f8796', '#9a8266', '#6e8b74', '#8e7282', '#a08a5c', '#62798b', '#7f8b5e', '#966f5f', '#76858a', '#867ca1', '#5f8b89', '#9d7a7a'],
};
let T = {};
function readTheme() {
  const cs = getComputedStyle(document.documentElement);
  const v = (n) => cs.getPropertyValue(n).trim();
  T = {
    mist: v('--mist'), paper: v('--paper'), ink: v('--granite'), slate: v('--slate'),
    contour: v('--contour'), edge: v('--edge'), trail: v('--trail'), lichen: v('--lichen'),
    font: v('--font'), stones: darkScheme.matches ? STONES.dark : STONES.light,
  };
  typeColor.cache = new Map();
  paper = null;
}

/** Stone colour per type: stable hash slot, linear probing among the types we know. */
function typeColor(type) {
  if (!typeColor.cache.has(type)) {
    const used = new Set(typeColor.cache.values());
    let i = hash(type) % T.stones.length;
    for (let k = 0; k < T.stones.length && used.has(T.stones[i]); k++) i = (i + 1) % T.stones.length;
    typeColor.cache.set(type, T.stones[i]);
  }
  return typeColor.cache.get(type);
}
typeColor.cache = new Map();

// ------------------------------------------------------------------ state

const G = { nodes: [], edges: [], byId: new Map(), adj: new Map(), alpha: 0, total: 0 };
const V = { x: 0, y: 0, k: 1, w: 0, h: 0, dpr: 1 };
const UI = {
  sel: null,          // selected entity id
  node: null,         // its details
  hover: null,
  matches: null,      // Set of ids matching the search
  search: null,       // last search response
  query: '',
  mode: 'hybrid',
  focus: null,        // id whose neighborhood is shown, or null for the whole graph
  keep: new Set(),    // ids to keep loaded (search results, selection)
  hidden: new Set(),  // hidden types
  stats: null,
  version: null,
  editing: null,      // what form is open in the panel
};

const canvas = $('#graph');
const ctx = canvas.getContext('2d');
let paper = null;
let dirty = true;
let refitWhenSettled = false;

// ------------------------------------------------------------------ data

async function loadGraph() {
  const p = new URLSearchParams();
  if (UI.focus) { p.set('focus', UI.focus); p.set('depth', '2'); }
  const keep = [...UI.keep, UI.sel].filter(Boolean);
  if (keep.length) p.set('include', keep.join(','));
  const data = await api('/api/graph?' + p);
  setGraph(data);
}

async function loadStats() {
  UI.stats = await api('/api/stats');
  renderStatus();
  renderLegend();
}

async function loadNode() {
  if (!UI.sel) { UI.node = null; return; }
  try {
    UI.node = await api('/api/node?id=' + encodeURIComponent(UI.sel));
  } catch {
    UI.sel = null; // forgotten elsewhere
    UI.node = null;
  }
}

/** Reload stats, map and selection (and re-run the active search). */
async function refreshCore() {
  await Promise.all([loadStats(), loadGraph(), loadNode()]);
  if (UI.query) await runSearch(false);
  renderPanel();
  dirty = true;
}

async function poll() {
  if (document.hidden) return;
  try {
    const { version } = await api('/api/version');
    if (UI.version !== null && version !== UI.version) {
      UI.version = version;
      if (!UI.editing) await refresh();
      const live = $('.live');
      if (live && !reduceMotion.matches) { live.classList.remove('pulse'); void live.offsetWidth; live.classList.add('pulse'); }
      if (live) live.textContent = 'Updated ' + new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    }
    UI.version = version;
  } catch { /* server gone; keep the page as is */ }
}

// ------------------------------------------------------------------ layout

function radius(n) {
  return Math.min(26, 7 + 3.2 * Math.sqrt(n.degree) + Math.min(5, Math.sqrt(n.facts)));
}

function setGraph(data) {
  const old = G.byId;
  G.total = data.total;
  const nodes = data.nodes.map((n) => {
    const o = old.get(n.id);
    return Object.assign(n, o ? { x: o.x, y: o.y, vx: 0, vy: 0, fx: o.fx, fy: o.fy, pts: o.pts } : { x: NaN, y: NaN, vx: 0, vy: 0 });
  });
  G.byId = new Map(nodes.map((n) => [n.id, n]));
  G.edges = data.edges
    .filter((e) => G.byId.has(e.src) && G.byId.has(e.dst))
    .map((e) => ({ ...e, s: G.byId.get(e.src), t: G.byId.get(e.dst) }));
  G.adj = new Map(nodes.map((n) => [n.id, new Set()]));
  for (const e of G.edges) { G.adj.get(e.src).add(e.dst); G.adj.get(e.dst).add(e.src); }
  let spiral = 0;
  const fresh = [];
  for (const n of nodes) {
    n.r = radius(n);
    if (Number.isFinite(n.x)) continue;
    fresh.push(n);
    const nb = [...G.adj.get(n.id)].map((id) => G.byId.get(id)).find((m) => Number.isFinite(m.x));
    if (nb) {
      n.x = nb.x + (rand(n.id) - 0.5) * 80;
      n.y = nb.y + (rand(n.id + '~') - 0.5) * 80;
    } else {
      const a = spiral * 2.39996, r = 34 * Math.sqrt(spiral + 1);
      n.x = Math.cos(a) * r; n.y = Math.sin(a) * r; spiral++;
    }
  }
  G.nodes = nodes;
  const firstLoad = old.size === 0;
  if (fresh.length || firstLoad) {
    G.alpha = firstLoad ? 1 : Math.max(G.alpha, 0.35);
    if (firstLoad) refitWhenSettled = true;
    if (firstLoad) {
      for (let i = 0; i < 160 && G.alpha > 0; i++) tick(); // settle before the first frame
      fit(false);
    }
    if (reduceMotion.matches) { while (G.alpha > 0) tick(); if (firstLoad) { refitWhenSettled = false; fit(false); } }
  }
  dirty = true;
}

function tick() {
  const N = G.nodes, a = G.alpha;
  for (let i = 0; i < N.length; i++) {
    const p = N[i];
    for (let j = i + 1; j < N.length; j++) {
      const q = N[j];
      let dx = q.x - p.x, dy = q.y - p.y, d2 = dx * dx + dy * dy;
      if (d2 > 250000) continue;
      if (d2 < 1) { dx = rand(p.id + q.id) - 0.5; dy = rand(q.id + p.id) - 0.5; d2 = 1; }
      const d = Math.sqrt(d2);
      const min = p.r + q.r + 14;
      const f = (1600 / d2 + (d < min ? (min - d) * 0.5 : 0)) * a;
      const fx = (dx / d) * f, fy = (dy / d) * f;
      p.vx -= fx; p.vy -= fy; q.vx += fx; q.vy += fy;
    }
  }
  for (const e of G.edges) {
    const p = e.s, q = e.t;
    const dx = q.x - p.x, dy = q.y - p.y, d = Math.hypot(dx, dy) || 1;
    const f = (d - (66 + p.r + q.r)) * 0.035 * a;
    const fx = (dx / d) * f, fy = (dy / d) * f;
    p.vx += fx; p.vy += fy; q.vx -= fx; q.vy -= fy;
  }
  for (const n of N) {
    n.vx -= n.x * 0.008 * a; n.vy -= n.y * 0.008 * a;
    if (n.fx != null) { n.x = n.fx; n.y = n.fy; n.vx = n.vy = 0; continue; }
    n.vx *= 0.62; n.vy *= 0.62;
    n.x += n.vx; n.y += n.vy;
  }
  G.alpha *= 0.982;
  if (G.alpha < 0.008) G.alpha = 0;
}

// ------------------------------------------------------------------ view

function resize() {
  const r = canvas.getBoundingClientRect();
  V.w = r.width; V.h = r.height; V.dpr = window.devicePixelRatio || 1;
  canvas.width = Math.round(V.w * V.dpr);
  canvas.height = Math.round(V.h * V.dpr);
  paper = null;
  dirty = true;
  if (!userMoved && G.nodes.length) fit(false);
}

let userMoved = false;

const toScreen = (x, y) => [(x - V.x) * V.k + V.w / 2, (y - V.y) * V.k + V.h / 2];
const toWorld = (sx, sy) => [(sx - V.w / 2) / V.k + V.x, (sy - V.h / 2) / V.k + V.y];
const visible = (n) => !UI.hidden.has(n.type);

function fit(animate = true) {
  const ns = G.nodes.filter(visible);
  if (!ns.length || !V.w) return;
  let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
  for (const n of ns) { x0 = Math.min(x0, n.x - n.r); y0 = Math.min(y0, n.y - n.r); x1 = Math.max(x1, n.x + n.r); y1 = Math.max(y1, n.y + n.r); }
  const top = 56, bottom = 96, side = 40;
  const k = Math.max(0.15, Math.min(2, (V.w - 2 * side) / Math.max(1, x1 - x0), (V.h - top - bottom) / Math.max(1, y1 - y0)));
  // Centre the bounds in the free band, not in the whole canvas.
  const bandCenter = top + (V.h - top - bottom) / 2;
  glide((x0 + x1) / 2, (y0 + y1) / 2 - (bandCenter - V.h / 2) / k, k, animate);
}

let glideAnim = null;
function glide(x, y, k, animate = true) {
  if (!animate || reduceMotion.matches) { V.x = x; V.y = y; V.k = k; dirty = true; return; }
  glideAnim = { from: { x: V.x, y: V.y, k: V.k }, to: { x, y, k }, t0: performance.now(), ms: 420 };
}

function centerOn(n) {
  if (!n) return;
  const [sx, sy] = toScreen(n.x, n.y);
  if (sx > 60 && sx < V.w - 60 && sy > 60 && sy < V.h - 80) return; // already in view
  glide(n.x, n.y, Math.max(V.k, 0.9));
}

function zoomAt(sx, sy, factor) {
  userMoved = true;
  const [wx, wy] = toWorld(sx, sy);
  const k = Math.min(4, Math.max(0.12, V.k * factor));
  V.x = wx - (sx - V.w / 2) / k;
  V.y = wy - (sy - V.h / 2) / k;
  V.k = k;
  dirty = true;
}

// ------------------------------------------------------------------ drawing

/** Irregular pebble outline, stable per id: 9 jittered points, slightly flattened. */
function stonePoints(id) {
  const pts = [], n = 9, base = rand(id) * Math.PI * 2;
  for (let i = 0; i < n; i++) {
    const a = base + (i / n) * Math.PI * 2 + (rand(id + i) - 0.5) * 0.35;
    const r = 1 + (rand(id + '#' + i) - 0.5) * 0.24;
    pts.push([Math.cos(a) * r, Math.sin(a) * r * 0.84]);
  }
  return pts;
}

function stonePath(c, n, grow = 0) {
  const pts = n.pts || (n.pts = stonePoints(n.id));
  const r = n.r + grow;
  const mid = (i) => { const p = pts[i % pts.length], q = pts[(i + 1) % pts.length]; return [((p[0] + q[0]) / 2) * r + n.x, ((p[1] + q[1]) / 2) * r + n.y]; };
  c.beginPath();
  const m0 = mid(pts.length - 1);
  c.moveTo(m0[0], m0[1]);
  for (let i = 0; i < pts.length; i++) {
    const m = mid(i);
    c.quadraticCurveTo(pts[i][0] * r + n.x, pts[i][1] * r + n.y, m[0], m[1]);
  }
  c.closePath();
}

/** Contour lines from a smooth field: the map's paper, drawn once per size/theme. */
function makePaper() {
  const cv = document.createElement('canvas');
  cv.width = Math.max(1, Math.round(V.w * V.dpr));
  cv.height = Math.max(1, Math.round(V.h * V.dpr));
  const c = cv.getContext('2d');
  c.scale(V.dpr, V.dpr);
  const s = 12, cols = Math.ceil(V.w / s) + 2, rows = Math.ceil(V.h / s) + 2;
  const f = new Float32Array(cols * rows);
  for (let y = 0; y < rows; y++) for (let x = 0; x < cols; x++) {
    const X = (x * s) / 260, Y = (y * s) / 260;
    f[y * cols + x] = Math.sin(X * 1.25 + Math.cos(Y * 0.8)) + Math.cos(Y * 1.05 + Math.sin(X * 0.9) * 1.3) + 0.45 * Math.sin((X - Y) * 1.9);
  }
  const EDGES = [[], [[3, 2]], [[2, 1]], [[3, 1]], [[0, 1]], [[3, 0], [2, 1]], [[0, 2]], [[3, 0]], [[3, 0]], [[0, 2]], [[3, 2], [0, 1]], [[0, 1]], [[3, 1]], [[2, 1]], [[3, 2]], []];
  c.strokeStyle = T.contour;
  c.lineWidth = 1;
  c.beginPath();
  for (let lv = -2.2; lv <= 2.2; lv += 0.32) {
    for (let y = 0; y < rows - 1; y++) for (let x = 0; x < cols - 1; x++) {
      const tl = f[y * cols + x], tr = f[y * cols + x + 1], br = f[(y + 1) * cols + x + 1], bl = f[(y + 1) * cols + x];
      const idx = (tl > lv ? 8 : 0) | (tr > lv ? 4 : 0) | (br > lv ? 2 : 0) | (bl > lv ? 1 : 0);
      if (idx === 0 || idx === 15) continue;
      const lerp = (a, b) => (lv - a) / (b - a);
      const pt = (e) => {
        switch (e) {
          case 0: return [(x + lerp(tl, tr)) * s, y * s];
          case 1: return [(x + 1) * s, (y + lerp(tr, br)) * s];
          case 2: return [(x + lerp(bl, br)) * s, (y + 1) * s];
          default: return [x * s, (y + lerp(tl, bl)) * s];
        }
      };
      for (const [a, b] of EDGES[idx]) { const p = pt(a), q = pt(b); c.moveTo(p[0], p[1]); c.lineTo(q[0], q[1]); }
    }
  }
  c.stroke();
  return cv;
}

function draw() {
  const c = ctx;
  c.setTransform(V.dpr, 0, 0, V.dpr, 0, 0);
  c.fillStyle = T.mist;
  c.fillRect(0, 0, V.w, V.h);
  if (!paper) paper = makePaper();
  c.drawImage(paper, 0, 0, V.w, V.h);

  const sel = UI.sel && G.byId.has(UI.sel) ? UI.sel : null;
  const near = sel ? G.adj.get(sel) : null;
  const m = UI.matches;
  const faded = (n) => (m && !m.has(n.id)) || (sel && n.id !== sel && !near.has(n.id));

  c.save();
  c.translate(V.w / 2, V.h / 2);
  c.scale(V.k, V.k);
  c.translate(-V.x, -V.y);

  // Trails between stones.
  for (const e of G.edges) {
    if (!visible(e.s) || !visible(e.t)) continue;
    const on = sel && (e.src === sel || e.dst === sel);
    const dim = (m && !(m.has(e.src) && m.has(e.dst))) || (sel && !on);
    c.globalAlpha = dim ? 0.18 : 0.85;
    c.strokeStyle = e.stale ? T.lichen : on ? T.trail : T.edge;
    c.lineWidth = (on ? 2 : 1.2) / Math.sqrt(V.k);
    c.setLineDash(e.stale ? [5 / V.k, 4 / V.k] : []);
    const dx = e.t.x - e.s.x, dy = e.t.y - e.s.y, d = Math.hypot(dx, dy) || 1, ux = dx / d, uy = dy / d;
    const x0 = e.s.x + ux * e.s.r, y0 = e.s.y + uy * e.s.r, x1 = e.t.x - ux * (e.t.r + 3), y1 = e.t.y - uy * (e.t.r + 3);
    c.beginPath(); c.moveTo(x0, y0); c.lineTo(x1, y1); c.stroke();
    // Direction: a small chevron just before the target.
    c.setLineDash([]);
    const a = 5 / Math.sqrt(V.k);
    c.beginPath();
    c.moveTo(x1 - ux * a - uy * a * 0.7, y1 - uy * a + ux * a * 0.7);
    c.lineTo(x1, y1);
    c.lineTo(x1 - ux * a + uy * a * 0.7, y1 - uy * a - ux * a * 0.7);
    c.stroke();
  }
  c.setLineDash([]);

  // Stones.
  for (const n of G.nodes) {
    if (!visible(n)) continue;
    c.globalAlpha = faded(n) ? 0.22 : 1;
    if (n.id === sel) {
      stonePath(c, n, 5 / V.k);
      c.strokeStyle = T.trail; c.lineWidth = 2.5 / V.k; c.stroke();
    }
    stonePath(c, n);
    c.fillStyle = typeColor(n.type);
    c.fill();
    c.strokeStyle = T.ink; c.globalAlpha *= 0.35; c.lineWidth = 1 / V.k; c.stroke();
    c.globalAlpha = faded(n) ? 0.22 : 1;
    // A soft highlight gives the stone some body.
    c.save(); stonePath(c, n); c.clip();
    c.fillStyle = 'rgba(255,255,255,0.18)';
    c.beginPath(); c.ellipse(n.x - n.r * 0.3, n.y - n.r * 0.35, n.r * 0.7, n.r * 0.45, -0.4, 0, Math.PI * 2); c.fill();
    c.restore();
    if (n.stale) { // lichen on stones holding facts whose source changed
      c.fillStyle = T.lichen;
      for (let i = 0; i < 3; i++) {
        const a = -0.9 + i * 0.32;
        c.beginPath(); c.arc(n.x + Math.cos(a) * n.r * 0.92, n.y + Math.sin(a) * n.r * 0.8, (2.4 - i * 0.4), 0, Math.PI * 2); c.fill();
      }
    }
    if (n.pinned) { // a tiny cairn on top
      c.fillStyle = T.ink;
      const top = n.y - n.r * 0.84 + 1;
      for (let i = 0; i < 3; i++) {
        c.beginPath(); c.ellipse(n.x, top - i * 3.4, 4.6 - i * 1.3, 1.6, 0, 0, Math.PI * 2); c.fill();
      }
    }
  }
  c.restore();
  c.globalAlpha = 1;

  drawLabels(sel, near, faded);
}

function drawLabels(sel, near, faded) {
  const c = ctx;
  const all = V.k >= 1.25;
  const want = [];
  for (const n of G.nodes) {
    if (!visible(n)) continue;
    let p = 0;
    if (n.id === sel) p = 6;
    else if (n.id === UI.hover) p = 5;
    else if (UI.matches && UI.matches.has(n.id)) p = 4;
    else if (near && near.has(n.id)) p = 3;
    else if (n.pinned) p = 2;
    else if (all || n.degree >= 4) p = 1;
    else continue;
    want.push([p, n]);
  }
  want.sort((a, b) => b[0] - a[0] || b[1].degree - a[1].degree);
  const boxes = [];
  c.textAlign = 'center';
  c.textBaseline = 'top';
  c.lineJoin = 'round';
  for (const [p, n] of want) {
    const [sx, sy] = toScreen(n.x, n.y);
    if (sx < -100 || sx > V.w + 100 || sy < -40 || sy > V.h + 40) continue;
    const size = p >= 5 ? 14 : 12.5;
    c.font = `${p >= 5 ? 600 : 400} ${size}px ${T.font}`;
    const text = n.name.length > 34 ? n.name.slice(0, 33) + '…' : n.name;
    const w = c.measureText(text).width, y = sy + n.r * V.k * 0.84 + 5;
    const box = [sx - w / 2 - 3, y - 1, sx + w / 2 + 3, y + size + 2];
    if (p < 5 && boxes.some((b) => box[0] < b[2] && box[2] > b[0] && box[1] < b[3] && box[3] > b[1])) continue;
    boxes.push(box);
    c.globalAlpha = faded(n) && p < 3 ? 0.35 : 1;
    c.strokeStyle = T.mist; c.lineWidth = 4; c.strokeText(text, sx, y);
    c.fillStyle = T.ink; c.fillText(text, sx, y);
  }
  // Relation names along the selected entity's trails.
  if (sel) {
    c.font = `400 11.5px ${T.font}`;
    c.textBaseline = 'middle';
    for (const e of G.edges) {
      if (e.src !== sel && e.dst !== sel) continue;
      if (!visible(e.s) || !visible(e.t)) continue;
      const [ax, ay] = toScreen(e.s.x, e.s.y), [bx, by] = toScreen(e.t.x, e.t.y);
      const mx = (ax + bx) / 2, my = (ay + by) / 2, text = relText(e.rel);
      c.globalAlpha = 1;
      c.strokeStyle = T.mist; c.lineWidth = 4; c.strokeText(text, mx, my);
      c.fillStyle = e.stale ? T.lichen : T.trail; c.fillText(text, mx, my);
    }
  }
  c.globalAlpha = 1;
}

function frame(now) {
  if (glideAnim) {
    const g = glideAnim, t = Math.min(1, (now - g.t0) / g.ms), e = 1 - Math.pow(1 - t, 3);
    V.x = g.from.x + (g.to.x - g.from.x) * e;
    V.y = g.from.y + (g.to.y - g.from.y) * e;
    V.k = g.from.k + (g.to.k - g.from.k) * e;
    if (t >= 1) glideAnim = null;
    dirty = true;
  }
  if (G.alpha > 0) {
    tick(); tick(); dirty = true;
    if (G.alpha === 0 && refitWhenSettled) { refitWhenSettled = false; if (!UI.sel) fit(); }
  }
  if (dirty && V.w) { draw(); dirty = false; }
  requestAnimationFrame(frame);
}

// ------------------------------------------------------------------ pointer

function nodeAt(sx, sy) {
  const [wx, wy] = toWorld(sx, sy);
  for (let i = G.nodes.length - 1; i >= 0; i--) {
    const n = G.nodes[i];
    if (!visible(n)) continue;
    if (Math.hypot(n.x - wx, n.y - wy) <= n.r + 4 / V.k) return n;
  }
  return null;
}

let drag = null;
canvas.addEventListener('pointerdown', (ev) => {
  canvas.setPointerCapture(ev.pointerId);
  const n = nodeAt(ev.offsetX, ev.offsetY);
  drag = { n, sx: ev.offsetX, sy: ev.offsetY, vx: V.x, vy: V.y, moved: false };
  canvas.classList.add('dragging');
});
canvas.addEventListener('pointermove', (ev) => {
  if (drag) {
    const dx = ev.offsetX - drag.sx, dy = ev.offsetY - drag.sy;
    if (Math.abs(dx) + Math.abs(dy) > 3) { drag.moved = true; userMoved = true; }
    if (!drag.moved) return;
    if (drag.n) {
      const [wx, wy] = toWorld(ev.offsetX, ev.offsetY);
      drag.n.fx = wx; drag.n.fy = wy;
      G.alpha = Math.max(G.alpha, 0.25);
    } else {
      V.x = drag.vx - dx / V.k; V.y = drag.vy - dy / V.k;
    }
    dirty = true;
    return;
  }
  const n = nodeAt(ev.offsetX, ev.offsetY);
  const id = n ? n.id : null;
  if (id !== UI.hover) { UI.hover = id; dirty = true; canvas.classList.toggle('over-node', !!n); }
});
canvas.addEventListener('pointerup', () => {
  canvas.classList.remove('dragging');
  if (!drag) return;
  const { n, moved } = drag;
  if (n) { n.fx = n.fy = null; }
  drag = null;
  if (!moved) select(n ? n.id : null);
});
canvas.addEventListener('pointerleave', () => { if (UI.hover) { UI.hover = null; dirty = true; } });
canvas.addEventListener('dblclick', (ev) => {
  const n = nodeAt(ev.offsetX, ev.offsetY);
  if (n) explore(n.id);
});
canvas.addEventListener('wheel', (ev) => {
  ev.preventDefault();
  zoomAt(ev.offsetX, ev.offsetY, Math.exp(-ev.deltaY * (ev.ctrlKey ? 0.01 : 0.0015)));
}, { passive: false });
canvas.addEventListener('keydown', (ev) => {
  const step = 60 / V.k;
  const keys = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, -step], ArrowDown: [0, step] };
  if (keys[ev.key]) { V.x += keys[ev.key][0]; V.y += keys[ev.key][1]; dirty = true; ev.preventDefault(); }
  else if (ev.key === '+' || ev.key === '=') zoomAt(V.w / 2, V.h / 2, 1.25);
  else if (ev.key === '-') zoomAt(V.w / 2, V.h / 2, 0.8);
});

$('#zoomIn').onclick = () => zoomAt(V.w / 2, V.h / 2, 1.3);
$('#zoomOut').onclick = () => zoomAt(V.w / 2, V.h / 2, 1 / 1.3);
$('#zoomFit').onclick = () => fit();

// ------------------------------------------------------------------ actions

async function select(id) {
  UI.sel = id;
  UI.editing = null;
  if (id && !G.byId.has(id)) { UI.keep.add(id); await loadGraph(); }
  await loadNode();
  renderPanel();
  centerOn(G.byId.get(UI.sel));
  dirty = true;
}

async function explore(id) {
  UI.focus = id;
  UI.sel = id;
  await loadGraph();
  await loadNode();
  renderFocus();
  renderPanel();
  fit();
}

async function showAll() {
  UI.focus = null;
  await loadGraph();
  renderFocus();
  fit();
}

async function runSearch(render = true) {
  const q = UI.query.trim();
  if (!q) {
    UI.search = null; UI.matches = null;
  } else {
    const p = new URLSearchParams({ q, mode: UI.mode, limit: '25' });
    try {
      UI.search = await api('/api/search?' + p);
    } catch (e) {
      UI.search = { results: [], notes: [], suggestions: [], error: e.message };
    }
    UI.matches = new Set(UI.search.results.map((r) => r.id));
    const missing = UI.search.results.filter((r) => !G.byId.has(r.id));
    if (missing.length) { for (const r of missing) UI.keep.add(r.id); await loadGraph(); }
  }
  dirty = true;
  if (render) { UI.sel = null; UI.node = null; renderPanel(); }
}

function clearSearch() {
  UI.query = ''; $('#q').value = ''; UI.search = null; UI.matches = null; UI.keep.clear();
  renderPanel(); dirty = true;
}

// ------------------------------------------------------------------ header

function renderStatus() {
  const s = UI.stats, el = $('#status');
  el.replaceChildren();
  if (!s) return;
  el.append(h('span', { title: s.db }, `${plural(s.entities, 'entity', 'entities')}, ${plural(s.facts, 'fact', 'facts')}`));
  if (s.stale > 0) {
    el.append(h('button', { class: 'check', type: 'button', onclick: () => { UI.sel = null; UI.node = null; clearSearch(); } }, `${s.stale} to check`));
  }
  el.append(h('span', { class: 'live on', title: 'Changes made by agents appear here automatically' }, 'Live'));
}

function renderLegend() {
  const el = $('#legend');
  el.replaceChildren();
  for (const t of UI.stats ? UI.stats.types : []) {
    const shown = !UI.hidden.has(t.type);
    el.append(h('button', {
      type: 'button', 'aria-pressed': String(shown), title: shown ? `Hide ${t.type}` : `Show ${t.type}`,
      onclick: () => { if (shown) UI.hidden.add(t.type); else UI.hidden.delete(t.type); renderLegend(); dirty = true; },
    }, h('span', { class: 'swatch', style: { background: typeColor(t.type) } }), t.type, h('span', { class: 'count' }, t.count)));
  }
}

function renderFocus() {
  const el = $('#focus');
  if (!UI.focus) { el.hidden = true; el.replaceChildren(); return; }
  const n = G.byId.get(UI.focus);
  el.hidden = false;
  el.replaceChildren(
    h('span', null, 'Around ', h('strong', null, n ? n.name : UI.focus)),
    h('button', { type: 'button', class: 'btn small', onclick: showAll }, 'Show all'),
  );
}

// ------------------------------------------------------------------ panel

function renderPanel() {
  const p = $('#panel');
  const scroll = p.scrollTop;
  p.replaceChildren();
  if (UI.sel && UI.node) p.append(...entityView(UI.node));
  else if (UI.search) p.append(...resultsView(UI.search));
  else p.append(...overviewView());
  p.scrollTop = UI.sel && UI.node && UI.node.id === p.dataset.id ? scroll : 0;
  p.dataset.id = UI.node ? UI.node.id : '';
}

function swatch(type) {
  return h('span', { class: 'swatch', style: { background: typeColor(type) } });
}

function entityButton(id, name, type) {
  return h('button', { type: 'button', class: 'link', onclick: () => select(id) }, type ? swatch(type) : null, type ? ' ' : null, name);
}

/** A button that asks for a second click before doing something destructive. */
function armed(label, confirmLabel, fn) {
  const b = h('button', { type: 'button', class: 'btn danger' }, label);
  let timer;
  b.addEventListener('click', () => {
    if (b.classList.contains('armed')) { clearTimeout(timer); fn(); return; }
    b.classList.add('armed'); b.textContent = confirmLabel;
    timer = setTimeout(() => { b.classList.remove('armed'); b.textContent = label; }, 4000);
  });
  return b;
}

function idsDatalist() {
  const dl = h('datalist', { id: 'known-ids' });
  for (const n of G.nodes) dl.append(h('option', { value: n.id }, n.name));
  return dl;
}

function typesDatalist() {
  const dl = h('datalist', { id: 'known-types' });
  for (const t of UI.stats ? UI.stats.types : []) dl.append(h('option', { value: t.type }));
  return dl;
}

function entityView(n) {
  const out = [];
  const back = UI.search
    ? h('p', null, h('button', { type: 'button', class: 'link small', onclick: () => { UI.sel = null; UI.node = null; renderPanel(); dirty = true; } }, `Back to results for “${UI.query}”`))
    : null;
  out.push(back);

  if (UI.editing === 'entity') {
    out.push(h('h2', null, n.name));
    out.push(entityForm(n));
  } else {
    out.push(h('h2', null, n.name));
    out.push(h('div', { class: 'identity' },
      h('span', { class: 'type' }, swatch(n.type), n.type),
      h('code', { class: 'id', title: 'Copy id' }, n.id),
      h('button', { type: 'button', class: 'link small', onclick: () => { navigator.clipboard?.writeText(n.id); toast('Id copied'); } }, 'Copy id'),
      n.pinned ? h('span', null, 'Pinned') : null,
    ));
    if (n.summary) out.push(h('p', { class: 'summary' }, n.summary));
    else out.push(h('p', { class: 'muted' }, 'No summary yet.'));
    const aka = n.aliases.filter((a) => a.toLowerCase() !== n.name.toLowerCase() && a !== n.id);
    if (aka.length) out.push(h('p', { class: 'muted small' }, 'Also known as ', aka.join(', ')));
    out.push(h('p', { class: 'muted small' }, `Updated ${ago(n.updated_at)}, first remembered ${ago(n.created_at)}`));
    out.push(h('div', { class: 'actions' },
      h('button', { type: 'button', class: 'btn', onclick: () => { UI.editing = 'entity'; renderPanel(); } }, 'Edit'),
      h('button', { type: 'button', class: 'btn', onclick: () => act(() => tool('remember', { entities: [{ id: n.id, pinned: !n.pinned }] }), n.pinned ? 'Unpinned' : 'Pinned') }, n.pinned ? 'Unpin' : 'Pin'),
      h('button', { type: 'button', class: 'btn', onclick: () => explore(n.id) }, 'Explore around'),
      armed('Forget', 'Forget it and its facts?', () => act(async () => { await tool('forget', { entity: n.id }); UI.sel = null; }, 'Forgotten')),
    ));
  }

  // Facts
  const matched = new Set();
  if (UI.search) for (const r of UI.search.results) if (r.id === n.id) for (const f of r.matched) matched.add(f.id);
  out.push(h('h3', null, 'Facts', h('span', { class: 'n' }, n.fact_list.length)));
  if (!n.fact_list.length) out.push(h('p', { class: 'muted' }, 'Nothing recorded about this yet.'));
  const facts = h('ul', { class: 'list' });
  for (const f of n.fact_list) facts.append(factItem(n, f, matched.has(f.id)));
  out.push(facts);
  out.push(UI.editing === 'fact:new' ? newFactForm(n) : h('button', { type: 'button', class: 'btn', onclick: () => { UI.editing = 'fact:new'; renderPanel(); } }, 'Add fact'));

  // Connections
  out.push(h('h3', null, 'Connections', h('span', { class: 'n' }, n.outgoing.length + n.incoming.length)));
  if (!n.outgoing.length && !n.incoming.length) out.push(h('p', { class: 'muted' }, 'Not connected to anything yet.'));
  const rels = h('ul', { class: 'list' });
  for (const r of n.outgoing) {
    rels.append(h('li', { class: 'rel' },
      h('span', { class: 'verb' }, relText(r.rel)), entityButton(r.id, r.name, r.type),
      r.stale ? h('span', { class: 'stale-note small' }, 'Source changed') : null,
      h('button', { type: 'button', class: 'x', 'aria-label': `Remove ${relText(r.rel)} ${r.name}`, title: 'Remove connection',
        onclick: () => act(() => tool('supersede', { relation: { from: n.id, rel: r.rel, to: r.id } }), 'Connection removed') }, '×')));
  }
  for (const r of n.incoming) {
    rels.append(h('li', { class: 'rel' },
      entityButton(r.id, r.name, r.type), h('span', { class: 'verb' }, relText(r.rel), ' this'),
      r.stale ? h('span', { class: 'stale-note small' }, 'Source changed') : null,
      h('button', { type: 'button', class: 'x', 'aria-label': `Remove ${r.name} ${relText(r.rel)} this`, title: 'Remove connection',
        onclick: () => act(() => tool('supersede', { relation: { from: r.id, rel: r.rel, to: n.id } }), 'Connection removed') }, '×')));
  }
  out.push(rels);
  out.push(UI.editing === 'rel:new' ? newRelForm(n) : h('button', { type: 'button', class: 'btn', onclick: () => { UI.editing = 'rel:new'; renderPanel(); } }, 'Connect to…'));

  if (n.history.length) {
    out.push(h('details', { class: 'history' },
      h('summary', null, `Earlier versions (${n.history.length})`),
      h('ul', { class: 'list small' }, n.history.map((f) => h('li', null, h('s', null, f.text), h('div', null, `Replaced ${ago(f.retired_at)}`)))),
    ));
  }
  return out;
}

function factItem(n, f, isMatch) {
  const li = h('li', { class: 'fact' + (isMatch ? ' matched' : '') });
  if (UI.editing === 'fact:' + f.id) {
    const ta = h('textarea', { required: true, 'aria-label': 'Fact' }, f.text);
    li.append(h('form', {
      class: 'edit',
      onsubmit: (ev) => { ev.preventDefault(); UI.editing = null; act(() => tool('supersede', { fact_id: f.id, new_text: ta.value.trim() }), 'Fact updated'); },
    }, ta, h('p', { class: 'muted small' }, 'The old wording is kept under earlier versions.'),
      h('div', { class: 'buttons' }, h('button', { class: 'btn primary', type: 'submit' }, 'Save fact'),
        h('button', { class: 'btn', type: 'button', onclick: () => { UI.editing = null; renderPanel(); } }, 'Cancel'))));
    setTimeout(() => ta.focus(), 0);
    return li;
  }
  li.append(h('p', null, f.text));
  li.append(h('div', { class: 'meta' },
    f.source ? h('span', { class: 'source' }, f.source) : null,
    f.stale ? h('span', { class: 'stale-note' }, 'Source changed since',
      h('button', { type: 'button', class: 'link small', onclick: () => act(() => tool('confirm', { fact_ids: [f.id] }), 'Marked as still true') }, 'Still true')) : null,
    h('span', { class: 'tools' },
      h('button', { type: 'button', class: 'link small', onclick: () => { UI.editing = 'fact:' + f.id; renderPanel(); } }, 'Edit'),
      h('button', { type: 'button', class: 'link small', onclick: () => act(() => tool('forget', { fact_id: f.id }), 'Fact deleted') }, 'Delete')),
  ));
  return li;
}

function newFactForm(n) {
  const text = h('textarea', { required: true, placeholder: 'A short statement that stands on its own' });
  const source = h('input', { placeholder: 'src/auth/refresh.rs:40 or a URL' });
  setTimeout(() => text.focus(), 0);
  return h('form', {
    class: 'edit',
    onsubmit: (ev) => {
      ev.preventDefault();
      const obs = { entity: n.id, text: text.value.trim() };
      if (source.value.trim()) obs.source = source.value.trim();
      UI.editing = null;
      act(() => tool('remember', { observations: [obs] }), 'Fact added');
    },
  },
  h('label', null, 'Fact', text),
  h('label', null, 'Source (optional, lets cairn flag the fact when the file changes)', source),
  h('div', { class: 'buttons' }, h('button', { class: 'btn primary', type: 'submit' }, 'Add fact'),
    h('button', { class: 'btn', type: 'button', onclick: () => { UI.editing = null; renderPanel(); } }, 'Cancel')));
}

function newRelForm(n) {
  const rel = h('input', { required: true, placeholder: 'depends on', list: 'known-rels' });
  const to = h('input', { required: true, placeholder: 'svc:billing', list: 'known-ids' });
  const rels = h('datalist', { id: 'known-rels' });
  for (const r of new Set(G.edges.map((e) => e.rel))) rels.append(h('option', { value: relText(r) }));
  setTimeout(() => rel.focus(), 0);
  return h('form', {
    class: 'edit',
    onsubmit: (ev) => {
      ev.preventDefault();
      UI.editing = null;
      act(() => tool('remember', { relations: [{ from: n.id, rel: rel.value.trim(), to: to.value.trim() }] }), 'Connected');
    },
  },
  h('div', { class: 'row' }, h('label', null, 'Relation', rel), h('label', null, 'To entity', to)),
  rels, idsDatalist(),
  h('div', { class: 'buttons' }, h('button', { class: 'btn primary', type: 'submit' }, 'Connect'),
    h('button', { class: 'btn', type: 'button', onclick: () => { UI.editing = null; renderPanel(); } }, 'Cancel')));
}

function entityForm(n) {
  const isNew = !n;
  const id = h('input', { required: true, placeholder: 'svc:auth', value: isNew ? '' : n.id, readonly: !isNew });
  const name = h('input', { placeholder: 'Auth service', value: isNew ? '' : n.name });
  const type = h('input', { placeholder: 'service', value: isNew ? '' : n.type, list: 'known-types' });
  const summary = h('textarea', { placeholder: 'One line: what it is' }, isNew ? '' : n.summary || '');
  const aliases = h('input', { placeholder: 'auth, login service', value: isNew ? '' : n.aliases.filter((a) => a.toLowerCase() !== n.name.toLowerCase()).join(', ') });
  setTimeout(() => (isNew ? id : name).focus(), 0);
  return h('form', {
    class: 'edit',
    onsubmit: (ev) => {
      ev.preventDefault();
      const e = { id: id.value.trim() };
      if (name.value.trim()) e.name = name.value.trim();
      if (type.value.trim()) e.type = type.value.trim();
      e.summary = summary.value.trim();
      const al = aliases.value.split(',').map((s) => s.trim()).filter(Boolean);
      if (al.length) e.aliases = al;
      UI.editing = null;
      act(async () => { await tool('remember', { entities: [e] }); if (isNew) UI.sel = e.id; }, isNew ? 'Entity added' : 'Entity saved');
    },
  },
  h('label', null, isNew ? 'Id (lowercase, namespaced)' : 'Id', id),
  h('div', { class: 'row' }, h('label', null, 'Name', name), h('label', null, 'Type', type)),
  h('label', null, 'Summary', summary),
  h('label', null, 'Other names, comma separated', aliases),
  typesDatalist(),
  h('div', { class: 'buttons' }, h('button', { class: 'btn primary', type: 'submit' }, isNew ? 'Add entity' : 'Save entity'),
    h('button', { class: 'btn', type: 'button', onclick: () => { UI.editing = null; renderPanel(); } }, 'Cancel')));
}

function resultsView(s) {
  const out = [];
  out.push(h('h2', null, s.results.length ? plural(s.results.length, 'match', 'matches') : 'No matches'));
  if (s.error) out.push(h('p', { class: 'note' }, s.error));
  for (const note of s.notes || []) {
    if (note.startsWith('filter ')) continue;
    if (note.startsWith('corrected ')) {
      let fixed = UI.query;
      for (const pair of note.slice('corrected '.length).split(', ')) {
        const [from, to] = pair.split(' → ');
        fixed = fixed.replace(new RegExp(`\\b${from.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\b`, 'i'), to);
      }
      out.push(h('p', { class: 'note' }, 'Showing results for ', h('strong', null, fixed)));
    } else out.push(h('p', { class: 'note' }, note));
  }
  if (s.suggestions && s.suggestions.length) {
    out.push(h('p', null, 'Did you mean ', s.suggestions.map((sg, i) => {
      const to = sg.split(' → ')[1] || sg;
      return [i ? ', ' : '', h('button', { type: 'button', class: 'link', onclick: () => { $('#q').value = UI.query = to; runSearch(); } }, to)];
    }), '?'));
  }
  if (!s.results.length && !(s.suggestions || []).length) {
    out.push(h('p', { class: 'muted' }, UI.mode === 'exact'
      ? 'Exact looks for the literal text. Try All to also match words and meaning.'
      : 'Nothing remembered about this yet.'));
  }
  const list = h('ul', { class: 'list' });
  for (const r of s.results) {
    list.append(h('li', null, h('button', { type: 'button', class: 'result', onclick: () => select(r.id) },
      h('div', { class: 'name' }, r.name),
      h('div', { class: 'line' }, swatch(r.type), r.type, h('code', { class: 'id' }, r.id)),
      r.matched.map((f) => h('blockquote', null, f.text)),
    )));
  }
  out.push(list);
  out.push(h('button', { type: 'button', class: 'btn', onclick: clearSearch }, 'Clear search'));
  return out;
}

function overviewView() {
  const out = [];
  const s = UI.stats;
  if (UI.editing === 'entity:new') {
    out.push(h('h2', null, 'New entity'));
    out.push(entityForm(null));
    return out;
  }
  if (s && s.entities === 0) {
    out.push(h('div', { class: 'empty' },
      h('h2', null, 'Nothing remembered yet'),
      h('p', { class: 'muted' }, 'Agents add to this map as they work. You can also add the first entity yourself.'),
      h('button', { type: 'button', class: 'btn primary', onclick: () => { UI.editing = 'entity:new'; renderPanel(); } }, 'Add entity')));
    return out;
  }
  const folder = s ? s.project.split(/[\\/]/).filter(Boolean).pop() || s.project : 'Project memory';
  out.push(h('h2', null, folder));
  if (s) out.push(h('p', { class: 'muted small path', title: s.db }, 'Memory for ', h('code', { class: 'id' }, s.project)));
  if (s && s.embed && s.embed.state !== 'ready') {
    const why = { loading: 'Meaning search is starting up.', off: 'Meaning search is off; exact and word search work.', failed: 'Meaning search is unavailable: ' + (s.embed.error || '') };
    out.push(h('p', { class: 'note' }, why[s.embed.state] || ''));
  }
  out.push(h('div', { class: 'actions' },
    h('button', { type: 'button', class: 'btn', onclick: () => { UI.editing = 'entity:new'; renderPanel(); } }, 'Add entity')));
  const ov = overviewData;
  if (ov && ov.stale.length) {
    out.push(h('h3', null, 'Worth checking', h('span', { class: 'n' }, ov.stale.length)));
    out.push(h('p', { class: 'muted small' }, 'These facts cite files that changed since they were recorded.'));
    const ul = h('ul', { class: 'list' });
    for (const f of ov.stale) {
      ul.append(h('li', { class: 'fact' },
        h('p', null, f.text),
        h('div', { class: 'meta' },
          entityButton(f.entity, f.name),
          f.source ? h('span', { class: 'source' }, f.source) : null,
          h('span', { class: 'stale-note' }, 'Source changed since',
            h('button', { type: 'button', class: 'link small', onclick: () => act(() => tool('confirm', { fact_ids: [f.id] }), 'Marked as still true') }, 'Still true')))));
    }
    out.push(ul);
  }
  if (ov && ov.recent.length) {
    out.push(h('h3', null, 'Recently changed'));
    const ul = h('ul', { class: 'list' });
    for (const r of ov.recent) {
      ul.append(h('li', { class: 'rel' }, entityButton(r.id, r.name, r.type), h('span', { class: 'verb small when' }, ago(r.updated_at))));
    }
    out.push(ul);
  }
  if (G.total > G.nodes.length && !UI.focus) {
    out.push(h('p', { class: 'muted small more' },
      `The map shows the ${G.nodes.length} most used of ${G.total} entities. Search to bring any of the others in.`));
  }
  return out;
}

let overviewData = null;
/** Full refresh, after edits and live changes: everything, plus the overview lists. */
async function refresh() {
  const [ov] = await Promise.all([api('/api/overview').catch(() => null), refreshCore()]);
  overviewData = ov;
  if (!UI.sel && !UI.search) renderPanel();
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
for (const b of form.querySelectorAll('.modes button')) {
  b.addEventListener('click', () => {
    UI.mode = b.dataset.mode;
    for (const o of form.querySelectorAll('.modes button')) o.setAttribute('aria-checked', String(o === b));
    if (UI.query.trim()) runSearch();
  });
}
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
darkScheme.addEventListener('change', () => { readTheme(); renderLegend(); renderPanel(); dirty = true; });
new ResizeObserver(resize).observe(canvas);
resize();
requestAnimationFrame(frame);
refresh().then(() => { fit(false); poll(); });
setInterval(poll, 2000);
