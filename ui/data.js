import { $, UI, api, reduceMotion } from './core.js';
import { setGraph } from './map.js';
import { refresh, renderLegend, renderPanel, renderStatus, runSearch, setProject } from './panel.js';

// ------------------------------------------------------------------ data

export async function loadProjects() {
  try { UI.projects = await api('/api/projects'); } catch { UI.projects = null; return; }
  // The chosen project was renamed away or forgotten: back to the whole map.
  const P = UI.projects;
  // Never chose a view: start on mine when cairn knows who you are.
  if (UI.project == null) UI.project = P.me ? P.mine : '';
  const known = UI.project === P.none ? P.unassigned > 0 : UI.project === P.mine ? !!P.me : P.projects.some((p) => p.id === UI.project);
  if (UI.project && !known) setProject('', false);
}

export async function loadGraph() {
  const p = new URLSearchParams();
  if (UI.focus) { p.set('focus', UI.focus); p.set('depth', '2'); }
  else if (UI.project) p.set('project', UI.project);
  const keep = [...UI.keep, UI.sel].filter(Boolean);
  if (keep.length) p.set('include', keep.join(','));
  const data = await api('/api/graph?' + p);
  setGraph(data);
}

export async function loadStats() {
  UI.stats = await api('/api/stats');
  renderStatus();
  renderLegend();
}

export async function loadNode() {
  if (!UI.sel) { UI.node = null; return; }
  try {
    UI.node = await api('/api/node?id=' + encodeURIComponent(UI.sel));
  } catch {
    UI.sel = null; // forgotten elsewhere
    UI.node = null;
  }
}

/** Reload stats, map and selection (and re-run the active search). */
export async function refreshCore() {
  await loadProjects();
  await Promise.all([loadStats(), loadGraph(), loadNode()]);
  if (UI.query) await runSearch(false);
  renderPanel();
  UI.dirty = true;
}

export async function poll() {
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
