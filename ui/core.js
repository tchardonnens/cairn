// cairn UI. All graph text comes from agents, so it is only ever inserted as text
// (textContent / createTextNode), never as HTML.

export const TOKEN = document.querySelector('meta[name="cairn-token"]').content;
export const $ = (s) => document.querySelector(s);
export const reduceMotion = matchMedia('(prefers-reduced-motion: reduce)');
export const darkScheme = matchMedia('(prefers-color-scheme: dark)');

// ------------------------------------------------------------------ helpers

export function h(tag, props, ...kids) {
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

export async function api(path) {
  const r = await fetch(path, { cache: 'no-store' });
  const j = await r.json().catch(() => ({ error: r.statusText }));
  if (!r.ok) throw new Error(j.error || r.statusText);
  return j;
}

export async function tool(name, args) {
  const r = await fetch('/api/tool/' + name, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Cairn-Token': TOKEN },
    body: JSON.stringify(args),
  });
  const j = await r.json().catch(() => ({ error: r.statusText }));
  if (!r.ok || j.error) throw new Error(j.error || r.statusText);
  return j.text;
}

export async function postAction(name, args) {
  const r = await fetch('/api/action/' + name, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Cairn-Token': TOKEN },
    body: JSON.stringify(args),
  });
  const j = await r.json().catch(() => ({ error: r.statusText }));
  if (!r.ok || j.error) throw new Error(j.error || r.statusText);
  return j.text;
}

export function hash(s) {
  let x = 2166136261;
  for (let i = 0; i < s.length; i++) { x ^= s.charCodeAt(i); x = Math.imul(x, 16777619); }
  return x >>> 0;
}
export function rand(s) { return (hash(s) % 100000) / 100000; }

export function ago(ts) {
  const s = Math.max(0, Date.now() / 1000 - ts);
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  if (s < 86400 * 14) { const d = Math.floor(s / 86400); return d === 1 ? 'yesterday' : `${d} days ago`; }
  return new Date(ts * 1000).toLocaleDateString();
}

export const relText = (r) => r.replace(/_/g, ' ');
export const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;

export let toastTimer;
export function toast(msg, isError) {
  const t = $('#toast');
  t.textContent = msg;
  t.classList.toggle('error', !!isError);
  t.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.remove('show'), isError ? 6000 : 2200);
}


// ------------------------------------------------------------------ theme

export const PALETTE = {
  light: ['#3b82f6', '#f59e0b', '#10b981', '#ec4899', '#8b5cf6', '#06b6d4', '#84cc16', '#f97316', '#6366f1', '#14b8a6', '#ef4444', '#a855f7'],
  dark: ['#60a5fa', '#fbbf24', '#34d399', '#f472b6', '#a78bfa', '#22d3ee', '#a3e635', '#fb923c', '#818cf8', '#2dd4bf', '#f87171', '#c084fc'],
};
export const T = {};
export function readTheme() {
  const cs = getComputedStyle(document.documentElement);
  const v = (n) => cs.getPropertyValue(n).trim();
  Object.assign(T, {
    mist: v('--mist'), paper: v('--paper'), ink: v('--granite'), slate: v('--slate'),
    edge: v('--edge'), trail: v('--trail'), lichen: v('--lichen'),
    font: v('--font'), palette: darkScheme.matches ? PALETTE.dark : PALETTE.light,
  });
  typeColor.cache = new Map();
  UI.dirty = true;
}

/** Colour per type: stable hash slot, linear probing among the types we know. */
export function typeColor(type) {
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

export const G = { nodes: [], edges: [], byId: new Map(), adj: new Map(), alpha: 0, total: 0 };
export const V = { x: 0, y: 0, k: 1, w: 0, h: 0, dpr: 1 };
export const UI = {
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
  dirty: true,        // the map needs redrawing
  refit: false,       // fit the map once the layout settles
  overview: null,     // /api/overview for the panel home
  attention: null,    // /api/attention
};

export const canvas = $('#graph');
export const ctx = canvas.getContext('2d');

export function readSaved(key) {
  try { return localStorage.getItem(key); } catch { return null; }
}
