// The map: force layout and canvas drawing. Plain imperative code on purpose: React mounts
// the canvas (Map.tsx) and this module runs the layout and redraws at frame rate.
import type { Graph, GraphEdge, GraphNode } from './api';
import { iconFor, iconPaths, PIN } from './icons';
import { get, subscribe } from './store';
import { shade, T, typeColor } from './theme';
import { displayName, rand, reduceMotion, relText } from './util';

export interface Node extends GraphNode {
  x: number; y: number; vx: number; vy: number; fx?: number | null; fy?: number | null;
  r: number; hw: number; up: number; down: number;
}
interface Edge extends GraphEdge { s: Node; t: Node }

const G = { nodes: [] as Node[], edges: [] as Edge[], byId: new Map<string, Node>(), adj: new Map<string, Set<string>>(), alpha: 0 };
const V = { x: 0, y: 0, k: 1, w: 0, h: 0, dpr: 1 };
let canvas: HTMLCanvasElement | null = null;
let ctx: CanvasRenderingContext2D | null = null;
let dirty = true, refit = false, userMoved = false, hover: string | null = null;
let glideAnim: { from: { x: number; y: number; k: number }; to: { x: number; y: number; k: number }; t0: number; ms: number } | null = null;

export const hasNode = (id: string) => G.byId.has(id);
export const redraw = () => { dirty = true; };
subscribe(redraw); // selection, search and hidden types all change the drawing

// ------------------------------------------------------------------ layout

const radius = (n: GraphNode) => Math.min(21, 8.5 + 2 * Math.sqrt(n.degree) + Math.min(3, Math.sqrt(n.facts)));

// Titles live in map units, like the badges: they scale with zoom, so the layout can
// reserve room for them once and every title fits at any zoom.
const LABEL_SIZE = 12, LABEL_GAP = 4, LABEL_LINE = 15, MIN_TITLE_PX = 9, BOX_PAD = 8;

function labelText(n: Node) {
  const name = displayName(n);
  return name.length > 34 ? name.slice(0, 33) + '…' : name;
}

/** Each entity's footprint: its badge plus its title, as a box around (x, y). */
function measure(n: Node) {
  if (ctx) ctx.font = `600 ${LABEL_SIZE}px ${T.font}`;
  const w = ctx ? ctx.measureText(labelText(n)).width : labelText(n).length * 6.5;
  n.hw = Math.max(n.r, w / 2 + 2);
  n.up = n.r;
  n.down = n.r + LABEL_GAP + LABEL_LINE;
}

const visible = (n: Node) => !get().hidden.has(n.type) || n.id === get().sel;

export function resetGraph() { G.byId = new Map(); G.nodes = []; G.edges = []; G.adj = new Map(); }

export function setGraph(data: Graph) {
  const old = G.byId;
  const nodes: Node[] = data.nodes.map((n) => {
    const o = old.get(n.id);
    return Object.assign(n, o ? { x: o.x, y: o.y, vx: 0, vy: 0, fx: o.fx, fy: o.fy } : { x: NaN, y: NaN, vx: 0, vy: 0 }, { r: 0, hw: 0, up: 0, down: 0 });
  });
  G.byId = new Map(nodes.map((n) => [n.id, n]));
  G.edges = data.edges.filter((e) => G.byId.has(e.src) && G.byId.has(e.dst)).map((e) => ({ ...e, s: G.byId.get(e.src)!, t: G.byId.get(e.dst)! }));
  G.adj = new Map(nodes.map((n) => [n.id, new Set<string>()]));
  for (const e of G.edges) { G.adj.get(e.src)!.add(e.dst); G.adj.get(e.dst)!.add(e.src); }
  // Watching a project on a fresh map: start it at the centre with its links in a ring
  // around it, so the layout settles into a star instead of drifting to one side.
  const s = get(), P = s.projects;
  const hubId = P && s.project === P.mine && P.me ? P.me.id : s.project;
  const hub = old.size === 0 && s.project && !s.focus && hubId ? G.byId.get(hubId) : undefined;
  if (hub) {
    const ring = nodes.filter((n) => n !== hub);
    hub.x = 0; hub.y = 0;
    ring.forEach((n, i) => { const a = (i / ring.length) * Math.PI * 2 + 0.3; n.x = Math.cos(a) * 150; n.y = Math.sin(a) * 150; });
  }
  let spiral = 0, fresh = 0;
  for (const n of nodes) {
    n.r = radius(n);
    measure(n);
    if (Number.isFinite(n.x)) continue;
    fresh++;
    const nb = [...G.adj.get(n.id)!].map((id) => G.byId.get(id)!).find((m) => Number.isFinite(m.x));
    if (nb) { n.x = nb.x + (rand(n.id) - 0.5) * 80; n.y = nb.y + (rand(n.id + '~') - 0.5) * 80; }
    else { const a = spiral * 2.39996, r = 34 * Math.sqrt(spiral + 1); n.x = Math.cos(a) * r; n.y = Math.sin(a) * r; spiral++; }
  }
  G.nodes = nodes;
  const firstLoad = old.size === 0;
  if (fresh || firstLoad) {
    G.alpha = firstLoad ? 1 : Math.max(G.alpha, 0.35);
    if (firstLoad) {
      refit = true;
      for (let i = 0; i < 160 && G.alpha > 0; i++) tick(); // settle before the first frame
      settleOverlaps();
      fit(false);
    }
    if (reduceMotion.matches) { while (G.alpha > 0) tick(); if (firstLoad) { refit = false; fit(false); } }
  }
  dirty = true;
}

