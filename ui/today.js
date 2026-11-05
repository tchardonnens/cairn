import { $, UI, ago, api, h, postAction } from './core.js';
import { displayName } from './map.js';
import { act, collapsible, linkify, refresh, renderPanel, select, showJob } from './panel.js';
import { renderLatent } from './latent.js';
import { renderUsage } from './usage.js';

// ------------------------------------------------------------------ timeline

export const CLOSED = /^(done|completed?|canceled|cancelled|duplicate|won'?t do|merged|closed)$/i;
export const ACTIVE = /^(in progress|started|in review|open|draft)$/i;
export const PR_KINDS = new Set(['pr', 'pull_request']);

export async function loadTimeline() {
  const q = UI.project ? '?project=' + encodeURIComponent(UI.project) : '';
  const [t, f] = await Promise.all([api('/api/timeline' + q).catch(() => null), api('/api/focuses').catch(() => null)]);
  UI.timeline = t; UI.focuses = f;
  renderTabs();
  if (!UI.sel && !UI.search) renderPanel(); // the overview shows progress
}

/**
 * Where everything stands: each item's kind (closed / active / todo), its open
 * blockers, how urgent it is, the item to work on now and the order after it.
 */
export function planTimeline(D, A) {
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
export function workKey(i) {
  const m = /^([A-Z][A-Z0-9]*-\d+|[\w.-]+#\d+):?\s*(.*)$/.exec(i.name);
  if (m && m[2]) return [m[1], m[2]];
  return [i.id.replace(/^[a-z_]+:/, ''), displayName(i)];
}

export const DONE_STATUS = /^done\b/i;

/** Leading "2026-11-05 23:00 CET, " or "done 2026-11-05, ": the row already says how fresh it is. */
export const STAMP = /^(?:(done|EOD)\s+)?\d{4}-\d{2}-\d{2}(?:[ T]\d{1,2}:\d{2}(?::\d{2})?)?(?:\s*(?:[A-Z]{2,4}|UTC|Z))?(?:\s+EOD)?\s*[,:;.\u2014-]?\s*/i;
export const unstamp = (t) => (t || '').replace(STAMP, '').replace(/^./, (c) => c.toUpperCase());

/** Where a focus stands: done, waiting on someone else, or moving. */
export function focusState(f) {
  if (f.status && DONE_STATUS.test(f.status.text)) return 'done';
  return f.blocked.length ? 'waiting' : 'moving';
}

/** Today: one line per focus, grouped by where it stands; a row opens to the full story. */
export function renderTimeline() {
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
export function blocker(text) {
  const t = unstamp(text);
  const m = /^(.*?)\s*\(([^()]*)\)\s*\.?$/.exec(t);
  if (!m) return { who: null, what: t };
  return { who: m[2].split(/[,;]/)[0].trim(), what: m[1] };
}

/** One focus, one line: who it waits on, or what's next. Opening it adds the other blockers and its work. */
export function focusRow(f) {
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
export function renderWork() {
  const D = UI.timeline;
  if (!D || !D.items.length) return null;
  const P = planTimeline(D, UI.attention);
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
export function workProgress() {
  const D = UI.timeline;
  if (!D || !D.items.length || !UI.project) return null;
  const P = planTimeline(D, UI.attention);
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

export function setTab(tab) {
  UI.tab = tab;
  try { localStorage.setItem('cairn.tab', tab); } catch { /* storage unavailable */ }
  renderTabs();
}

export function renderTabs() {
  const tab = ['map', 'usage', 'latent'].includes(UI.tab) ? UI.tab : 'timeline';
  const open = UI.focuses ? UI.focuses.focuses.filter((f) => !(f.status && DONE_STATUS.test(f.status.text))).length : 0;
  $('#tabMap').setAttribute('aria-selected', String(tab === 'map'));
  $('#tabTimeline').setAttribute('aria-selected', String(tab === 'timeline'));
  $('#tabUsage').setAttribute('aria-selected', String(tab === 'usage'));
  $('#tabLatent').setAttribute('aria-selected', String(tab === 'latent'));
  $('#tabTimeline').textContent = open ? `Today (${open})` : 'Today';
  $('#timeline').hidden = tab !== 'timeline';
  $('#usage').hidden = tab !== 'usage';
  $('#latent').hidden = tab !== 'latent';
  if (tab === 'timeline') renderTimeline();
  if (tab === 'usage') renderUsage();
  if (tab === 'latent') renderLatent();
}
