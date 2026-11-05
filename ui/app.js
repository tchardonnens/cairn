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

async function postAction(name, args) {
  const r = await fetch('/api/action/' + name, {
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

const PALETTE = {
  light: ['#3b82f6', '#f59e0b', '#10b981', '#ec4899', '#8b5cf6', '#06b6d4', '#84cc16', '#f97316', '#6366f1', '#14b8a6', '#ef4444', '#a855f7'],
  dark: ['#60a5fa', '#fbbf24', '#34d399', '#f472b6', '#a78bfa', '#22d3ee', '#a3e635', '#fb923c', '#818cf8', '#2dd4bf', '#f87171', '#c084fc'],
};
let T = {};
function readTheme() {
  const cs = getComputedStyle(document.documentElement);
  const v = (n) => cs.getPropertyValue(n).trim();
  T = {
    mist: v('--mist'), paper: v('--paper'), ink: v('--granite'), slate: v('--slate'),
    edge: v('--edge'), trail: v('--trail'), lichen: v('--lichen'),
    font: v('--font'), palette: darkScheme.matches ? PALETTE.dark : PALETTE.light,
  };
  typeColor.cache = new Map();
  dirty = true;
}

/** Colour per type: stable hash slot, linear probing among the types we know. */
function typeColor(type) {
  if (!typeColor.cache.has(type)) {
    const used = new Set(typeColor.cache.values());
    let i = hash(type) % T.palette.length;
    for (let k = 0; k < T.palette.length && used.has(T.palette[i]); k++) i = (i + 1) % T.palette.length;
    typeColor.cache.set(type, T.palette[i]);
  }
  return typeColor.cache.get(type);
}
typeColor.cache = new Map();

// ------------------------------------------------------------------ state

const G = { nodes: [], edges: [], byId: new Map(), adj: new Map(), alpha: 0, total: 0 };
const V = { x: 0, y: 0, k: 1, w: 0, h: 0, dpr: 1 };
const UI = {
  openFocus: new Set(), // Today rows left open across live re-renders
  sel: null,          // selected entity id
  node: null,         // its details
  hover: null,
  matches: null,      // Set of ids matching the search
  search: null,       // last search response
  query: '',
  focus: null,        // id whose neighborhood is shown, or null for the whole graph
  keep: new Set(),    // ids to keep loaded (search results, selection)
  hidden: new Set(JSON.parse(readSaved('cairn.hidden') || '["issue","pull_request"]')), // hidden types; issues and PRs live on the Timeline
  stats: null,
  version: null,
  editing: null,      // what form is open in the panel
  sections: {},       // open/closed state of collapsible panel sections
  projects: null,     // project entities the map can be narrowed to
  project: readSaved('cairn.project'), // chosen project id, '' for the whole map, null until chosen (then: my view)
  tab: readSaved('cairn.tab') || 'timeline', // 'timeline', 'map' or 'usage'
  timeline: null,     // /api/timeline for the chosen project
  showDone: false,
};

const canvas = $('#graph');
const ctx = canvas.getContext('2d');
let dirty = true;
let refitWhenSettled = false;

// ------------------------------------------------------------------ data

function readSaved(key) {
  try { return localStorage.getItem(key); } catch { return null; }
}

async function loadProjects() {
  try { UI.projects = await api('/api/projects'); } catch { UI.projects = null; return; }
  // The chosen project was renamed away or forgotten: back to the whole map.
  const P = UI.projects;
  // Never chose a view: start on mine when cairn knows who you are.
  if (UI.project == null) UI.project = P.me ? P.mine : '';
  const known = UI.project === P.none ? P.unassigned > 0 : UI.project === P.mine ? !!P.me : P.projects.some((p) => p.id === UI.project);
  if (UI.project && !known) setProject('', false);
}

async function loadGraph() {
  const p = new URLSearchParams();
  if (UI.focus) { p.set('focus', UI.focus); p.set('depth', '2'); }
  else if (UI.project) p.set('project', UI.project);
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
  await loadProjects();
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
  return Math.min(21, 8.5 + 2 * Math.sqrt(n.degree) + Math.min(3, Math.sqrt(n.facts)));
}

// Titles live in map units, like the badges: they scale with zoom, so the layout can
// reserve room for them once and every title fits at any zoom.
const LABEL_SIZE = 12;   // font size at zoom 1
const LABEL_GAP = 4;     // between badge and title
const LABEL_LINE = 15;   // title line height
const MIN_TITLE_PX = 9;  // fitting the view never makes titles smaller than this
const BOX_PAD = 8;       // minimum clear space between two entities' boxes

/** Entities saved without a title carry their id as name ("decision:split-storage"); show it as words. */
function displayName(n) {
  const m = n.name === n.id && /^[a-z_]+:(.+)$/.exec(n.name);
  return m ? m[1].replace(/[-_]+/g, ' ').replace(/^./, (c) => c.toUpperCase()) : n.name;
}

function labelText(n) {
  const name = displayName(n);
  return name.length > 34 ? name.slice(0, 33) + '…' : name;
}

/** Each entity's footprint: its badge plus its title, as a box around (x, y). */
function measure(n) {
  ctx.font = `600 ${LABEL_SIZE}px ${T.font}`;
  const w = ctx.measureText(labelText(n)).width;
  n.hw = Math.max(n.r, w / 2 + 2);             // half width
  n.up = n.r;                                  // extent above the centre
  n.down = n.r + LABEL_GAP + LABEL_LINE;       // extent below (badge, then title)
}

function setGraph(data) {
  const old = G.byId;
  G.total = data.total;
  const nodes = data.nodes.map((n) => {
    const o = old.get(n.id);
    return Object.assign(n, o ? { x: o.x, y: o.y, vx: 0, vy: 0, fx: o.fx, fy: o.fy } : { x: NaN, y: NaN, vx: 0, vy: 0 });
  });
  G.byId = new Map(nodes.map((n) => [n.id, n]));
  G.edges = data.edges
    .filter((e) => G.byId.has(e.src) && G.byId.has(e.dst))
    .map((e) => ({ ...e, s: G.byId.get(e.src), t: G.byId.get(e.dst) }));
  G.adj = new Map(nodes.map((n) => [n.id, new Set()]));
  for (const e of G.edges) { G.adj.get(e.src).add(e.dst); G.adj.get(e.dst).add(e.src); }
  let spiral = 0;
  const fresh = [];
  // Watching a project on a fresh map: start it at the centre with its links in a ring
  // around it, so the layout settles into a star instead of drifting to one side.
  const hubId = UI.projects && UI.project === UI.projects.mine && UI.projects.me ? UI.projects.me.id : UI.project;
  const hub = old.size === 0 && UI.project && !UI.focus ? G.byId.get(hubId) : null;
  if (hub) {
    const ring = nodes.filter((n) => n !== hub);
    hub.x = 0; hub.y = 0;
    ring.forEach((n, i) => {
      const a = (i / ring.length) * Math.PI * 2 + 0.3;
      n.x = Math.cos(a) * 150; n.y = Math.sin(a) * 150;
    });
  }
  for (const n of nodes) {
    n.r = radius(n);
    measure(n);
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
      settleOverlaps();
      fit(false);
    }
    if (reduceMotion.matches) { while (G.alpha > 0) tick(); if (firstLoad) { refitWhenSettled = false; fit(false); } }
  }
  dirty = true;
}

function tick() {
  // Hidden types take no part in the layout, so they leave no holes or tangles behind.
  const N = G.nodes.filter(visible), a = G.alpha;
  const gy = 3 * Math.min(2, Math.max(0.6, (V.w || 1) / (V.h || 1)));
  for (let i = 0; i < N.length; i++) {
    const p = N[i];
    for (let j = i + 1; j < N.length; j++) {
      const q = N[j];
      let dx = q.x - p.x, dy = q.y - p.y, d2 = dx * dx + dy * dy;
      if (d2 > 250000) continue;
      if (d2 < 1) { dx = rand(p.id + q.id) - 0.5; dy = rand(q.id + p.id) - 0.5; d2 = 1; }
      const d = Math.sqrt(d2);
      const f = (1100 / d2) * a;
      const fx = (dx / d) * f, fy = (dy / d) * f;
      p.vx -= fx; p.vy -= fy; q.vx += fx; q.vy += fy;
    }
  }
  separate(0.6);
  for (const e of G.edges) {
    if (!visible(e.s) || !visible(e.t)) continue;
    const p = e.s, q = e.t;
    const dx = q.x - p.x, dy = q.y - p.y, d = Math.hypot(dx, dy) || 1;
    const f = (d - (44 + p.r + q.r)) * 0.035 * a;
    const fx = (dx / d) * f, fy = (dy / d) * f;
    p.vx += fx; p.vy += fy; q.vx -= fx; q.vy -= fy;
  }
  for (const n of N) {
    // Titles are wide and short, so overlaps mostly push entities apart vertically. Pull
    // harder vertically, scaled to the view's shape, so the map spreads out sideways.
    n.vx -= n.x * 0.008 * a; n.vy -= n.y * 0.008 * gy * a;
    if (n.fx != null) { n.x = n.fx; n.y = n.fy; n.vx = n.vy = 0; continue; }
    n.vx *= 0.62; n.vy *= 0.62;
    n.x += n.vx; n.y += n.vy;
  }
  G.alpha *= 0.982;
  if (G.alpha < 0.008) {
    G.alpha = 0;
    settleOverlaps(); // leave no title overlapping
  }
}

/** Separate until no boxes overlap (bounded: a held entity can make it impossible). */
function settleOverlaps() {
  for (let i = 0; i < 400 && separate(1) > 0; i++);
}

/**
 * Push apart every pair of entities whose boxes (badge plus title, plus padding)
 * overlap, along the axis where they overlap least. A held (dragged) entity stays put
 * and the other one moves the whole way. Returns how many pairs overlapped.
 */
function separate(strength) {
  const N = G.nodes.filter(visible);
  let overlaps = 0;
  for (let i = 0; i < N.length; i++) {
    const p = N[i];
    for (let j = i + 1; j < N.length; j++) {
      const q = N[j];
      const ox = Math.min(p.x + p.hw, q.x + q.hw) - Math.max(p.x - p.hw, q.x - q.hw) + BOX_PAD;
      if (ox <= 0) continue;
      const oy = Math.min(p.y + p.down, q.y + q.down) - Math.max(p.y - p.up, q.y - q.up) + BOX_PAD;
      if (oy <= 0) continue;
      overlaps++;
      const pFixed = p.fx != null, qFixed = q.fx != null;
      if (pFixed && qFixed) continue;
      const share = pFixed || qFixed ? 1 : 0.5;
      // Compare box centres, not node centres: titles hang below the badges.
      const pc = p.y + (p.down - p.up) / 2, qc = q.y + (q.down - q.up) / 2;
      let mx = 0, my = 0;
      if (ox < oy) mx = (p.x < q.x || (p.x === q.x && p.id < q.id) ? -1 : 1) * ox * strength;
      else my = (pc < qc || (pc === qc && p.id < q.id) ? -1 : 1) * oy * strength;
      if (!pFixed) { p.x += mx * share; p.y += my * share; }
      if (!qFixed) { q.x -= mx * share; q.y -= my * share; }
    }
  }
  return overlaps;
}

// ------------------------------------------------------------------ view

function resize() {
  const r = canvas.getBoundingClientRect();
  V.w = r.width; V.h = r.height; V.dpr = window.devicePixelRatio || 1;
  canvas.width = Math.round(V.w * V.dpr);
  canvas.height = Math.round(V.h * V.dpr);
  dirty = true;
  if (!userMoved && G.nodes.length) fit(false);
}

let userMoved = false;

const toScreen = (x, y) => [(x - V.x) * V.k + V.w / 2, (y - V.y) * V.k + V.h / 2];
const toWorld = (sx, sy) => [(sx - V.w / 2) / V.k + V.x, (sy - V.h / 2) / V.k + V.y];
const visible = (n) => !UI.hidden.has(n.type) || n.id === UI.sel;

function fit(animate = true) {
  const ns = G.nodes.filter(visible);
  if (!ns.length || !V.w) return;
  let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
  for (const n of ns) { x0 = Math.min(x0, n.x - n.hw); y0 = Math.min(y0, n.y - n.up - 8); x1 = Math.max(x1, n.x + n.hw); y1 = Math.max(y1, n.y + n.down); }
  const top = 56, bottom = 96, side = 40;
  // Fit everything, but never so small that titles become unreadable: past that point,
  // stay readable and centred, and let the person pan to the rest.
  const kRead = MIN_TITLE_PX / LABEL_SIZE;
  const k = Math.max(kRead, Math.min(2, (V.w - 2 * side) / Math.max(1, x1 - x0), (V.h - top - bottom) / Math.max(1, y1 - y0)));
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

// Icons: 24×24 line drawings, 2-unit stroke, round caps. Drawn by hand for cairn so the
// page needs nothing from the network; the same paths render on the map (Path2D) and in
// the panel (inline SVG).
const ICONS = {
  database: ['M4 6a8 3 0 1 0 16 0a8 3 0 1 0 -16 0', 'M4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6', 'M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3'],
  table: ['M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z', 'M3 9h18', 'M3 15h18', 'M10 9v12'],
  service: ['M4 3.5h16a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-5a1 1 0 0 1 1-1z', 'M4 13.5h16a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-5a1 1 0 0 1 1-1z', 'M7 7h.01', 'M7 17h.01', 'M11 7h6', 'M11 17h6'],
  endpoint: ['M9 2v5', 'M15 2v5', 'M6 7h12v4a6 6 0 0 1-12 0z', 'M12 17v5'],
  module: ['M12 2.5l8.5 4.75v9.5L12 21.5l-8.5-4.75v-9.5z', 'M3.5 7.25L12 12l8.5-4.75', 'M12 12v9.5'],
  package: ['M3 4h18v4H3z', 'M4.5 8h15v11a1.5 1.5 0 0 1-1.5 1.5H6A1.5 1.5 0 0 1 4.5 19z', 'M10 12h4'],
  file: ['M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z', 'M14 3v5h5', 'M9 13h6', 'M9 17h6'],
  code: ['M8 7l-5 5 5 5', 'M16 7l5 5-5 5', 'M13.5 4l-3 16'],
  person: ['M12 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8z', 'M4 21c0-4.2 3.6-7 8-7s8 2.8 8 7'],
  team: ['M9 10.5a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7z', 'M2 20.5c0-3.6 3.1-6 7-6s7 2.4 7 6', 'M16 3.7a3.5 3.5 0 0 1 0 6.6', 'M18.5 14.8c2.1.8 3.5 2.9 3.5 5.7'],
  decision: ['M12 2.5v19', 'M12 5h6.5l2.5 2.5-2.5 2.5H12', 'M12 12.5H5.5L3 15l2.5 2.5H12'],
  convention: ['M10 6h10', 'M10 12h10', 'M10 18h10', 'M3.5 6l1.5 1.5L7.5 5', 'M3.5 12l1.5 1.5 2.5-2.5', 'M3.5 18l1.5 1.5 2.5-2.5'],
  concept: ['M9 18h6', 'M10 21h4', 'M12 3a6 6 0 0 0-3.6 10.8c.7.6 1.1 1.4 1.1 2.2v.5h5V16c0-.8.4-1.6 1.1-2.2A6 6 0 0 0 12 3z'],
  queue: ['M3 6.5h12', 'M3 12h12', 'M3 17.5h12', 'M18 8.5l3.5 3.5-3.5 3.5'],
  external: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M3 12h18', 'M12 3c2.5 2.5 3.8 5.5 3.8 9s-1.3 6.5-3.8 9c-2.5-2.5-3.8-5.5-3.8-9S9.5 5.5 12 3z'],
  config: ['M4 6h9', 'M17 6h3', 'M15 4v4', 'M4 12h3', 'M11 12h9', 'M9 10v4', 'M4 18h11', 'M19 18h1', 'M17 16v4'],
  job: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M12 7v5l3.5 2'],
  test: ['M9 3h6', 'M10 3v6.5l-5.6 9.4A1.4 1.4 0 0 0 5.6 21h12.8a1.4 1.4 0 0 0 1.2-2.1L14 9.5V3', 'M7.5 15h9'],
  warning: ['M12 3.5L2.5 20.5h19z', 'M12 10v4.5', 'M12 17.5h.01'],
  doc: ['M4 19V5a2 2 0 0 1 2-2h14v15H6a2 2 0 0 0-2 2 2 2 0 0 0 2 2h14v-4', 'M8 7.5h8'],
  folder: ['M3 7a2 2 0 0 1 2-2h4.5l2 2.5H19a2 2 0 0 1 2 2V18a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z'],
  key: ['M8 21a4.5 4.5 0 1 0 0-9 4.5 4.5 0 0 0 0 9z', 'M11.2 13.3L20.5 4', 'M17 7.5l2.5 2.5', 'M14.5 10l2 2'],
  shield: ['M12 3l8 3v6c0 4.6-3.4 8.3-8 9.2-4.6-.9-8-4.6-8-9.2V6z', 'M9 12l2 2 4-4'],
  chart: ['M3 21h18', 'M6 21v-7', 'M11 21V5', 'M16 21v-10', 'M21 21V9'],
  ui: ['M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z', 'M3 8.5h18', 'M7 5.8h.01', 'M10 5.8h.01'],
  pr: ['M6 9a3 3 0 1 0 0-6 3 3 0 0 0 0 6z', 'M6 9v12', 'M18 21a3 3 0 1 0 0-6 3 3 0 0 0 0 6z', 'M18 15V8a2 2 0 0 0-2-2h-4', 'M14.5 3.5L12 6l2.5 2.5'],
  thing: ['M12 20a8 8 0 1 0 0-16 8 8 0 0 0 0 16z', 'M12 12h.01'],
};

// Words that pick each icon. Matching tries the whole type, then each word in it,
// then words that merely contain a keyword ("microservice"), first match wins.
const ICON_WORDS = [
  ['pr', 'pull_request pullrequest pr mr merge_request change_request changeset patchset'],
  ['endpoint', 'endpoint api route interface integration webhook rpc grpc graphql'],
  ['database', 'database db datastore store storage cache redis postgres postgresql mysql sqlite mongo sql bucket warehouse'],
  ['table', 'table schema model entity collection record dataset column'],
  ['service', 'service svc server backend microservice daemon worker app application system host cluster node'],
  ['package', 'package library lib crate dependency dep sdk framework gem npm module_dependency vendor_lib'],
  ['module', 'module component subsystem layer unit plugin extension'],
  ['file', 'file path script source asset'],
  ['code', 'function method class struct trait type code symbol fn handler hook enum interface_type'],
  ['team', 'team org organization organisation group squad department'],
  ['person', 'person user owner author contact people human customer member maintainer reviewer'],
  ['decision', 'decision adr choice tradeoff trade_off'],
  ['convention', 'convention rule policy guideline standard practice pattern checklist process style'],
  ['concept', 'concept idea term glossary definition principle insight note topic theme'],
  ['queue', 'queue stream event message channel bus pubsub kafka sqs topic_queue'],
  ['external', 'external vendor provider third_party thirdparty saas partner website url link integration_partner'],
  ['config', 'config configuration setting settings env environment flag feature_flag variable parameter option'],
  ['job', 'job task cron schedule scheduler timer batch workflow pipeline migration'],
  ['test', 'test tests testing experiment benchmark eval evaluation fixture'],
  ['warning', 'bug issue incident gotcha problem error risk warning alert caveat pitfall todo'],
  ['doc', 'doc docs document documentation spec specification rfc readme guide runbook article manual'],
  ['folder', 'project repo repository folder directory dir monorepo workspace codebase'],
  ['key', 'secret credential key token password certificate cert apikey api_key'],
  ['shield', 'security permission role auth authn authz acl access threat'],
  ['chart', 'metric kpi dashboard monitor monitoring measure stat stats slo sla'],
  ['ui', 'ui screen page view frontend feature window dialog form'],
];
const ICON_INDEX = new Map();
for (const [icon, words] of ICON_WORDS) for (const w of words.split(' ')) if (!ICON_INDEX.has(w)) ICON_INDEX.set(w, icon);

function iconFor(type) {
  if (iconFor.cache.has(type)) return iconFor.cache.get(type);
  const t = String(type || '').toLowerCase().trim();
  const words = t.split(/[^a-z0-9]+/).filter(Boolean);
  let icon = ICON_INDEX.get(t.replace(/[^a-z0-9]+/g, '_'))
    || words.map((w) => ICON_INDEX.get(w) || ICON_INDEX.get(w.replace(/s$/, ''))).find(Boolean);
  if (!icon) {
    outer: for (const [name, ws] of ICON_WORDS) for (const w of ws.split(' ')) if (w.length >= 4 && t.includes(w)) { icon = name; break outer; }
  }
  icon = icon || 'thing';
  iconFor.cache.set(type, icon);
  return icon;
}
iconFor.cache = new Map();

const PATHS = new Map(); // icon name -> Path2D[]
function iconPaths(name) {
  if (!PATHS.has(name)) PATHS.set(name, ICONS[name].map((d) => new Path2D(d)));
  return PATHS.get(name);
}

/** Inline SVG icon for the panel and legend, coloured like the type. */
function iconEl(type, size = 16) {
  const NS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', size);
  svg.setAttribute('height', size);
  svg.setAttribute('class', 'ticon');
  svg.setAttribute('aria-hidden', 'true');
  svg.style.color = shade(typeColor(type), T.ink, 0.35);
  for (const d of ICONS[iconFor(type)]) {
    const p = document.createElementNS(NS, 'path');
    p.setAttribute('d', d);
    svg.append(p);
  }
  return svg;
}

/** Mix two #rrggbb colours: t = 0 gives a, t = 1 gives b. */
function shade(a, b, t) {
  const pa = parseInt(a.slice(1), 16), pb = parseInt(b.slice(1), 16);
  const ch = (p, sh) => (p >> sh) & 255;
  const mix = (sh) => Math.round(ch(pa, sh) + (ch(pb, sh) - ch(pa, sh)) * t);
  return '#' + ((mix(16) << 16) | (mix(8) << 8) | mix(0)).toString(16).padStart(6, '0');
}

const PIN = new Path2D('M12 2a7 7 0 0 0-7 7c0 5.2 7 13 7 13s7-7.8 7-13a7 7 0 0 0-7-7z');

function draw() {
  const c = ctx;
  c.setTransform(V.dpr, 0, 0, V.dpr, 0, 0);
  c.clearRect(0, 0, V.w, V.h);

  const sel = UI.sel && G.byId.has(UI.sel) ? UI.sel : null;
  const near = sel ? G.adj.get(sel) : null;
  const m = UI.matches;
  const faded = (n) => (m && !m.has(n.id)) || (sel && n.id !== sel && !near.has(n.id));

  c.save();
  c.translate(V.w / 2, V.h / 2);
  c.scale(V.k, V.k);
  c.translate(-V.x, -V.y);

  // Trails between entities.
  for (const e of G.edges) {
    if (!visible(e.s) || !visible(e.t)) continue;
    const on = sel && (e.src === sel || e.dst === sel);
    const dim = (m && !(m.has(e.src) && m.has(e.dst))) || (sel && !on);
    c.globalAlpha = dim ? 0.12 : on ? 0.95 : 0.4;
    c.strokeStyle = e.stale ? T.lichen : on ? T.trail : T.edge;
    c.lineWidth = (on ? 2 : 1) / Math.sqrt(V.k);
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

  // Entities: a tinted badge in the type's colour, its icon drawn on top.
  for (const n of G.nodes) {
    if (!visible(n)) continue;
    const alpha = faded(n) ? 0.22 : 1;
    const color = typeColor(n.type);
    c.globalAlpha = alpha;
    if (n.id === sel) {
      c.beginPath(); c.arc(n.x, n.y, n.r + 5 / V.k, 0, Math.PI * 2);
      c.strokeStyle = T.trail; c.lineWidth = 2.5 / V.k; c.stroke();
    }
    c.beginPath(); c.arc(n.x, n.y, n.r, 0, Math.PI * 2);
    c.fillStyle = shade(color, T.mist, 0.62);
    c.fill();
    c.strokeStyle = color; c.lineWidth = Math.max(1.4, n.r * 0.11); c.stroke();
    const size = n.r * 1.15, k = size / 24;
    c.save();
    c.translate(n.x - size / 2, n.y - size / 2);
    c.scale(k, k);
    c.strokeStyle = shade(color, T.ink, 0.5);
    c.lineWidth = 2.2;
    c.lineCap = 'round'; c.lineJoin = 'round';
    for (const p of iconPaths(iconFor(n.type))) c.stroke(p);
    c.restore();
    if (n.stale) { // facts whose cited source changed: a lichen dot, top left
      c.beginPath(); c.arc(n.x - n.r * 0.72, n.y - n.r * 0.72, Math.max(3.2, n.r * 0.26), 0, Math.PI * 2);
      c.fillStyle = T.lichen; c.fill();
      c.strokeStyle = T.mist; c.lineWidth = 1.5; c.stroke();
    }
    if (n.pinned) { // a map pin, top right
      const ps = Math.max(9, n.r * 0.7), pk = ps / 24;
      c.save();
      c.translate(n.x + n.r * 0.55 - ps / 2, n.y - n.r * 0.95 - ps / 2);
      c.scale(pk, pk);
      c.fillStyle = T.ink; c.fill(PIN);
      c.strokeStyle = T.mist; c.lineWidth = 2.5; c.stroke(PIN);
      c.beginPath(); c.arc(12, 9, 2.6, 0, Math.PI * 2); c.fillStyle = T.mist; c.fill();
      c.restore();
    }
  }
  c.restore();
  c.globalAlpha = 1;

  drawLabels(sel, near, faded);
}

let labelsDrawn = 0; // for tests and debugging

function drawLabels(sel, near, faded) {
  const c = ctx;
  // Titles scale with the map, so the room the layout reserved for them always fits.
  // Zoomed out too far to read, only the entities that matter right now keep a title.
  const px = Math.min(14, LABEL_SIZE * V.k); // capped: smaller than the reserved room is fine
  const readable = px >= 6.5;
  const want = [];
  for (const n of G.nodes) {
    if (!visible(n)) continue;
    let p = 0;
    if (n.id === sel) p = 6;
    else if (n.id === UI.hover) p = 5;
    else if (UI.matches && UI.matches.has(n.id)) p = 4;
    else if (near && near.has(n.id)) p = 3;
    else if (n.pinned) p = 2;
    else if (n.type === 'project' || G.adj.get(n.id).size >= 6) p = 1; // hubs keep a title zoomed out
    if (!readable && p < 1) continue;
    want.push([p, n]);
  }
  want.sort((a, b) => b[0] - a[0]);
  const boxes = [];
  c.textAlign = 'center';
  c.textBaseline = 'top';
  c.lineJoin = 'round';
  labelsDrawn = 0;
  for (const [p, n] of want) {
    const [sx, sy] = toScreen(n.x, n.y);
    if (sx < -200 || sx > V.w + 200 || sy < -60 || sy > V.h + 60) continue;
    const size = readable ? px : 11;
    c.font = `${p >= 5 ? 600 : 400} ${size}px ${T.font}`;
    const text = labelText(n);
    const w = c.measureText(text).width;
    const y = sy + (n.r + LABEL_GAP) * V.k;
    const box = [sx - w / 2 - 3, y - 1, sx + w / 2 + 3, y + size + 2];
    // The layout keeps readable titles apart; tiny fallback titles may still collide.
    if (!readable && p < 5 && boxes.some((b) => box[0] < b[2] && box[2] > b[0] && box[1] < b[3] && box[3] > b[1])) continue;
    boxes.push(box);
    labelsDrawn++;
    c.globalAlpha = faded(n) && p < 3 ? 0.35 : 1;
    c.strokeStyle = T.mist; c.lineWidth = Math.max(2.5, size * 0.32); c.strokeText(text, sx, y);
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
      const hw = c.measureText(text).width / 2 + 5, box = [mx - hw, my - 9, mx + hw, my + 9];
      if (boxes.some((b) => box[0] < b[2] && box[2] > b[0] && box[1] < b[3] && box[3] > b[1])) continue; // titles win over verbs
      boxes.push(box);
      c.globalAlpha = 1;
      c.fillStyle = T.mist; c.beginPath(); c.roundRect(box[0], box[1], hw * 2, 18, 9); c.fill();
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
    const p = new URLSearchParams({ q, limit: '25' });
    try {
      UI.search = await api('/api/search?' + p);
    } catch (e) {
      UI.search = { results: [], notes: [], error: e.message };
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
      onclick: () => {
        if (shown) UI.hidden.add(t.type); else UI.hidden.delete(t.type);
        try { localStorage.setItem('cairn.hidden', JSON.stringify([...UI.hidden])); } catch { /* storage unavailable */ }
        G.alpha = Math.max(G.alpha, 0.5); refitWhenSettled = !UI.sel; // re-lay out without the hidden type
        renderLegend(); dirty = true;
      },
    }, iconEl(t.type), t.type, h('span', { class: 'count' }, t.count)));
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

// ------------------------------------------------------------------ external links

/** Platform logos (Simple Icons, CC0), matched on the link's host. */
const BRANDS = [
  [/(^|\.)github\.com$/i, { name: 'GitHub', color: null, d: 'M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12' }],
  [/(^|\.)linear\.app$/i, { name: 'Linear', color: '#5e6ad2', d: 'M2.886 4.18A11.982 11.982 0 0 1 11.99 0C18.624 0 24 5.376 24 12.009c0 3.64-1.62 6.903-4.18 9.105L2.887 4.18ZM1.817 5.626l16.556 16.556c-.524.33-1.075.62-1.65.866L.951 7.277c.247-.575.537-1.126.866-1.65ZM.322 9.163l14.515 14.515c-.71.172-1.443.282-2.195.322L0 11.358a12 12 0 0 1 .322-2.195Zm-.17 4.862 9.823 9.824a12.02 12.02 0 0 1-9.824-9.824Z' }],
  [/(^|\.)notion\.(so|com|site)$/i, { name: 'Notion', color: null, d: 'M4.459 4.208c.746.606 1.026.56 2.428.466l13.215-.793c.28 0 .047-.28-.046-.326L17.86 1.968c-.42-.326-.981-.7-2.055-.607L3.01 2.295c-.466.046-.56.28-.374.466zm.793 3.08v13.904c0 .747.373 1.027 1.214.98l14.523-.84c.841-.046.935-.56.935-1.167V6.354c0-.606-.233-.933-.748-.887l-15.177.887c-.56.047-.747.327-.747.933zm14.337.745c.093.42 0 .84-.42.888l-.7.14v10.264c-.608.327-1.168.514-1.635.514-.748 0-.935-.234-1.495-.933l-4.577-7.186v6.952L12.21 19s0 .84-1.168.84l-3.222.186c-.093-.186 0-.653.327-.746l.84-.233V9.854L7.822 9.76c-.094-.42.14-1.026.793-1.073l3.456-.233 4.764 7.279v-6.44l-1.215-.139c-.093-.514.28-.887.747-.933zM1.936 1.035l13.31-.98c1.634-.14 2.055-.047 3.082.7l4.249 2.986c.7.513.934.653.934 1.213v16.378c0 1.026-.373 1.634-1.68 1.726l-15.458.934c-.98.047-1.448-.093-1.962-.747l-3.129-4.06c-.56-.747-.793-1.306-.793-1.96V2.667c0-.839.374-1.54 1.447-1.632z' }],
  [/(^|\.)slack\.com$/i, { name: 'Slack', color: '#e01e5a', d: 'M5.042 15.165a2.528 2.528 0 0 1-2.52 2.523A2.528 2.528 0 0 1 0 15.165a2.527 2.527 0 0 1 2.522-2.52h2.52v2.52zM6.313 15.165a2.527 2.527 0 0 1 2.521-2.52 2.527 2.527 0 0 1 2.521 2.52v6.313A2.528 2.528 0 0 1 8.834 24a2.528 2.528 0 0 1-2.521-2.522v-6.313zM8.834 5.042a2.528 2.528 0 0 1-2.521-2.52A2.528 2.528 0 0 1 8.834 0a2.528 2.528 0 0 1 2.521 2.522v2.52H8.834zM8.834 6.313a2.528 2.528 0 0 1 2.521 2.521 2.528 2.528 0 0 1-2.521 2.521H2.522A2.528 2.528 0 0 1 0 8.834a2.528 2.528 0 0 1 2.522-2.521h6.312zM18.956 8.834a2.528 2.528 0 0 1 2.522-2.521A2.528 2.528 0 0 1 24 8.834a2.528 2.528 0 0 1-2.522 2.521h-2.522V8.834zM17.688 8.834a2.528 2.528 0 0 1-2.523 2.521 2.527 2.527 0 0 1-2.52-2.521V2.522A2.527 2.527 0 0 1 15.165 0a2.528 2.528 0 0 1 2.523 2.522v6.312zM15.165 18.956a2.528 2.528 0 0 1 2.523 2.522A2.528 2.528 0 0 1 15.165 24a2.527 2.527 0 0 1-2.52-2.522v-2.522h2.52zM15.165 17.688a2.527 2.527 0 0 1-2.52-2.523 2.526 2.526 0 0 1 2.52-2.52h6.313A2.527 2.527 0 0 1 24 15.165a2.528 2.528 0 0 1-2.522 2.523h-6.313z' }],
  [/grafana/i, { name: 'Grafana', color: '#f46800', d: 'M23.02 10.59a8.578 8.578 0 0 0-.862-3.034 8.911 8.911 0 0 0-1.789-2.445c.337-1.342-.413-2.505-.413-2.505-1.292-.08-2.113.4-2.416.62-.052-.02-.102-.044-.154-.064-.22-.089-.446-.172-.677-.247-.231-.073-.47-.14-.711-.197a9.867 9.867 0 0 0-.875-.161C14.557.753 12.94 0 12.94 0c-1.804 1.145-2.147 2.744-2.147 2.744l-.018.093c-.098.029-.2.057-.298.088-.138.042-.275.094-.413.143-.138.055-.275.107-.41.166a8.869 8.869 0 0 0-1.557.87l-.063-.029c-2.497-.955-4.716.195-4.716.195-.203 2.658.996 4.33 1.235 4.636a11.608 11.608 0 0 0-.607 2.635C1.636 12.677.953 15.014.953 15.014c1.926 2.214 4.171 2.351 4.171 2.351.003-.002.006-.002.006-.005.285.509.615.994.986 1.446.156.19.32.371.488.548-.704 2.009.099 3.68.099 3.68 2.144.08 3.553-.937 3.849-1.173a9.784 9.784 0 0 0 3.164.501h.08l.055-.003.107-.002.103-.005.003.002c1.01 1.44 2.788 1.646 2.788 1.646 1.264-1.332 1.337-2.653 1.337-2.94v-.058c0-.02-.003-.039-.003-.06.265-.187.52-.387.758-.6a7.875 7.875 0 0 0 1.415-1.7c1.43.083 2.437-.885 2.437-.885-.236-1.49-1.085-2.216-1.264-2.354l-.018-.013-.016-.013a.217.217 0 0 1-.031-.02c.008-.092.016-.18.02-.27.011-.162.016-.323.016-.48v-.253l-.005-.098-.008-.135a1.891 1.891 0 0 0-.01-.13c-.003-.042-.008-.083-.013-.125l-.016-.124-.018-.122a6.215 6.215 0 0 0-2.032-3.73 6.015 6.015 0 0 0-3.222-1.46 6.292 6.292 0 0 0-.85-.048l-.107.002h-.063l-.044.003-.104.008a4.777 4.777 0 0 0-3.335 1.695c-.332.4-.592.84-.768 1.297a4.594 4.594 0 0 0-.312 1.817l.003.091c.005.055.007.11.013.164a3.615 3.615 0 0 0 .698 1.82 3.53 3.53 0 0 0 1.827 1.282c.33.098.66.14.971.137.039 0 .078 0 .114-.002l.063-.003c.02 0 .041-.003.062-.003.034-.002.065-.007.099-.01.007 0 .018-.003.028-.003l.031-.005.06-.008a1.18 1.18 0 0 0 .112-.02c.036-.008.072-.013.109-.024a2.634 2.634 0 0 0 .914-.415c.028-.02.056-.041.085-.065a.248.248 0 0 0 .039-.35.244.244 0 0 0-.309-.06l-.078.042c-.09.044-.184.083-.283.116a2.476 2.476 0 0 1-.475.096c-.028.003-.054.006-.083.006l-.083.002c-.026 0-.054 0-.08-.002l-.102-.006h-.012l-.024.006c-.016-.003-.031-.003-.044-.006-.031-.002-.06-.007-.091-.01a2.59 2.59 0 0 1-.724-.213 2.557 2.557 0 0 1-.667-.438 2.52 2.52 0 0 1-.805-1.475 2.306 2.306 0 0 1-.029-.444l.006-.122v-.023l.002-.031c.003-.021.003-.04.005-.06a3.163 3.163 0 0 1 1.352-2.29 3.12 3.12 0 0 1 .937-.43 2.946 2.946 0 0 1 .776-.101h.06l.07.002.045.003h.026l.07.005a4.041 4.041 0 0 1 1.635.49 3.94 3.94 0 0 1 1.602 1.662 3.77 3.77 0 0 1 .397 1.414l.005.076.003.075c.002.026.002.05.002.075 0 .024.003.052 0 .07v.065l-.002.073-.008.174a6.195 6.195 0 0 1-.08.639 5.1 5.1 0 0 1-.267.927 5.31 5.31 0 0 1-.624 1.13 5.052 5.052 0 0 1-3.237 2.014 4.82 4.82 0 0 1-.649.066l-.039.003h-.287a6.607 6.607 0 0 1-1.716-.265 6.776 6.776 0 0 1-3.4-2.274 6.75 6.75 0 0 1-.746-1.15 6.616 6.616 0 0 1-.714-2.596l-.005-.083-.002-.02v-.056l-.003-.073v-.096l-.003-.104v-.07l.003-.163c.008-.22.026-.45.054-.678a8.707 8.707 0 0 1 .28-1.355c.128-.444.286-.872.473-1.277a7.04 7.04 0 0 1 1.456-2.1 5.925 5.925 0 0 1 .953-.763c.169-.111.343-.213.524-.306.089-.05.182-.091.273-.135.047-.02.093-.042.138-.062a7.177 7.177 0 0 1 .714-.267l.145-.045c.049-.015.098-.026.148-.041.098-.029.197-.052.296-.076.049-.013.1-.02.15-.033l.15-.032.151-.028.076-.013.075-.01.153-.024c.057-.01.114-.013.171-.023l.169-.021c.036-.003.073-.008.106-.01l.073-.008.036-.003.042-.002c.057-.003.114-.008.171-.01l.086-.006h.023l.037-.003.145-.007a7.999 7.999 0 0 1 1.708.125 7.917 7.917 0 0 1 2.048.68 8.253 8.253 0 0 1 1.672 1.09l.09.077.089.078c.06.052.114.107.171.159.057.052.112.106.166.16.052.055.107.107.159.164a8.671 8.671 0 0 1 1.41 1.978c.012.026.028.052.04.078l.04.078.075.156c.023.051.05.1.07.153l.065.15a8.848 8.848 0 0 1 .45 1.34.19.19 0 0 0 .201.142.186.186 0 0 0 .172-.184c.01-.246.002-.532-.024-.856z' }],
  [/(^|\.)(drive|docs)\.google\.com$/i, { name: 'Google Drive', color: '#4285f4', d: 'M12.01 1.485c-2.082 0-3.754.02-3.743.047.01.02 1.708 3.001 3.774 6.62l3.76 6.574h3.76c2.081 0 3.753-.02 3.742-.047-.005-.02-1.708-3.001-3.775-6.62l-3.76-6.574zm-4.76 1.73a789.828 789.861 0 0 0-3.63 6.319L0 15.868l1.89 3.298 1.885 3.297 3.62-6.335 3.618-6.33-1.88-3.287C8.1 4.704 7.255 3.22 7.25 3.214zm2.259 12.653-.203.348c-.114.198-.96 1.672-1.88 3.287a423.93 423.948 0 0 1-1.698 2.97c-.01.026 3.24.042 7.222.042h7.244l1.796-3.157c.992-1.734 1.85-3.23 1.906-3.323l.104-.167h-7.249z' }],
  [/(^|\.)buildkite\.com$/i, { name: 'Buildkite', color: '#14cc80', d: 'M23.613 8.143l-7.668-3.856v7.712l7.668-3.855zM8.166 15.857V8.143L.387 4.287V12l7.78 3.857zM.183 3.958a.382.382 0 01.377-.017l7.606 3.771 7.607-3.771a.386.386 0 01.346 0l7.668 3.857a.386.386 0 01.213.345v7.71a.388.388 0 01-.213.346l-7.668 3.86a.389.389 0 01-.562-.345v-7.09l-7.219 3.58a.392.392 0 01-.344 0L.215 12.346A.387.387 0 010 12V4.287a.385.385 0 01.183-.329z' }],
  [/(^|\.)sentry\.io$/i, { name: 'Sentry', color: null, d: 'M13.91 2.505c-.873-1.448-2.972-1.448-3.844 0L6.904 7.92a15.478 15.478 0 0 1 8.53 12.811h-2.221A13.301 13.301 0 0 0 5.784 9.814l-2.926 5.06a7.65 7.65 0 0 1 4.435 5.848H2.194a.365.365 0 0 1-.298-.534l1.413-2.402a5.16 5.16 0 0 0-1.614-.913L.296 19.275a2.182 2.182 0 0 0 .812 2.999 2.24 2.24 0 0 0 1.086.288h6.983a9.322 9.322 0 0 0-3.845-8.318l1.11-1.922a11.47 11.47 0 0 1 4.95 10.24h5.915a17.242 17.242 0 0 0-7.885-15.28l2.244-3.845a.37.37 0 0 1 .504-.13c.255.14 9.75 16.708 9.928 16.9a.365.365 0 0 1-.327.543h-2.287c.029.612.029 1.223 0 1.831h2.297a2.206 2.206 0 0 0 1.922-3.31z' }],
  [/(^|\.)figma\.com$/i, { name: 'Figma', color: '#f24e1e', d: 'M15.852 8.981h-4.588V0h4.588c2.476 0 4.49 2.014 4.49 4.49s-2.014 4.491-4.49 4.491zM12.735 7.51h3.117c1.665 0 3.019-1.355 3.019-3.019s-1.355-3.019-3.019-3.019h-3.117V7.51zm0 1.471H8.148c-2.476 0-4.49-2.014-4.49-4.49S5.672 0 8.148 0h4.588v8.981zm-4.587-7.51c-1.665 0-3.019 1.355-3.019 3.019s1.354 3.02 3.019 3.02h3.117V1.471H8.148zm4.587 15.019H8.148c-2.476 0-4.49-2.014-4.49-4.49s2.014-4.49 4.49-4.49h4.588v8.98zM8.148 8.981c-1.665 0-3.019 1.355-3.019 3.019s1.355 3.019 3.019 3.019h3.117V8.981H8.148zM8.172 24c-2.489 0-4.515-2.014-4.515-4.49s2.014-4.49 4.49-4.49h4.588v4.441c0 2.503-2.047 4.539-4.563 4.539zm-.024-7.51a3.023 3.023 0 0 0-3.019 3.019c0 1.665 1.365 3.019 3.044 3.019 1.705 0 3.093-1.376 3.093-3.068v-2.97H8.148zm7.704 0h-.098c-2.476 0-4.49-2.014-4.49-4.49s2.014-4.49 4.49-4.49h.098c2.476 0 4.49 2.014 4.49 4.49s-2.014 4.49-4.49 4.49zm-.097-7.509c-1.665 0-3.019 1.355-3.019 3.019s1.355 3.019 3.019 3.019h.098c1.665 0 3.019-1.355 3.019-3.019s-1.355-3.019-3.019-3.019h-.098z' }],
  [/(^|\.)atlassian\.net$|jira/i, { name: 'Jira', color: '#2684ff', d: 'M11.571 11.513H0a5.218 5.218 0 0 0 5.232 5.215h2.13v2.057A5.215 5.215 0 0 0 12.575 24V12.518a1.005 1.005 0 0 0-1.005-1.005zm5.723-5.756H5.736a5.215 5.215 0 0 0 5.215 5.214h2.129v2.058a5.218 5.218 0 0 0 5.215 5.214V6.758a1.001 1.001 0 0 0-1.001-1.001zM23.013 0H11.455a5.215 5.215 0 0 0 5.215 5.215h2.129v2.057A5.215 5.215 0 0 0 24 12.483V1.005A1.001 1.001 0 0 0 23.013 0Z' }],
];

const URL_RE = /https?:\/\/[^\s<>"'`)\]]+/g;

/** A short, human label for a link: `dashboard#71679`, `CON-3566`, a Notion page title. */
function linkLabel(u) {
  const p = u.pathname.split('/').filter(Boolean).map((s) => { try { return decodeURIComponent(s); } catch { return s; } });
  const words = (slug) => slug.replace(/-?[0-9a-f]{12,}$/i, '').replace(/-/g, ' ').trim();
  if (/github\.com$/.test(u.hostname) && p.length >= 2) {
    if (/^(pull|issues)$/.test(p[2]) && p[3]) return `${p[1]}#${p[3]}`;
    if (p[2] === 'commit' && p[3]) return `${p[1]}@${p[3].slice(0, 7)}`;
    if (/^(blob|tree)$/.test(p[2]) && p.length > 4) return `${p[1]}/${p.slice(4).join('/')}`;
    return p.slice(0, 2).join('/');
  }
  if (/linear\.app$/.test(u.hostname)) {
    const i = p.indexOf('issue');
    if (i >= 0 && p[i + 1]) return p[i + 1].toUpperCase();
    const j = p.findIndex((s) => s === 'project' || s === 'view');
    if (j >= 0 && p[j + 1]) return words(p[j + 1]) || 'Linear ' + p[j];
  }
  if (/notion\.(so|com|site)$/.test(u.hostname)) return words(p[p.length - 1] || '') || 'Notion page';
  if (/slack\.com$/.test(u.hostname)) return p[0] === 'archives' ? 'Slack message' : 'Slack';
  const rest = p.join('/');
  return u.hostname.replace(/^www\./, '') + (rest ? '/' + (rest.length > 28 ? rest.slice(0, 27) + '…' : rest) : '');
}

/** A link to an outside source: the platform's logo and a short label, opening in a new tab. */
function linkChip(raw) {
  let u;
  try { u = new URL(raw); } catch { return raw; }
  if (!/^https?:$/.test(u.protocol)) return raw; // only web links, never javascript: and the like
  const brand = BRANDS.find(([re]) => re.test(u.hostname));
  const NS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24'); svg.setAttribute('aria-hidden', 'true');
  if (brand) {
    const path = document.createElementNS(NS, 'path');
    path.setAttribute('d', brand[1].d);
    svg.append(path);
    if (brand[1].color) svg.style.color = brand[1].color;
  } else for (const d of ICONS.external) { const path = document.createElementNS(NS, 'path'); path.setAttribute('d', d); svg.append(path); }
  return h('a', {
    class: 'ext' + (brand ? '' : ' plain'), href: u.href, target: '_blank', rel: 'noopener noreferrer',
    title: (brand ? brand[1].name + ': ' : '') + u.href,
  }, svg, h('span', null, linkLabel(u)));
}

/** Text with each URL in it turned into a link chip. */
function linkify(text) {
  const out = [];
  let last = 0;
  for (const m of text.matchAll(URL_RE)) {
    const url = m[0].replace(/[.,;:!?]+$/, '');
    out.push(text.slice(last, m.index), linkChip(url));
    last = m.index + url.length;
  }
  out.push(text.slice(last));
  return out;
}

const isUrl = (s) => /^https?:\/\//i.test(s || '');

/** A fact's source: a link chip for a URL (unless already shown in its text or as the entity's link), else the path. */
function sourceEl(f, n) {
  if (!f.source) return null;
  if (!isUrl(f.source)) return h('span', { class: 'source' }, f.source);
  return f.text.includes(f.source) || (n && n.aliases.includes(f.source)) ? null : linkChip(f.source);
}

// ------------------------------------------------------------------ panel

function renderPanel() {
  const p = $('#panel');
  const scroll = p.scrollTop;
  p.replaceChildren();
  const results = !(UI.sel && UI.node) && !!UI.search;
  const view = UI.sel && UI.node ? entityView(UI.node) : results ? resultsView(UI.search) : overviewView();
  document.body.classList.toggle('searching', results); // results get 3/4 of the screen
  p.append(...[projectPicker(), ...view].filter((el) => el != null)); // append(null) would print "null"

  p.scrollTop = UI.sel && UI.node && UI.node.id === p.dataset.id ? scroll : 0;
  p.dataset.id = UI.node ? UI.node.id : '';
}

// ------------------------------------------------------------------ projects

/** Narrow the map to one project's entities ('' = whole map). */
function setProject(id, reload = true) {
  UI.project = id;
  UI.timeline = null;
  try { localStorage.setItem('cairn.project', id); } catch { /* storage unavailable */ }
  if (!reload) return;
  UI.focus = null; $('#focus').hidden = true;
  UI.sel = null; UI.node = null;
  overviewData = null;
  // A different set of entities: lay it out afresh and fit it, like a first load,
  // instead of keeping positions from the previous view.
  G.byId = new Map(); G.nodes = []; G.edges = []; G.adj = new Map();
  refresh();
}

function currentProject() {
  const P = UI.projects;
  if (!P || !UI.project) return null;
  if (UI.project === P.none) return { id: P.none, name: 'Not in a project', entities: P.unassigned, none: true };
  if (UI.project === P.mine && P.me) return { id: P.mine, name: 'My team', entities: P.me.entities, mine: true, me: P.me };
  return P.projects.find((p) => p.id === UI.project) || null;
}

/** Project switcher at the top of the sidebar, once the graph has project entities. */
function projectPicker() {
  const P = UI.projects;
  if (!P || (!P.projects.length && !P.me)) return null;
  const opts = [];
  if (P.me) opts.push(h('option', { value: P.mine, selected: UI.project === P.mine }, `My team (${P.me.entities})`));
  opts.push(h('option', { value: '', selected: !UI.project }, 'All projects'));
  for (const p of P.projects) opts.push(h('option', { value: p.id, selected: UI.project === p.id }, `${p.name} (${p.entities})`));
  if (P.unassigned > 0) opts.push(h('option', { value: P.none, selected: UI.project === P.none }, `Not in a project (${P.unassigned})`));
  const sel = h('select', { id: 'projectSelect' }, ...opts);
  sel.addEventListener('change', () => setProject(sel.value));
  return h('div', { class: 'project-pick' }, h('label', { for: 'projectSelect' }, 'Project'), sel);
}

function entityButton(id, name, type) {
  return h('button', { type: 'button', class: type ? 'link with-icon' : 'link', onclick: () => select(id) }, type ? iconEl(type) : null, h('span', null, displayName({ id, name })));
}

/** A section that folds away. Its open state survives re-renders and reloads. */
function collapsible(key, heading, ...body) {
  const storeKey = 'cairn.open.' + key;
  const closed = typeof body[0] === 'boolean' ? !body.shift() : false; // optional leading `open` default
  if (!(key in UI.sections)) {
    let saved = null;
    try { saved = localStorage.getItem(storeKey); } catch { /* storage unavailable */ }
    UI.sections[key] = saved === null ? !closed : saved !== '0';
  }
  const el = h('details', { class: 'fold', open: UI.sections[key] }, h('summary', null, heading), ...body);
  el.addEventListener('toggle', () => {
    UI.sections[key] = el.open;
    try { localStorage.setItem(storeKey, el.open ? '1' : '0'); } catch { /* storage unavailable */ }
  });
  return el;
}

/** A button that asks for a second click before doing something destructive. */
function armed(label, confirmLabel, fn, cls = 'btn danger') {
  const b = h('button', { type: 'button', class: cls }, label);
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
    out.push(h('h2', null, displayName(n)));
    out.push(entityForm(n));
  } else {
    out.push(h('h2', null, displayName(n)));
    out.push(h('div', { class: 'identity' },
      h('span', { class: 'type' }, iconEl(n.type), n.type),
      h('code', { class: 'id', title: 'Copy id' }, n.id),
      h('button', { type: 'button', class: 'link small', onclick: () => { navigator.clipboard?.writeText(n.id); toast('Id copied'); } }, 'Copy id'),
      n.pinned ? h('span', null, 'Pinned') : null,
    ));
    if (n.summary) out.push(h('p', { class: 'summary' }, linkify(n.summary)));
    else out.push(h('p', { class: 'muted' }, 'No summary yet.'));
    const aka = n.aliases.filter((a) => a.toLowerCase() !== n.name.toLowerCase() && a !== n.id && !isUrl(a));
    const urls = n.aliases.filter(isUrl);
    if (urls.length) out.push(h('p', { class: 'links' }, urls.map(linkChip)));
    if (aka.length) out.push(h('p', { class: 'muted small' }, 'Also known as ', aka.join(', ')));
    out.push(h('p', { class: 'muted small' }, `Updated ${ago(n.updated_at)}, first remembered ${ago(n.created_at)}`));
    out.push(h('div', { class: 'actions' },
      h('button', { type: 'button', class: 'btn primary', onclick: () => { UI.editing = 'entity'; renderPanel(); } }, 'Edit'),
      h('button', { type: 'button', class: 'btn', onclick: () => act(() => tool('remember', { entities: [{ id: n.id, pinned: !n.pinned }] }), n.pinned ? 'Unpinned' : 'Pinned') }, n.pinned ? 'Unpin' : 'Pin'),
      h('button', { type: 'button', class: 'btn', onclick: () => explore(n.id) }, 'Explore around'),
      armed('Forget', 'Forget it and its facts?', () => act(async () => { await tool('forget', { entity: n.id }); UI.sel = null; }, 'Forgotten'), 'btn danger quiet'),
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
  li.append(h('p', null, linkify(f.text)));
  li.append(h('div', { class: 'meta' },
    sourceEl(f, n),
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

/** How a result was found, in words. Every search runs all of these and merges them. */
const VIA = {
  id: ['Name', 'Matches its id, name or another name'],
  exact: ['Exact text', 'Contains exactly what you typed'],
  keyword: ['Words', 'Shares words with your search, spelling mistakes forgiven'],
  semantic: ['Meaning', 'Similar in meaning, even with different words'],
};

/** Text with the searched words highlighted, built as nodes (never as HTML). */
function marked(text, words) {
  if (!words.length) return text;
  const re = new RegExp(`(${words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`, 'ig');
  return text.split(re).map((part, i) => (i % 2 ? h('mark', null, part) : part));
}

function viaLabels(via, inline = false) {
  const list = (via || []).filter((v) => VIA[v]);
  if (!list.length) return null;
  return h(inline ? 'span' : 'div', { class: 'via' + (inline ? ' inline' : ''), 'aria-label': 'Found by: ' + list.map((v) => VIA[v][0]).join(', ') },
    list.map((v) => h('span', { class: 'via-tag via-' + v, title: VIA[v][1] }, VIA[v][0])));
}

function resultsView(s) {
  const out = [];
  out.push(h('h2', null, s.results.length ? plural(s.results.length, 'match', 'matches') : 'No matches',
    h('span', { class: 'n' }, ` for “${UI.query.trim()}”`)));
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
  if (!s.results.length) out.push(h('p', { class: 'muted' }, 'Nothing remembered about this yet.'));
  const list = h('ul', { class: 'results' });
  const words = UI.query.trim().split(/\s+/).filter((w) => w.length > 1);
  for (const r of s.results) {
    const more = r.matched.length - 2;
    list.append(h('li', null, h('button', { type: 'button', class: 'result', onclick: () => select(r.id) },
      h('div', { class: 'head' }, iconEl(r.type), h('span', { class: 'name' }, marked(r.name, words)), viaLabels(r.via)),
      h('div', { class: 'line' }, r.type, ' · ', h('code', { class: 'id' }, r.id), ` · ${plural(r.degree, 'link', 'links')} · ${ago(r.updated_at)}`),
      r.summary ? h('p', { class: 'summary' }, marked(r.summary, words)) : null,
      r.matched.slice(0, 2).map((f) => h('blockquote', null, marked(f.text, words))),
      more > 0 ? h('p', { class: 'more-facts' }, `+${plural(more, 'more matching fact', 'more matching facts')}`) : null,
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
  const cur = currentProject();
  if (cur) {
    out.push(h('h2', null, cur.name));
    if (cur.mine) {
      const teams = cur.me.teams.map((t) => t.name).join(', ');
      out.push(h('p', { class: 'muted small' }, teams
        ? `${cur.me.name}, ${teams}, and the projects and services they're linked to.`
        : `${cur.me.name} and what they're linked to. Link them to a team (member_of) to see the team's projects and services here.`));
      out.push(h('div', { class: 'actions' },
        h('button', { type: 'button', class: 'btn', onclick: () => select(cur.me.id) }, 'Open my profile'),
        ...cur.me.teams.map((t) => h('button', { type: 'button', class: 'btn', onclick: () => select(t.id) }, `Open ${t.name}`)),
        h('button', { type: 'button', class: 'btn', onclick: () => setProject('') }, 'Show all projects')));
    } else out.push(h('p', { class: 'muted small' }, cur.none
      ? `${plural(cur.entities, 'entity', 'entities')} linked to no project.`
      : `The project and the ${plural(cur.entities - 1, 'entity', 'entities')} directly linked to it.`));
    if (!cur.none && !cur.mine) out.push(workProgress());
    if (!cur.none && !cur.mine) out.push(h('div', { class: 'actions' },
      h('button', { type: 'button', class: 'btn', onclick: () => select(cur.id) }, 'Open project entity'),
      h('button', { type: 'button', class: 'btn', onclick: () => setProject('') }, 'Show all projects')));
  } else {
    out.push(h('h2', null, folder));
    if (s) out.push(h('p', { class: 'muted small path', title: s.db }, 'Memory for ', h('code', { class: 'id' }, s.project)));
  }
  if (s && s.embed && s.embed.state !== 'ready') {
    const why = { loading: 'Meaning search is starting up.', off: 'Meaning search is off; exact and word search work.', failed: 'Meaning search is unavailable: ' + (s.embed.error || '') };
    out.push(h('p', { class: 'note' }, why[s.embed.state] || ''));
  }
  if (!cur) out.push(h('div', { class: 'actions' },
    h('button', { type: 'button', class: 'btn', onclick: () => { UI.editing = 'entity:new'; renderPanel(); } }, 'Add entity')));
  if (attentionData) out.push(...attentionView(attentionData));
  const ov = overviewData;
  if (ov && ov.stale.length) {
    out.push(h('h3', null, 'Worth checking', h('span', { class: 'n' }, ov.stale.length)));
    out.push(h('p', { class: 'muted small' }, 'These facts cite files that changed since they were recorded.'));
    const ul = h('ul', { class: 'list' });
    for (const f of ov.stale) {
      ul.append(h('li', { class: 'fact' },
        h('p', null, linkify(f.text)),
        h('div', { class: 'meta' },
          entityButton(f.entity, f.name),
          sourceEl(f),
          h('span', { class: 'stale-note' }, 'Source changed since',
            h('button', { type: 'button', class: 'link small', onclick: () => act(() => tool('confirm', { fact_ids: [f.id] }), 'Marked as still true') }, 'Still true')))));
    }
    out.push(ul);
  }
  if (ov && ov.recent.length) {
    const ul = h('ul', { class: 'list' });
    for (const r of ov.recent) {
      ul.append(h('li', { class: 'rel' }, entityButton(r.id, r.name, r.type), h('span', { class: 'verb small when' }, ago(r.updated_at))));
    }
    out.push(collapsible('recent', h('h3', null, 'Recently changed', h('span', { class: 'n' }, ov.recent.length)), ul));
  }
  if (ov && ov.prs && ov.prs.length) out.push(pullRequests(ov.prs));
  if (G.total > G.nodes.length && !UI.focus) {
    out.push(h('p', { class: 'muted small more' },
      UI.project
        ? `The map shows ${G.nodes.length} of the ${G.total} entities linked to this project.`
        : `The map shows the ${G.nodes.length} most used of ${G.total} entities. Search to bring any of the others in.`));
  }
  return out;
}

// ------------------------------------------------------------------ home: needs attention

const SEVERITY = ['Act now', 'Soon', 'Worth knowing'];
const JOB_LIVE = new Set(['queued', 'running']);

/** What needs doing, with one-click agent runs, and the agent jobs started from it. */
function attentionView(A) {
  const out = [];
  const liveJob = new Map(A.jobs.filter((j) => JOB_LIVE.has(j.state)).map((j) => [j.key, j]));
  if (!A.items.length) {
    out.push(h('h3', null, 'Needs attention'), h('p', { class: 'muted small' }, 'Nothing right now: no failing CI, conflicts, pending reviews or stalled work in memory.'));
  } else {
    const SHOWN = 4;
    const ul = h('ul', { class: 'list attention' });
    const more = h('ul', { class: 'list attention' });
    for (const [n, it] of A.items.entries()) {
      const job = liveJob.get(it.key);
      const buttons = [];
      if (it.runnable) {
        buttons.push(job
          ? h('span', { class: 'job-chip', 'data-state': job.state }, `Agent ${job.state}`)
          : h('button', { type: 'button', class: 'btn primary small', onclick: () => act(() => postAction('run', { key: it.key }), 'Agent job queued') }, 'Run agent'));
        buttons.push(h('button', { type: 'button', class: 'link small', onclick: () => copyText(it.prompt, 'Prompt copied') }, 'Copy prompt'));
      }
      buttons.push(h('button', { type: 'button', class: 'link small', onclick: () => act(() => postAction('dismiss', { key: it.key }), 'Dismissed until it changes') }, 'Dismiss'));
      (n < SHOWN ? ul : more).append(h('li', { class: 'att', 'data-sev': it.severity },
        h('div', { class: 'att-head' },
          h('span', { class: 'att-kind', title: SEVERITY[it.severity] }, it.label),
          entityButton(it.entity, it.name),
          it.url ? linkChip(it.url) : null),
        h('p', { class: 'att-reason', title: it.reason }, linkify(it.reason)),
        h('div', { class: 'actions tight' }, ...buttons)));
    }
    out.push(h('h3', null, 'Needs attention', h('span', { class: 'n' }, A.items.length)), ul);
    if (more.childElementCount) out.push(collapsible('attention.more', h('h3', { class: 'small muted' }, `${more.childElementCount} more`), false, more));
  }
  if (A.jobs.length) {
    const ul = h('ul', { class: 'list' });
    for (const j of A.jobs.slice(0, 10)) {
      ul.append(h('li', { class: 'rel job' },
        h('span', { class: 'job-chip', 'data-state': j.state }, j.state),
        h('button', { type: 'button', class: 'link', onclick: () => showJob(j.id) }, `#${j.id} ${j.kind.replace(/_/g, ' ')}`),
        entityButton(j.entity, j.entity),
        h('span', { class: 'verb small when' }, ago(j.finished_at || j.started_at || j.created_at)),
        JOB_LIVE.has(j.state)
          ? h('button', { type: 'button', class: 'link small', onclick: () => act(() => postAction('cancel', { job: j.id }), 'Job canceled') }, 'Cancel')
          : null));
    }
    out.push(collapsible('jobs', h('h3', null, 'Agent jobs', h('span', { class: 'n' }, A.jobs.filter((j) => JOB_LIVE.has(j.state)).length || A.jobs.length)), ul));
  }
  return out;
}

async function copyText(text, done) {
  try { await navigator.clipboard.writeText(text); toast(done); } catch { toast('Copy failed: clipboard unavailable', true); }
}

/** A job's prompt and log, in a dialog. */
async function showJob(id) {
  let d;
  try { d = await api('/api/job?id=' + id); } catch (e) { toast(e.message, true); return; }
  const dlg = h('dialog', { class: 'job-dialog' },
    h('h2', null, `Job #${d.job.id} · ${d.job.state}`),
    h('p', { class: 'muted small' }, 'In ', h('code', null, d.job.cwd), d.job.log_path ? [' · log ', h('code', null, d.job.log_path)] : null),
    h('h3', null, 'Prompt'), h('pre', { class: 'job-pre' }, d.prompt),
    h('h3', null, 'Output'), h('pre', { class: 'job-pre' }, d.log || '(nothing yet)'),
    h('div', { class: 'actions' }, h('button', { type: 'button', class: 'btn', onclick: () => dlg.close() }, 'Close')));
  dlg.addEventListener('close', () => dlg.remove());
  document.body.append(dlg);
  dlg.showModal();
}

const PR_ORDER = ['in review', 'open', 'draft', 'merged', 'closed'];

/** Tracked pull requests, grouped by state: what's moving first. */
function pullRequests(prs) {
  const groups = new Map(PR_ORDER.map((s) => [s, []]));
  const unknown = [];
  for (const p of prs) (groups.get(p.state) || unknown).push(p);
  const active = prs.filter((p) => ['in review', 'open', 'draft'].includes(p.state)).length;
  const body = [];
  for (const [state, list] of [...groups, ['state unknown', unknown]]) {
    if (!list.length) continue;
    const ul = h('ul', { class: 'list' });
    for (const p of list) ul.append(h('li', { class: 'rel' }, entityButton(p.id, p.name, 'pull_request'), h('span', { class: 'verb small when' }, ago(p.updated_at))));
    body.push(h('p', { class: 'pr-state' }, h('span', { class: 'pr-chip', 'data-state': state }, state), h('span', { class: 'n' }, list.length)), ul);
  }
  return collapsible('prs', h('h3', null, 'Pull requests', h('span', { class: 'n' }, active ? `${active} open` : prs.length)), ...body);
}

let overviewData = null;
let attentionData = null;
/** Full refresh, after edits and live changes: everything, plus the overview lists. */
async function refresh() {
  if (UI.project == null) await loadProjects(); // the default view depends on who you are
  const ovq = UI.project ? '?project=' + encodeURIComponent(UI.project) : '';
  const [ov, att] = await Promise.all([
    api('/api/overview' + ovq).catch(() => null),
    api('/api/attention' + ovq).catch(() => null),
    refreshCore(),
  ]);
  overviewData = ov;
  attentionData = att;
  if (!UI.sel && !UI.search) renderPanel();
  await loadTimeline();
}


// ------------------------------------------------------------------ timeline

const CLOSED = /^(done|completed?|canceled|cancelled|duplicate|won'?t do|merged|closed)$/i;
const ACTIVE = /^(in progress|started|in review|open|draft)$/i;
const PR_KINDS = new Set(['pr', 'pull_request']);

async function loadTimeline() {
  const q = UI.project ? '?project=' + encodeURIComponent(UI.project) : '';
  const [t, f] = await Promise.all([api('/api/timeline' + q).catch(() => null), api('/api/focuses').catch(() => null)]);
  UI.timeline = t; UI.focuses = f;
  renderTabs();
  if (!UI.sel && !UI.search && !UI.editing) renderPanel(); // the overview shows progress
}

/**
 * Where everything stands: each item's kind (closed / active / todo), its open
 * blockers, how urgent it is, the item to work on now and the order after it.
 */
function planTimeline(D, A) {
  const byId = new Map(D.items.map((i) => [i.id, i]));
  const kids = new Map();
  for (const i of D.items) if (i.parent && byId.has(i.parent)) (kids.get(i.parent) || kids.set(i.parent, []).get(i.parent)).push(i.id);
  const kind = new Map();
  const kindOf = (id, depth = 0) => {
    if (kind.has(id)) return kind.get(id);
    const i = byId.get(id);
    let k = i.state && CLOSED.test(i.state) ? 'closed'
      : PR_KINDS.has(i.type) || (i.state && ACTIVE.test(i.state)) ? 'active' : null;
    if (!k) { // a task without a state is as far along as its parts
      const ks = depth < 8 ? (kids.get(id) || []).map((c) => kindOf(c, depth + 1)) : [];
      k = ks.length && ks.every((x) => x === 'closed') ? 'closed' : ks.some((x) => x !== 'todo') ? 'active' : 'todo';
    }
    kind.set(id, k);
    return k;
  };
  D.items.forEach((i) => kindOf(i.id));
  const blockers = new Map();
  for (const e of D.deps) (blockers.get(e.dst) || blockers.set(e.dst, []).get(e.dst)).push(e.src);
  const waiting = (id) => (blockers.get(id) || []).filter((b) => kind.get(b) !== 'closed');
  const att = new Map();
  for (const it of (A && A.items) || []) if (!att.has(it.entity) || it.severity < att.get(it.entity).severity) att.set(it.entity, it);
  // Lower is sooner: attention items by severity, then work in flight, then ready, then blocked.
  const score = (id) => {
    if (kind.get(id) === 'closed') return 99;
    if (att.has(id)) return att.get(id).severity;
    if (waiting(id).length) return 6;
    return kind.get(id) === 'active' ? 3 : 4;
  };
  const byUrgency = (a, b) => score(a.id) - score(b.id) || b.updated_at - a.updated_at;
  const open = D.items.filter((i) => kind.get(i.id) !== 'closed').sort(byUrgency);
  return { byId, kind, blockers, waiting, att, score, byUrgency, open, focus: open[0] || null };
}

/** `CON-2738`, `dashboard#62458` or the bare id, and the title without it. */
function workKey(i) {
  const m = /^([A-Z][A-Z0-9]*-\d+|[\w.-]+#\d+):?\s*(.*)$/.exec(i.name);
  if (m && m[2]) return [m[1], m[2]];
  return [i.id.replace(/^[a-z_]+:/, ''), displayName(i)];
}

const DONE_STATUS = /^done\b/i;

/** Leading "2026-11-05 23:00 CET, " or "done 2026-11-05, ": the row already says how fresh it is. */
const STAMP = /^(?:(done|EOD)\s+)?\d{4}-\d{2}-\d{2}(?:[ T]\d{1,2}:\d{2}(?::\d{2})?)?(?:\s*(?:[A-Z]{2,4}|UTC|Z))?(?:\s+EOD)?\s*[,:;.\u2014-]?\s*/i;
const unstamp = (t) => (t || '').replace(STAMP, '').replace(/^./, (c) => c.toUpperCase());

/** Where a focus stands: done, waiting on someone else, or moving. */
function focusState(f) {
  if (f.status && DONE_STATUS.test(f.status.text)) return 'done';
  return f.blocked.length ? 'waiting' : 'moving';
}

/** Today: one line per focus, grouped by where it stands; a row opens to the full story. */
function renderTimeline() {
  const el = $('#timeline');
  const F = UI.focuses || { focuses: [], job: null };
  const by = { moving: [], waiting: [], done: [] };
  for (const f of F.focuses) by[focusState(f)].push(f);
  const recent = (a, b) => b.updated_at - a.updated_at;
  Object.values(by).forEach((l) => l.sort(recent));
  const job = F.job;
  const running = job && (job.state === 'queued' || job.state === 'running');
  const refresh = h('button', { type: 'button', class: 'btn small', disabled: running,
    onclick: () => act(() => postAction('refresh_focuses', {}), 'Refreshing focuses') }, running ? 'Refreshing…' : 'Refresh');
  const jobLine = job ? h('button', { type: 'button', class: 'link small', onclick: () => showJob(job.id) },
    running ? `agent ${job.state}` : `${job.state === 'failed' ? 'last refresh failed' : 'refreshed'} ${ago(job.finished_at || job.created_at)}`) : h('span', { class: 'small' }, 'never refreshed');
  const today = new Date().toLocaleDateString([], { weekday: 'long', day: 'numeric', month: 'long' });
  const live = by.moving.length + by.waiting.length;
  const verdict = !live ? 'Nothing in flight'
    : [by.moving.length ? `${by.moving.length} moving` : null, by.waiting.length ? `${by.waiting.length} waiting on others` : null].filter(Boolean).join(', ');
  const out = [h('header', { class: 'today-head' },
    h('div', null, h('p', { class: 'today-date' }, today), h('h2', null, verdict)),
    h('div', { class: 'today-tools' }, jobLine, refresh))];
  if (!F.focuses.length) out.push(h('div', { class: 'today-empty' },
    h('p', { class: 'muted' }, 'Focuses are the threads you’re driving. Refresh asks an agent to group your latest memories into them and check GitHub, Linear and Slack.')));
  const group = (key, title, list, fold) => {
    if (!list.length) return null;
    const head = h('h3', { class: 'tsec-head' }, title, h('span', { class: 'n' }, list.length));
    const body = h('div', { class: 'frows' }, ...list.map(focusRow));
    return h('section', { class: 'tsec' }, fold ? collapsible('today.' + key, head, false, body) : [head, body]);
  };
  out.push(group('moving', 'Moving', by.moving), group('waiting', 'Waiting on others', by.waiting), group('focus-done', 'Done', by.done, true));
  const work = renderWork();
  if (work) out.push(h('section', { class: 'tsec all-work' }, collapsible('today.work', h('h3', { class: 'tsec-head' }, 'All tracked work', h('span', { class: 'hint' }, 'tickets and pull requests, in order')), false, work)));
  el.replaceChildren(h('div', { class: 'today' }, ...out));
}

/** "Prod backfill needs X (Quentin Verlhac, IAM; Fri)" -> who: "Quentin Verlhac", what: "Prod backfill needs X". */
function blocker(text) {
  const t = unstamp(text);
  const m = /^(.*?)\s*\(([^()]*)\)\s*\.?$/.exec(t);
  if (!m) return { who: null, what: t };
  return { who: m[2].split(/[,;]/)[0].trim(), what: m[1] };
}

/** One focus, one line: who it waits on, or what's next. Opening it adds the other blockers and its work. */
function focusRow(f) {
  const state = focusState(f);
  const open = f.work.filter((w) => !(w.state && CLOSED.test(w.state)));
  const fresh = Math.max(f.updated_at, f.status ? f.status.at : 0);
  const bs = f.blocked.map((b) => ({ ...blocker(b.text), full: unstamp(b.text) }));
  const who = [...new Set(bs.map((b) => b.who).filter(Boolean))];
  let head;
  if (state === 'waiting') head = who.length
    ? [h('b', null, 'Waiting on '), who.slice(0, 2).join(' and '), who.length > 2 ? ` +${who.length - 2}` : '']
    : [h('b', null, 'Waiting: '), bs[0].what];
  else if (state === 'done') head = f.status ? unstamp(f.status.text.replace(/^done\b\s*/i, '')) : 'Done';
  else head = f.next ? [h('b', null, 'Next: '), unstamp(f.next.text)] : f.status ? unstamp(f.status.text) : h('span', { class: 'muted' }, 'No status yet');
  const chip = (w) => {
    const [key] = workKey(w);
    const k = w.state && /draft/i.test(w.state) ? 'draft' : 'active';
    return h('button', { type: 'button', class: 'wchip', 'data-k': k, onclick: () => select(w.id), title: `${w.name}${w.state ? ' · ' + w.state : ''}` },
      h('span', { class: 'tkey' }, key));
  };
  const tip = [f.status && unstamp(f.status.text), f.next && 'Next: ' + unstamp(f.next.text), ...bs.map((b) => 'Waiting: ' + b.full)].filter(Boolean).join('\n\n');
  const row = h('details', { class: 'frow', 'data-state': state, open: UI.openFocus.has(f.id) },
    h('summary', { title: tip },
      h('span', { class: 'fdot', 'aria-hidden': 'true' }),
      h('span', { class: 'ftitle' }, f.name),
      h('span', { class: 'fhead' }, head),
      h('span', { class: 'fmeta' }, ago(fresh).replace(' ago', ''))),
    h('div', { class: 'fbody' },
      ...bs.map((b) => h('p', { class: 'fbit blocked' }, b.who ? h('b', null, b.who) : null, b.who ? ' · ' : null, linkify(b.what))),
      state !== 'done' && f.next && state === 'waiting' ? h('p', { class: 'fbit next' }, h('b', null, 'Then '), linkify(unstamp(f.next.text))) : null,
      h('div', { class: 'fwork' }, ...open.map(chip),
        h('button', { type: 'button', class: 'link small', onclick: () => select(f.id) }, 'Details'))));
  row.addEventListener('toggle', () => { if (row.open) UI.openFocus.add(f.id); else UI.openFocus.delete(f.id); });
  return row;
}

/** All tracked tickets and PRs: the one thing to do now, what's next, what's stuck and on whom. */
function renderWork() {
  const D = UI.timeline;
  if (!D || !D.items.length) return null;
  const P = planTimeline(D, attentionData);
  const lane = new Map(D.lanes.map((l) => [l.id, l.name]));
  const unblocks = new Map();
  for (const e of D.deps) if (P.kind.get(e.dst) !== 'closed') (unblocks.get(e.src) || unblocks.set(e.src, []).get(e.src)).push(e.dst);
  const blocked = (i) => P.waiting(i.id).length > 0;
  // A wait worth watching: work already started, or held by something that is moving or owned elsewhere.
  const watch = (i) => P.kind.get(i.id) === 'active' || P.att.has(i.id)
    || P.waiting(i.id).some((b) => P.kind.get(b) === 'active' || P.byId.get(b).lane !== i.lane);

  const focus = null; // the focus cards above say what to do now
  const rest = P.open;
  const next = rest.filter((i) => !blocked(i) && (P.kind.get(i.id) === 'active' || P.att.has(i.id))).slice(0, 6);
  const parked = (i) => /^(backlog|triage|icebox|someday)$/i.test(i.state || '');
  const ready = rest.filter((i) => !blocked(i) && !next.includes(i) && P.kind.get(i.id) === 'todo' && !parked(i));
  next.push(...ready.splice(0, Math.max(0, 6 - next.length)));
  const waiting = rest.filter((i) => blocked(i) && watch(i));
  const later = rest.filter((i) => !next.includes(i) && !waiting.includes(i));
  const weekAgo = Date.now() / 1000 - 7 * 86400;
  const done = D.items.filter((i) => P.kind.get(i.id) === 'closed' && i.updated_at >= weekAgo).sort((a, b) => b.updated_at - a.updated_at);

  const status = (i) => {
    const k = P.kind.get(i.id);
    if (k === 'closed') return ['done', i.state || 'done'];
    if (blocked(i)) return ['blocked', 'blocked'];
    if (k === 'active') return ['active', i.state || 'in progress'];
    return ['ready', i.state && !/^(todo|to do)$/i.test(i.state) ? i.state.toLowerCase() : 'ready'];
  };
  const pill = (i) => { const [k, t] = status(i); return h('span', { class: 'pill', 'data-k': k }, t.toLowerCase()); };
  const why = (i) => {
    if (P.att.has(i.id)) return P.att.get(i.id).reason;
    const u = unblocks.get(i.id) || [];
    const keys = u.map((d) => workKey(P.byId.get(d))[0]);
    if (keys.length) return `Unblocks ${keys.slice(0, 3).join(', ')}${keys.length > 3 ? ` and ${keys.length - 3} more` : ''}`;
    return null;
  };
  // The lane only when it differs from the focus's, so a single-project day isn't the same label on every row.
  const meta = (i) => [i.lane !== i.id && (!focus || i.lane !== focus.lane) ? lane.get(i.lane) : null, ago(i.updated_at)].filter(Boolean).join(' · ');

  const row = (i, extra) => {
    const [key, title] = workKey(i);
    const att = P.att.get(i.id);
    const reason = why(i);
    return h('li', { class: 'trow' + (UI.sel === i.id ? ' selected' : '') },
      h('button', { type: 'button', class: 'trow-main', onclick: () => select(i.id), title: i.summary || i.name },
        h('span', { class: 'tkey' }, key),
        h('span', { class: 'ttitle' }, title),
        att ? h('span', { class: 'flag', 'data-sev': att.severity }, att.label) : null,
        pill(i)),
      h('div', { class: 'trow-sub' },
        reason ? h('span', { class: 'why' }, reason.length > 140 ? reason.slice(0, 139) + '…' : reason) : null,
        h('span', { class: 'meta' }, meta(i))),
      extra || null);
  };
  const moving = { active: 0, ready: 1, blocked: 2 };
  const blockersOf = (i) => {
    const all = P.waiting(i.id).sort((a, b) => moving[status(P.byId.get(a))[0]] - moving[status(P.byId.get(b))[0]]);
    const shown = all.length > 4 ? all.slice(0, 3) : all;
    return h('ul', { class: 'blockers' }, ...shown.map((b) => {
    const bi = P.byId.get(b);
    const [key, title] = workKey(bi);
    const other = bi.lane !== i.lane;
    return h('li', { class: other ? 'other' : '' },
      h('span', { class: 'elbow', 'aria-hidden': 'true' }),
      h('span', { class: 'by' }, 'blocked by'),
      h('button', { type: 'button', class: 'link', onclick: () => select(b), title: bi.name }, h('span', { class: 'tkey' }, key), ' ', title),
      pill(bi),
      h('span', { class: 'meta' }, [other ? lane.get(bi.lane) : null, `quiet ${ago(bi.updated_at).replace(' ago', '')}`].filter(Boolean).join(' · ')));
    }), all.length > shown.length ? h('li', { class: 'more' }, h('button', { type: 'button', class: 'link small', onclick: () => select(i.id) }, `and ${all.length - shown.length} more blockers`)) : null);
  };

  const section = (key, title, hint, items, body, fold) => {
    if (!items.length) return null;
    const head = h('h3', { class: 'tsec-head' }, title, h('span', { class: 'n' }, items.length), hint ? h('span', { class: 'hint' }, hint) : null);
    const list = h('ul', { class: 'tlist' }, ...body);
    return fold ? h('section', { class: 'tsec' }, collapsible('today.' + key, head, list)) : h('section', { class: 'tsec' }, head, list);
  };

  const out = [];
  out.push(
    section('next', 'Next', 'in order', next, next.map((i) => row(i))),
    section('waiting', 'Waiting', 'held by something else', waiting, waiting.map((i) => row(i, blockersOf(i)))),
    section('later', 'Later', 'not started, or waiting on work that isn’t moving', later, later.map((i) => row(i)), true),
    section('done', 'Done this week', null, done, done.map((i) => row(i)), true));
  return h('div', { class: 'work' }, ...out);
}

/** Project status at a glance: done / in progress / to do, and what can start now. */
function workProgress() {
  const D = UI.timeline;
  if (!D || !D.items.length || !UI.project) return null;
  const P = planTimeline(D, attentionData);
  const n = { closed: 0, active: 0, todo: 0 };
  for (const k of P.kind.values()) n[k]++;
  const ready = P.open.filter((i) => P.kind.get(i.id) === 'todo' && !P.waiting(i.id).length).length;
  const total = D.items.length, pct = (k) => `${(100 * n[k]) / total}%`;
  return h('div', { class: 'progress' },
    h('div', { class: 'bar-track', role: 'img', 'aria-label': `${n.closed} done, ${n.active} in progress, ${n.todo} to do` },
      h('span', { class: 'seg closed', style: { width: pct('closed') } }),
      h('span', { class: 'seg active', style: { width: pct('active') } })),
    h('p', { class: 'small muted' },
      h('strong', null, `${n.closed}/${total} done`), ` · ${n.active} in progress · ${n.todo} to do · `,
      h('button', { type: 'button', class: 'link small', onclick: () => setTab('timeline') }, `${ready} ready to start`)));
}

function setTab(tab) {
  UI.tab = tab;
  try { localStorage.setItem('cairn.tab', tab); } catch { /* storage unavailable */ }
  renderTabs();
}

function renderTabs() {
  const tab = ['map', 'usage'].includes(UI.tab) ? UI.tab : 'timeline';
  const open = UI.focuses ? UI.focuses.focuses.filter((f) => !(f.status && DONE_STATUS.test(f.status.text))).length : 0;
  $('#tabMap').setAttribute('aria-selected', String(tab === 'map'));
  $('#tabTimeline').setAttribute('aria-selected', String(tab === 'timeline'));
  $('#tabUsage').setAttribute('aria-selected', String(tab === 'usage'));
  $('#tabTimeline').textContent = open ? `Today (${open})` : 'Today';
  $('#timeline').hidden = tab !== 'timeline';
  $('#usage').hidden = tab !== 'usage';
  if (tab === 'timeline') renderTimeline();
  if (tab === 'usage') renderUsage();
}

/** How much cairn gets used: graph activity and cairn calls in Codex session logs. */
async function renderUsage() {
  const el = $('#usage');
  if (!el.firstChild) el.replaceChildren(h('div', { class: 'today' }, h('p', { class: 'muted' }, 'Reading session logs…')));
  let U;
  try { U = await api('/api/usage'); } catch (e) { el.replaceChildren(h('div', { class: 'today' }, h('p', { class: 'muted' }, 'Could not load usage: ' + e.message))); return; }
  const G = U.graph, S = U.sessions;
  const num = (n) => Number(n || 0).toLocaleString();
  const tok = (n) => n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1e3 ? Math.round(n / 1e3) + 'k' : String(n || 0);
  const stat = (n, label) => h('div', { class: 'ustat' }, h('b', null, n), h('span', null, label));
  const since = U.since ? new Date(U.since * 1000).toLocaleDateString([], { day: 'numeric', month: 'long', year: 'numeric' }) : 'never';
  const max = Math.max(1, ...G.per_day.map((d) => d.facts));
  const out = [h('header', { class: 'today-head' },
    h('div', null, h('p', { class: 'today-date' }, `since ${since}`), h('h2', null, 'Usage')))];
  out.push(h('section', { class: 'tsec' }, h('h3', { class: 'tsec-head' }, 'Memory'),
    h('div', { class: 'ugrid' },
      stat(num(G.entities), 'entities'), stat(num(G.live), 'current facts'), stat(num(G.superseded), 'facts replaced'),
      stat(num(G.relations), 'relations'), stat(num(G.reads), 'entity reads'))));
  if (S) {
    const c = S.calls || {};
    out.push(h('section', { class: 'tsec' }, h('h3', { class: 'tsec-head' }, 'Agent sessions', h('span', { class: 'hint' }, S.sources.map((x) => x.name).join(', '))),
      h('div', { class: 'ugrid' },
        stat(`${S.with_cairn} / ${S.total}`, 'sessions used cairn'),
        stat(num(c.recall), 'recalls'),
        stat(num(S.recall_hits), `recalls with results (${num(S.recall_empty)} empty)`),
        stat(tok(S.recall_tokens_median), 'median tokens per recall'),
        stat(num(c.remember), 'remembers'), stat(num(c.supersede), 'supersedes')),
      h('table', { class: 'utable' },
        h('thead', null, h('tr', null, h('th', null, 'Agent'), h('th', null, 'sessions'), h('th', null, 'used cairn'), h('th', null, 'recalls'), h('th', null, 'remembers'))),
        h('tbody', null, ...S.sources.map((x) => h('tr', { title: x.dir }, h('td', null, x.name), h('td', null, num(x.total)),
          h('td', null, num(x.with_cairn)), h('td', null, num(x.calls.recall)), h('td', null, num(x.calls.remember)))))),
      h('table', { class: 'utable' },
        h('thead', null, h('tr', null, h('th', null, 'Median per session'), h('th', null, 'with cairn'), h('th', null, 'without'))),
        h('tbody', null,
          h('tr', null, h('td', null, 'tokens'), h('td', null, tok(S.with.tokens)), h('td', null, tok(S.without.tokens))),
          h('tr', null, h('td', null, 'tool calls'), h('td', null, num(S.with.calls)), h('td', null, num(S.without.calls))))),
      h('p', { class: 'small muted' }, 'Sessions using cairn tend to be the long, multi-day tasks, so this is not a measure of savings. Token totals include cached tokens.')));
  }
  out.push(h('section', { class: 'tsec' }, h('h3', { class: 'tsec-head' }, 'Facts saved per day'),
    h('div', { class: 'ubars' }, ...G.per_day.map((d) => h('div', { class: 'ubar', title: `${d.day}: ${d.facts}` },
      h('span', { style: { height: `${(100 * d.facts) / max}%` } }), h('small', null, d.day.slice(5)))))));
  if (G.top.length) out.push(h('section', { class: 'tsec' }, h('h3', { class: 'tsec-head' }, 'Most read'),
    h('ol', { class: 'utop' }, ...G.top.map((t) => h('li', null,
      h('button', { type: 'button', class: 'link', onclick: () => select(t.id) }, t.name), h('span', { class: 'meta' }, ` ${t.reads}`))))));
  if (U.jobs.length) out.push(h('p', { class: 'small muted' }, 'Agent jobs: ' + U.jobs.map((j) => `${j.count} ${j.state}`).join(', ')));
  el.replaceChildren(h('div', { class: 'today' }, ...out));
}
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
darkScheme.addEventListener('change', () => { readTheme(); renderLegend(); renderPanel(); dirty = true; });
new ResizeObserver(resize).observe(canvas);
resize();
requestAnimationFrame(frame);
refresh().then(() => { fit(false); poll(); });
setInterval(poll, 2000);