/** Hidden types changed: re-lay out without them. */
export function relayout() { G.alpha = Math.max(G.alpha, 0.5); refit = !get().sel; dirty = true; }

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
      const d = Math.sqrt(d2), f = (1100 / d2) * a, fx = (dx / d) * f, fy = (dy / d) * f;
      p.vx -= fx; p.vy -= fy; q.vx += fx; q.vy += fy;
    }
  }
  separate(0.6);
  for (const e of G.edges) {
    if (!visible(e.s) || !visible(e.t)) continue;
    const p = e.s, q = e.t, dx = q.x - p.x, dy = q.y - p.y, d = Math.hypot(dx, dy) || 1;
    const f = (d - (44 + p.r + q.r)) * 0.035 * a, fx = (dx / d) * f, fy = (dy / d) * f;
    p.vx += fx; p.vy += fy; q.vx -= fx; q.vy -= fy;
  }
  for (const n of N) {
    // Titles are wide and short, so pull harder vertically: the map spreads out sideways.
    n.vx -= n.x * 0.008 * a; n.vy -= n.y * 0.008 * gy * a;
    if (n.fx != null && n.fy != null) { n.x = n.fx; n.y = n.fy; n.vx = n.vy = 0; continue; }
    n.vx *= 0.62; n.vy *= 0.62; n.x += n.vx; n.y += n.vy;
  }
  G.alpha *= 0.982;
  if (G.alpha < 0.008) { G.alpha = 0; settleOverlaps(); }
}

function settleOverlaps() { for (let i = 0; i < 400 && separate(1) > 0; i++); }

