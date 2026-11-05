import { $, G, T, UI, V, canvas, ctx, rand, reduceMotion, relText, typeColor } from './core.js';
import { explore, select } from './panel.js';

// ------------------------------------------------------------------ layout

export function radius(n) {
  return Math.min(21, 8.5 + 2 * Math.sqrt(n.degree) + Math.min(3, Math.sqrt(n.facts)));
}

// Titles live in map units, like the badges: they scale with zoom, so the layout can
// reserve room for them once and every title fits at any zoom.
export const LABEL_SIZE = 12;   // font size at zoom 1
export const LABEL_GAP = 4;     // between badge and title
export const LABEL_LINE = 15;   // title line height
export const MIN_TITLE_PX = 9;  // fitting the view never makes titles smaller than this
export const BOX_PAD = 8;       // minimum clear space between two entities' boxes

/** Entities saved without a title carry their id as name ("decision:split-storage"); show it as words. */
export function displayName(n) {
  const m = n.name === n.id && /^[a-z_]+:(.+)$/.exec(n.name);
  return m ? m[1].replace(/[-_]+/g, ' ').replace(/^./, (c) => c.toUpperCase()) : n.name;
}

export function labelText(n) {
  const name = displayName(n);
  return name.length > 34 ? name.slice(0, 33) + '…' : name;
}

/** Each entity's footprint: its badge plus its title, as a box around (x, y). */
export function measure(n) {
  ctx.font = `600 ${LABEL_SIZE}px ${T.font}`;
  const w = ctx.measureText(labelText(n)).width;
  n.hw = Math.max(n.r, w / 2 + 2);             // half width
  n.up = n.r;                                  // extent above the centre
  n.down = n.r + LABEL_GAP + LABEL_LINE;       // extent below (badge, then title)
}

export function setGraph(data) {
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
    if (firstLoad) UI.refit = true;
    if (firstLoad) {
      for (let i = 0; i < 160 && G.alpha > 0; i++) tick(); // settle before the first frame
      settleOverlaps();
      fit(false);
    }
    if (reduceMotion.matches) { while (G.alpha > 0) tick(); if (firstLoad) { UI.refit = false; fit(false); } }
  }
  UI.dirty = true;
}

