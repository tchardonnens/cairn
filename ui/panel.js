import { $, G, UI, ago, api, h, plural, postAction, relText, toast, tool } from './core.js';
import { loadGraph, loadNode, loadProjects, refreshCore } from './data.js';
import { ICONS, centerOn, displayName, fit, iconEl } from './map.js';
import { loadTimeline, workProgress } from './today.js';

// ------------------------------------------------------------------ actions

export async function act(fn, done) {
  try {
    await fn();
    if (done) toast(done);
    await refresh();
  } catch (e) {
    toast(e.message, true);
  }
}

export async function select(id) {
  UI.sel = id;
  UI.editing = null;
  if (id && !G.byId.has(id)) { UI.keep.add(id); await loadGraph(); }
  await loadNode();
  renderPanel();
  centerOn(G.byId.get(UI.sel));
  UI.dirty = true;
}

export async function explore(id) {
  UI.focus = id;
  UI.sel = id;
  await loadGraph();
  await loadNode();
  renderFocus();
  renderPanel();
  fit();
}

export async function showAll() {
  UI.focus = null;
  await loadGraph();
  renderFocus();
  fit();
}

export async function runSearch(render = true) {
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
  UI.dirty = true;
  if (render) { UI.sel = null; UI.node = null; renderPanel(); }
}

export function clearSearch() {
  UI.query = ''; $('#q').value = ''; UI.search = null; UI.matches = null; UI.keep.clear();
  renderPanel(); UI.dirty = true;
}

// ------------------------------------------------------------------ header

export function renderStatus() {
  const s = UI.stats, el = $('#status');
  el.replaceChildren();
  if (!s) return;
  el.append(h('span', { title: s.db }, `${plural(s.entities, 'entity', 'entities')}, ${plural(s.facts, 'fact', 'facts')}`));
  if (s.stale > 0) {
    el.append(h('button', { class: 'check', type: 'button', onclick: () => { UI.sel = null; UI.node = null; clearSearch(); } }, `${s.stale} to check`));
  }
  el.append(h('span', { class: 'live on', title: 'Changes made by agents appear here automatically' }, 'Live'));
}

export function renderLegend() {
  const el = $('#legend');
  el.replaceChildren();
  for (const t of UI.stats ? UI.stats.types : []) {
    const shown = !UI.hidden.has(t.type);
    el.append(h('button', {
      type: 'button', 'aria-pressed': String(shown), title: shown ? `Hide ${t.type}` : `Show ${t.type}`,
      onclick: () => {
        if (shown) UI.hidden.add(t.type); else UI.hidden.delete(t.type);
        try { localStorage.setItem('cairn.hidden', JSON.stringify([...UI.hidden])); } catch { /* storage unavailable */ }
        G.alpha = Math.max(G.alpha, 0.5); UI.refit = !UI.sel; // re-lay out without the hidden type
        renderLegend(); UI.dirty = true;
      },
    }, iconEl(t.type), t.type, h('span', { class: 'count' }, t.count)));
  }
}