/** Push apart overlapping boxes (badge plus title) along the axis of least overlap. A held entity stays put. */
function separate(strength: number): number {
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
      const pc = p.y + (p.down - p.up) / 2, qc = q.y + (q.down - q.up) / 2; // box centres: titles hang below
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

const toScreen = (x: number, y: number) => [(x - V.x) * V.k + V.w / 2, (y - V.y) * V.k + V.h / 2];
const toWorld = (sx: number, sy: number) => [(sx - V.w / 2) / V.k + V.x, (sy - V.h / 2) / V.k + V.y];

function resize() {
  if (!canvas) return;
  const r = canvas.getBoundingClientRect();
  V.w = r.width; V.h = r.height; V.dpr = window.devicePixelRatio || 1;
  canvas.width = Math.round(V.w * V.dpr); canvas.height = Math.round(V.h * V.dpr);
  dirty = true;
  if (!userMoved && G.nodes.length) fit(false);
}

export function fit(animate = true) {
  const ns = G.nodes.filter(visible);
  if (!ns.length || !V.w) return;
  let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
  for (const n of ns) { x0 = Math.min(x0, n.x - n.hw); y0 = Math.min(y0, n.y - n.up - 8); x1 = Math.max(x1, n.x + n.hw); y1 = Math.max(y1, n.y + n.down); }
  const top = 56, bottom = 96, side = 40;
  // Fit everything, but never so small that titles become unreadable.
  const kRead = MIN_TITLE_PX / LABEL_SIZE;
  const k = Math.max(kRead, Math.min(2, (V.w - 2 * side) / Math.max(1, x1 - x0), (V.h - top - bottom) / Math.max(1, y1 - y0)));
  const bandCenter = top + (V.h - top - bottom) / 2;
  glide((x0 + x1) / 2, (y0 + y1) / 2 - (bandCenter - V.h / 2) / k, k, animate);
}

function glide(x: number, y: number, k: number, animate = true) {
  if (!animate || reduceMotion.matches) { V.x = x; V.y = y; V.k = k; dirty = true; return; }
  glideAnim = { from: { x: V.x, y: V.y, k: V.k }, to: { x, y, k }, t0: performance.now(), ms: 420 };
}

export function centerOn(id: string) {
  const n = G.byId.get(id);
  if (!n || !V.w) return;
  const [sx, sy] = toScreen(n.x, n.y);
  if (sx > 60 && sx < V.w - 60 && sy > 60 && sy < V.h - 80) return; // already in view
  glide(n.x, n.y, Math.max(V.k, 0.9));
}

export function zoomAt(sx: number, sy: number, factor: number) {
  userMoved = true;
  const [wx, wy] = toWorld(sx, sy);
  const k = Math.min(4, Math.max(0.12, V.k * factor));
  V.x = wx - (sx - V.w / 2) / k; V.y = wy - (sy - V.h / 2) / k; V.k = k;
  dirty = true;
}
export const zoomCenter = (factor: number) => zoomAt(V.w / 2, V.h / 2, factor);

// ------------------------------------------------------------------ drawing

function draw(c: CanvasRenderingContext2D) {
  const s = get();
  c.setTransform(V.dpr, 0, 0, V.dpr, 0, 0);
  c.clearRect(0, 0, V.w, V.h);
  const sel = s.sel && G.byId.has(s.sel) ? s.sel : null;
  const near = sel ? G.adj.get(sel)! : null;
  const m = s.matches;
  const faded = (n: Node) => !!((m && !m.has(n.id)) || (sel && near && n.id !== sel && !near.has(n.id)));

  c.save();
  c.translate(V.w / 2, V.h / 2); c.scale(V.k, V.k); c.translate(-V.x, -V.y);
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
    c.setLineDash([]);
    const a = 5 / Math.sqrt(V.k); // direction: a chevron just before the target
    c.beginPath();
    c.moveTo(x1 - ux * a - uy * a * 0.7, y1 - uy * a + ux * a * 0.7); c.lineTo(x1, y1); c.lineTo(x1 - ux * a + uy * a * 0.7, y1 - uy * a - ux * a * 0.7);
    c.stroke();
  }
  c.setLineDash([]);
  const pin = new Path2D(PIN);
  for (const n of G.nodes) {
    if (!visible(n)) continue;
    const color = typeColor(n.type);
    c.globalAlpha = faded(n) ? 0.22 : 1;
    if (n.id === sel) { c.beginPath(); c.arc(n.x, n.y, n.r + 5 / V.k, 0, Math.PI * 2); c.strokeStyle = T.trail; c.lineWidth = 2.5 / V.k; c.stroke(); }
    c.beginPath(); c.arc(n.x, n.y, n.r, 0, Math.PI * 2);
    c.fillStyle = shade(color, T.mist, 0.62); c.fill();
    c.strokeStyle = color; c.lineWidth = Math.max(1.4, n.r * 0.11); c.stroke();
    const size = n.r * 1.15, k = size / 24;
    c.save();
    c.translate(n.x - size / 2, n.y - size / 2); c.scale(k, k);
    c.strokeStyle = shade(color, T.ink, 0.5); c.lineWidth = 2.2; c.lineCap = 'round'; c.lineJoin = 'round';
    for (const p of iconPaths(iconFor(n.type))) c.stroke(p);
    c.restore();
    if (n.stale) { // facts whose cited source changed: a lichen dot, top left
      c.beginPath(); c.arc(n.x - n.r * 0.72, n.y - n.r * 0.72, Math.max(3.2, n.r * 0.26), 0, Math.PI * 2);
      c.fillStyle = T.lichen; c.fill(); c.strokeStyle = T.mist; c.lineWidth = 1.5; c.stroke();
    }
    if (n.pinned) { // a map pin, top right
      const ps = Math.max(9, n.r * 0.7), pk = ps / 24;
      c.save();
      c.translate(n.x + n.r * 0.55 - ps / 2, n.y - n.r * 0.95 - ps / 2); c.scale(pk, pk);
      c.fillStyle = T.ink; c.fill(pin); c.strokeStyle = T.mist; c.lineWidth = 2.5; c.stroke(pin);
      c.beginPath(); c.arc(12, 9, 2.6, 0, Math.PI * 2); c.fillStyle = T.mist; c.fill();
      c.restore();
    }
  }
  c.restore();
  c.globalAlpha = 1;
  drawLabels(c, sel, near, faded);
}