export function tick() {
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
export function settleOverlaps() {
  for (let i = 0; i < 400 && separate(1) > 0; i++);
}

/**
 * Push apart every pair of entities whose boxes (badge plus title, plus padding)
 * overlap, along the axis where they overlap least. A held (dragged) entity stays put
 * and the other one moves the whole way. Returns how many pairs overlapped.
 */
export function separate(strength) {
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

export function resize() {
  const r = canvas.getBoundingClientRect();
  V.w = r.width; V.h = r.height; V.dpr = window.devicePixelRatio || 1;
  canvas.width = Math.round(V.w * V.dpr);
  canvas.height = Math.round(V.h * V.dpr);
  UI.dirty = true;
  if (!userMoved && G.nodes.length) fit(false);
}

export let userMoved = false;

export const toScreen = (x, y) => [(x - V.x) * V.k + V.w / 2, (y - V.y) * V.k + V.h / 2];
export const toWorld = (sx, sy) => [(sx - V.w / 2) / V.k + V.x, (sy - V.h / 2) / V.k + V.y];
export const visible = (n) => !UI.hidden.has(n.type) || n.id === UI.sel;

export function fit(animate = true) {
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

export let glideAnim = null;
export function glide(x, y, k, animate = true) {
  if (!animate || reduceMotion.matches) { V.x = x; V.y = y; V.k = k; UI.dirty = true; return; }
  glideAnim = { from: { x: V.x, y: V.y, k: V.k }, to: { x, y, k }, t0: performance.now(), ms: 420 };
}

export function centerOn(n) {
  if (!n) return;
  const [sx, sy] = toScreen(n.x, n.y);
  if (sx > 60 && sx < V.w - 60 && sy > 60 && sy < V.h - 80) return; // already in view
  glide(n.x, n.y, Math.max(V.k, 0.9));
}

export function zoomAt(sx, sy, factor) {
  userMoved = true;
  const [wx, wy] = toWorld(sx, sy);
  const k = Math.min(4, Math.max(0.12, V.k * factor));
  V.x = wx - (sx - V.w / 2) / k;
  V.y = wy - (sy - V.h / 2) / k;
  V.k = k;
  UI.dirty = true;
}

// ------------------------------------------------------------------ drawing

// Icons: 24×24 line drawings, 2-unit stroke, round caps. Drawn by hand for cairn so the
// page needs nothing from the network; the same paths render on the map (Path2D) and in
// the panel (inline SVG).
export const ICONS = {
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
export const ICON_WORDS = [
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
export const ICON_INDEX = new Map();
for (const [icon, words] of ICON_WORDS) for (const w of words.split(' ')) if (!ICON_INDEX.has(w)) ICON_INDEX.set(w, icon);

export function iconFor(type) {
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

export const PATHS = new Map(); // icon name -> Path2D[]
export function iconPaths(name) {
  if (!PATHS.has(name)) PATHS.set(name, ICONS[name].map((d) => new Path2D(d)));
  return PATHS.get(name);
}

/** Inline SVG icon for the panel and legend, coloured like the type. */
export function iconEl(type, size = 16) {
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
export function shade(a, b, t) {
  const pa = parseInt(a.slice(1), 16), pb = parseInt(b.slice(1), 16);
  const ch = (p, sh) => (p >> sh) & 255;
  const mix = (sh) => Math.round(ch(pa, sh) + (ch(pb, sh) - ch(pa, sh)) * t);
  return '#' + ((mix(16) << 16) | (mix(8) << 8) | mix(0)).toString(16).padStart(6, '0');
}

export const PIN = new Path2D('M12 2a7 7 0 0 0-7 7c0 5.2 7 13 7 13s7-7.8 7-13a7 7 0 0 0-7-7z');

export function draw() {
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

export let labelsDrawn = 0; // for tests and debugging

export function drawLabels(sel, near, faded) {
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

export function frame(now) {
  if (glideAnim) {
    const g = glideAnim, t = Math.min(1, (now - g.t0) / g.ms), e = 1 - Math.pow(1 - t, 3);
    V.x = g.from.x + (g.to.x - g.from.x) * e;
    V.y = g.from.y + (g.to.y - g.from.y) * e;
    V.k = g.from.k + (g.to.k - g.from.k) * e;
    if (t >= 1) glideAnim = null;
    UI.dirty = true;
  }
  if (G.alpha > 0) {
    tick(); tick(); UI.dirty = true;
    if (G.alpha === 0 && UI.refit) { UI.refit = false; if (!UI.sel) fit(); }
  }
  if (UI.dirty && V.w) { draw(); UI.dirty = false; }
  requestAnimationFrame(frame);
}

// ------------------------------------------------------------------ pointer

export function nodeAt(sx, sy) {
  const [wx, wy] = toWorld(sx, sy);
  for (let i = G.nodes.length - 1; i >= 0; i--) {
    const n = G.nodes[i];
    if (!visible(n)) continue;
    if (Math.hypot(n.x - wx, n.y - wy) <= n.r + 4 / V.k) return n;
  }
  return null;
}

export let drag = null;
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
    UI.dirty = true;
    return;
  }
  const n = nodeAt(ev.offsetX, ev.offsetY);
  const id = n ? n.id : null;
  if (id !== UI.hover) { UI.hover = id; UI.dirty = true; canvas.classList.toggle('over-node', !!n); }
});
canvas.addEventListener('pointerup', () => {
  canvas.classList.remove('dragging');
  if (!drag) return;
  const { n, moved } = drag;
  if (n) { n.fx = n.fy = null; }
  drag = null;
  if (!moved) select(n ? n.id : null);
});
canvas.addEventListener('pointerleave', () => { if (UI.hover) { UI.hover = null; UI.dirty = true; } });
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
  if (keys[ev.key]) { V.x += keys[ev.key][0]; V.y += keys[ev.key][1]; UI.dirty = true; ev.preventDefault(); }
  else if (ev.key === '+' || ev.key === '=') zoomAt(V.w / 2, V.h / 2, 1.25);
  else if (ev.key === '-') zoomAt(V.w / 2, V.h / 2, 0.8);
});

$('#zoomIn').onclick = () => zoomAt(V.w / 2, V.h / 2, 1.3);
$('#zoomOut').onclick = () => zoomAt(V.w / 2, V.h / 2, 1 / 1.3);
$('#zoomFit').onclick = () => fit();