export function renderFocus() {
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
export const BRANDS = [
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

export const URL_RE = /https?:\/\/[^\s<>"'`)\]]+/g;

/** A short, human label for a link: `dashboard#71679`, `CON-3566`, a Notion page title. */
export function linkLabel(u) {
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
export function linkChip(raw) {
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
export function linkify(text) {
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

export const isUrl = (s) => /^https?:\/\//i.test(s || '');

/** A fact's source: a link chip for a URL (unless already shown in its text or as the entity's link), else the path. */
export function sourceEl(f, n) {
  if (!f.source) return null;
  if (!isUrl(f.source)) return h('span', { class: 'source' }, f.source);
  return f.text.includes(f.source) || (n && n.aliases.includes(f.source)) ? null : linkChip(f.source);
}

// ------------------------------------------------------------------ panel

export function renderPanel() {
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
export function setProject(id, reload = true) {
  UI.project = id;
  UI.timeline = null;
  try { localStorage.setItem('cairn.project', id); } catch { /* storage unavailable */ }
  if (!reload) return;
  UI.focus = null; $('#focus').hidden = true;
  UI.sel = null; UI.node = null;
  UI.overview = null;
  // A different set of entities: lay it out afresh and fit it, like a first load,
  // instead of keeping positions from the previous view.
  G.byId = new Map(); G.nodes = []; G.edges = []; G.adj = new Map();
  refresh();
}

export function currentProject() {
  const P = UI.projects;
  if (!P || !UI.project) return null;
  if (UI.project === P.none) return { id: P.none, name: 'Not in a project', entities: P.unassigned, none: true };
  if (UI.project === P.mine && P.me) return { id: P.mine, name: 'My team', entities: P.me.entities, mine: true, me: P.me };
  return P.projects.find((p) => p.id === UI.project) || null;
}

/** Project switcher at the top of the sidebar, once the graph has project entities. */
export function projectPicker() {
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

export function entityButton(id, name, type) {
  return h('button', { type: 'button', class: type ? 'link with-icon' : 'link', onclick: () => select(id) }, type ? iconEl(type) : null, h('span', null, displayName({ id, name })));
}

/** A section that folds away. Its open state survives re-renders and reloads. */
export function collapsible(key, heading, ...body) {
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
export function armed(label, confirmLabel, fn, cls = 'btn danger') {
  const b = h('button', { type: 'button', class: cls }, label);
  let timer;
  b.addEventListener('click', () => {
    if (b.classList.contains('armed')) { clearTimeout(timer); fn(); return; }
    b.classList.add('armed'); b.textContent = confirmLabel;
    timer = setTimeout(() => { b.classList.remove('armed'); b.textContent = label; }, 4000);
  });
  return b;
}

export function idsDatalist() {
  const dl = h('datalist', { id: 'known-ids' });
  for (const n of G.nodes) dl.append(h('option', { value: n.id }, n.name));
  return dl;
}

export function typesDatalist() {
  const dl = h('datalist', { id: 'known-types' });
  for (const t of UI.stats ? UI.stats.types : []) dl.append(h('option', { value: t.type }));
  return dl;
}

export function entityView(n) {
  const out = [];
  const back = UI.search
    ? h('p', null, h('button', { type: 'button', class: 'link small', onclick: () => { UI.sel = null; UI.node = null; renderPanel(); UI.dirty = true; } }, `Back to results for “${UI.query}”`))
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

export function factItem(n, f, isMatch) {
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

export function newFactForm(n) {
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

export function newRelForm(n) {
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

export function entityForm(n) {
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
export const VIA = {
  id: ['Name', 'Matches its id, name or another name'],
  exact: ['Exact text', 'Contains exactly what you typed'],
  keyword: ['Words', 'Shares words with your search, spelling mistakes forgiven'],
  semantic: ['Meaning', 'Similar in meaning, even with different words'],
};

/** Text with the searched words highlighted, built as nodes (never as HTML). */
export function marked(text, words) {
  if (!words.length) return text;
  const re = new RegExp(`(${words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`, 'ig');
  return text.split(re).map((part, i) => (i % 2 ? h('mark', null, part) : part));
}

export function viaLabels(via, inline = false) {
  const list = (via || []).filter((v) => VIA[v]);
  if (!list.length) return null;
  return h(inline ? 'span' : 'div', { class: 'via' + (inline ? ' inline' : ''), 'aria-label': 'Found by: ' + list.map((v) => VIA[v][0]).join(', ') },
    list.map((v) => h('span', { class: 'via-tag via-' + v, title: VIA[v][1] }, VIA[v][0])));
}

export function resultsView(s) {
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

export function overviewView() {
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
  if (UI.attention) out.push(...attentionView(UI.attention));
  const ov = UI.overview;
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

export const SEVERITY = ['Act now', 'Soon', 'Worth knowing'];
export const JOB_LIVE = new Set(['queued', 'running']);

/** What needs doing, with one-click agent runs, and the agent jobs started from it. */
export function attentionView(A) {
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

export async function copyText(text, done) {
  try { await navigator.clipboard.writeText(text); toast(done); } catch { toast('Copy failed: clipboard unavailable', true); }
}

/** A job's prompt and log, in a dialog. */
export async function showJob(id) {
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

export const PR_ORDER = ['in review', 'open', 'draft', 'merged', 'closed'];

/** Tracked pull requests, grouped by state: what's moving first. */
export function pullRequests(prs) {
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

/** Full refresh, after edits and live changes: everything, plus the overview lists. */
export async function refresh() {
  if (UI.project == null) await loadProjects(); // the default view depends on who you are
  const ovq = UI.project ? '?project=' + encodeURIComponent(UI.project) : '';
  const [ov, att] = await Promise.all([
    api('/api/overview' + ovq).catch(() => null),
    api('/api/attention' + ovq).catch(() => null),
    refreshCore(),
  ]);
  UI.overview = ov;
  UI.attention = att;
  if (!UI.sel && !UI.search) renderPanel();
  await loadTimeline();
}