function drawLabels(c: CanvasRenderingContext2D, sel: string | null, near: Set<string> | null, faded: (n: Node) => boolean) {
  const m = get().matches;
  // Zoomed out too far to read, only the entities that matter right now keep a title.
  const px = Math.min(14, LABEL_SIZE * V.k), readable = px >= 6.5;
  const want: [number, Node][] = [];
  for (const n of G.nodes) {
    if (!visible(n)) continue;
    let p = 0;
    if (n.id === sel) p = 6;
    else if (n.id === hover) p = 5;
    else if (m && m.has(n.id)) p = 4;
    else if (near && near.has(n.id)) p = 3;
    else if (n.pinned) p = 2;
    else if (n.type === 'project' || G.adj.get(n.id)!.size >= 6) p = 1; // hubs keep a title zoomed out
    if (!readable && p < 1) continue;
    want.push([p, n]);
  }
  want.sort((a, b) => b[0] - a[0]);
  const boxes: number[][] = [];
  const hits = (box: number[]) => boxes.some((b) => box[0] < b[2] && box[2] > b[0] && box[1] < b[3] && box[3] > b[1]);
  c.textAlign = 'center'; c.textBaseline = 'top'; c.lineJoin = 'round';
  for (const [p, n] of want) {
    const [sx, sy] = toScreen(n.x, n.y);
    if (sx < -200 || sx > V.w + 200 || sy < -60 || sy > V.h + 60) continue;
    const size = readable ? px : 11;
    c.font = `${p >= 5 ? 600 : 400} ${size}px ${T.font}`;
    const text = labelText(n), w = c.measureText(text).width, y = sy + (n.r + LABEL_GAP) * V.k;
    const box = [sx - w / 2 - 3, y - 1, sx + w / 2 + 3, y + size + 2];
    if (!readable && p < 5 && hits(box)) continue; // tiny fallback titles may still collide
    boxes.push(box);
    c.globalAlpha = faded(n) && p < 3 ? 0.35 : 1;
    c.strokeStyle = T.mist; c.lineWidth = Math.max(2.5, size * 0.32); c.strokeText(text, sx, y);
    c.fillStyle = T.ink; c.fillText(text, sx, y);
  }
  if (sel) { // relation names along the selected entity's trails
    c.font = `400 11.5px ${T.font}`; c.textBaseline = 'middle';
    for (const e of G.edges) {
      if ((e.src !== sel && e.dst !== sel) || !visible(e.s) || !visible(e.t)) continue;
      const [ax, ay] = toScreen(e.s.x, e.s.y), [bx, by] = toScreen(e.t.x, e.t.y);
      const mx = (ax + bx) / 2, my = (ay + by) / 2, text = relText(e.rel);
      const hw = c.measureText(text).width / 2 + 5, box = [mx - hw, my - 9, mx + hw, my + 9];
      if (hits(box)) continue; // titles win over verbs
      boxes.push(box);
      c.globalAlpha = 1;
      c.fillStyle = T.mist; c.beginPath(); c.roundRect(box[0], box[1], hw * 2, 18, 9); c.fill();
      c.fillStyle = e.stale ? T.lichen : T.trail; c.fillText(text, mx, my);
    }
  }
  c.globalAlpha = 1;
}

