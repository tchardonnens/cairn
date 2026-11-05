import { $, api, h } from './core.js';
import { select } from './panel.js';

/** How much cairn gets used: graph activity and cairn calls in Codex session logs. */
export async function renderUsage() {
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
