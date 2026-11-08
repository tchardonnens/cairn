import { api, postAction, scopeQuery } from './api';
import type { Attention, Entity, Focuses, Graph, Overview, Projects, Search, Stats, Timeline } from './api';
import { get, memoryTab, set, type Tab } from './store';
import { centerOn, fit, hasNode, resetGraph, setGraph } from './graph';
import { save } from './util';

const keep = new Set<string>(); // ids to keep loaded on the map (search results, selection)
let toastN = 0;

export function toast(msg: string, error = false) { set({ toast: { msg, error, n: ++toastN } }); }

export async function act(fn: () => Promise<unknown>, done?: string) {
  try { await fn(); if (done) toast(done); await refresh(); } catch (e) { toast((e as Error).message, true); }
}
export const runAction = (name: string, args: Record<string, unknown>, done: string) => act(() => postAction(name, args), done);

export async function copyText(text: string, done: string) {
  try { await navigator.clipboard.writeText(text); toast(done); } catch { toast('Copy failed: clipboard unavailable', true); }
}

// ------------------------------------------------------------------ loading

async function loadProjects() {
  let P: Projects;
  try { P = await api<Projects>('/api/projects'); } catch { set({ projects: null }); return; }
  let project = get().project;
  // Never chose a view: start on mine when cairn knows who you are.
  if (project == null) project = P.me ? P.mine : '';
  // The chosen project was renamed away or forgotten: back to the whole map.
  const known = project === P.none ? P.unassigned > 0 : project === P.mine ? !!P.me : P.projects.some((p) => p.id === project);
  if (project && !known) { project = ''; save('cairn.project', ''); }
  set({ projects: P, project });
}

export async function loadGraph() {
  const s = get();
  const p = new URLSearchParams();
  if (s.focus) { p.set('focus', s.focus); p.set('depth', '2'); }
  else if (s.project) p.set('project', s.project);
  const ids = [...keep, s.sel].filter(Boolean);
  if (ids.length) p.set('include', ids.join(','));
  const g = await api<Graph>('/api/graph?' + p);
  setGraph(g);
  set({ graphShown: g.nodes.length, graphTotal: g.total });
}

async function loadNode() {
  const sel = get().sel;
  if (!sel) { set({ node: null }); return; }
  try { set({ node: await api<Entity>('/api/node?id=' + encodeURIComponent(sel)) }); }
  catch { set({ sel: null, node: null }); } // forgotten elsewhere
}

export async function loadTimeline() {
  const q = scopeQuery(get().project ?? '');
  const [timeline, focuses] = await Promise.all([api<Timeline>('/api/timeline' + q).catch(() => null), api<Focuses>('/api/focuses').catch(() => null)]);
  set({ timeline, focuses });
}

/** Everything: projects, stats, map, selection, search, overview, attention and Today. */
export async function refresh() {
  await loadProjects();
  const q = scopeQuery(get().project ?? '');
  const [overview, attention, stats, prs] = await Promise.all([
    api<Overview>('/api/overview' + q).catch(() => null),
    api<Attention>('/api/attention' + q).catch(() => null),
    api<Stats>('/api/stats').catch(() => null),
    api<Record<string, string>>('/api/prs').catch(() => get().prs),
    loadGraph(), loadNode(), loadTimeline(),
  ]);
  set({ overview, attention, stats, prs });
  if (get().query.trim()) await runSearch();
}

let version: string | null = null;
export async function poll() {
  if (document.hidden) return;
  try {
    const v = (await api<{ version: string }>('/api/version')).version;
    if (version !== null && v !== version) {
      version = v;
      await refresh();
      set({ updatedAt: new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) });
    }
    version = v;
  } catch { /* server gone; keep the page as is */ }
}

// ------------------------------------------------------------------ navigation

export function setTab(tab: Tab) {
  save('cairn.tab', tab);
  set({ tab });
}

export async function select(id: string | null) {
  if (id && !memoryTab()) setTab('map'); // entity details live next to the memory views
  set({ sel: id });
  if (id && !hasNode(id)) { keep.add(id); await loadGraph(); }
  await loadNode();
  if (id) centerOn(id);
}

export async function explore(id: string) {
  set({ focus: id, sel: id });
  await loadGraph();
  await loadNode();
  fit();
}

export async function showAll() {
  set({ focus: null });
  await loadGraph();
  fit();
}

export function openOverview() {
  if (!memoryTab()) setTab('map');
  set({ overviewOpen: true, sel: null, node: null });
}

/** Close the side panel: drop the selection and the overview. */
export function closePanel() { set({ overviewOpen: false, sel: null, node: null }); }

/** Narrow the map to one project's entities ('' = whole map). */
export function setProject(id: string) {
  save('cairn.project', id);
  // A different set of entities: lay it out afresh and fit it, like a first load.
  resetGraph();
  set({ project: id, timeline: null, focus: null, sel: null, node: null, overview: null });
  refresh();
}

// ------------------------------------------------------------------ search

let searchSeq = 0;
export async function runSearch() {
  const q = get().query.trim();
  if (!q) { set({ search: null, matches: null }); return; }
  const seq = ++searchSeq;
  let search: Search;
  try { search = await api<Search>('/api/search?' + new URLSearchParams({ q, limit: '25' })); }
  catch (e) { search = { results: [], notes: [], error: (e as Error).message }; }
  if (seq !== searchSeq) return; // a newer search is on its way
  set({ search, matches: new Set(search.results.map((r) => r.id)) });
  const missing = search.results.filter((r) => !hasNode(r.id));
  if (missing.length) { for (const r of missing) keep.add(r.id); await loadGraph(); }
}

export function setQuery(query: string) { set({ query }); }

export function clearSearch() {
  keep.clear();
  set({ query: '', search: null, matches: null, searchOpen: false });
}

export function openSearch() { set({ searchOpen: true }); }