function frame(now: number) {
  if (glideAnim) {
    const g = glideAnim, t = Math.min(1, (now - g.t0) / g.ms), e = 1 - Math.pow(1 - t, 3);
    V.x = g.from.x + (g.to.x - g.from.x) * e; V.y = g.from.y + (g.to.y - g.from.y) * e; V.k = g.from.k + (g.to.k - g.from.k) * e;
    if (t >= 1) glideAnim = null;
    dirty = true;
  }
  if (G.alpha > 0) {
    tick(); tick(); dirty = true;
    if (G.alpha === 0 && refit) { refit = false; if (!get().sel) fit(); }
  }
  if (dirty && V.w && ctx) { draw(ctx); dirty = false; }
}

// ------------------------------------------------------------------ pointer

function nodeAt(sx: number, sy: number): Node | null {
  const [wx, wy] = toWorld(sx, sy);
  for (let i = G.nodes.length - 1; i >= 0; i--) {
    const n = G.nodes[i];
    if (visible(n) && Math.hypot(n.x - wx, n.y - wy) <= n.r + 4 / V.k) return n;
  }
  return null;
}

/** Bind the map to a canvas. Returns the cleanup. `onSelect`/`onExplore` come from actions, to avoid an import cycle. */
export function attach(cv: HTMLCanvasElement, onSelect: (id: string | null) => void, onExplore: (id: string) => void): () => void {
  canvas = cv; ctx = cv.getContext('2d');
  for (const n of G.nodes) measure(n);
  let drag: { n: Node | null; sx: number; sy: number; vx: number; vy: number; moved: boolean } | null = null;
  const ac = new AbortController(), on = { signal: ac.signal };
  cv.addEventListener('pointerdown', (ev) => {
    cv.setPointerCapture(ev.pointerId);
    drag = { n: nodeAt(ev.offsetX, ev.offsetY), sx: ev.offsetX, sy: ev.offsetY, vx: V.x, vy: V.y, moved: false };
    cv.classList.add('dragging');
  }, on);
  cv.addEventListener('pointermove', (ev) => {
    if (drag) {
      const dx = ev.offsetX - drag.sx, dy = ev.offsetY - drag.sy;
      if (Math.abs(dx) + Math.abs(dy) > 3) { drag.moved = true; userMoved = true; }
      if (!drag.moved) return;
      if (drag.n) { const [wx, wy] = toWorld(ev.offsetX, ev.offsetY); drag.n.fx = wx; drag.n.fy = wy; G.alpha = Math.max(G.alpha, 0.25); }
      else { V.x = drag.vx - dx / V.k; V.y = drag.vy - dy / V.k; }
      dirty = true;
      return;
    }
    const n = nodeAt(ev.offsetX, ev.offsetY), id = n ? n.id : null;
    if (id !== hover) { hover = id; dirty = true; cv.classList.toggle('over-node', !!n); }
  }, on);
  cv.addEventListener('pointerup', () => {
    cv.classList.remove('dragging');
    if (!drag) return;
    const { n, moved } = drag;
    if (n) { n.fx = n.fy = null; }
    drag = null;
    if (!moved) onSelect(n ? n.id : null);
  }, on);
  cv.addEventListener('pointerleave', () => { if (hover) { hover = null; dirty = true; } }, on);
  cv.addEventListener('dblclick', (ev) => { const n = nodeAt(ev.offsetX, ev.offsetY); if (n) onExplore(n.id); }, on);
  cv.addEventListener('wheel', (ev) => { ev.preventDefault(); zoomAt(ev.offsetX, ev.offsetY, Math.exp(-ev.deltaY * (ev.ctrlKey ? 0.01 : 0.0015))); }, { passive: false, signal: ac.signal });
  cv.addEventListener('keydown', (ev) => {
    const step = 60 / V.k;
    const keys: Record<string, [number, number]> = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, -step], ArrowDown: [0, step] };
    if (keys[ev.key]) { V.x += keys[ev.key][0]; V.y += keys[ev.key][1]; dirty = true; ev.preventDefault(); }
    else if (ev.key === '+' || ev.key === '=') zoomCenter(1.25);
    else if (ev.key === '-') zoomCenter(0.8);
  }, on);
  const ro = new ResizeObserver(resize);
  ro.observe(cv);
  resize();
  let raf = 0;
  const loop = (t: number) => { frame(t); raf = requestAnimationFrame(loop); };
  raf = requestAnimationFrame(loop);
  return () => { ac.abort(); ro.disconnect(); cancelAnimationFrame(raf); canvas = null; ctx = null; };
}

