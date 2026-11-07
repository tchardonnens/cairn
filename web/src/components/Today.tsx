import { useEffect, useState, type ReactNode } from 'react';
import { api, withProgressDefaults, type Attention, type Focus, type Job, type JobProgress, type Timeline, type WorkItem } from '../api';
import { loadTimeline, runAction, select, setTab } from '../actions';
import { get, set, useStore } from '../store';
import { ago, displayName } from '../util';
import { Fold, Ico, Linkify } from './bits';

export const CLOSED = /^(done|completed?|canceled|cancelled|duplicate|won'?t do|merged|closed)$/i;
const ACTIVE = /^(in progress|started|in review|open|draft)$/i;
const PR_KINDS = new Set(['pr', 'pull_request']);
export const DONE_STATUS = /^done\b/i;

type Kind = 'closed' | 'active' | 'todo';

/** Where everything stands: each item's kind, its open blockers, how urgent it is. */
function planTimeline(D: Timeline, A: Attention | null) {
  const byId = new Map(D.items.map((i) => [i.id, i]));
  const kids = new Map<string, string[]>();
  for (const i of D.items) if (i.parent && byId.has(i.parent)) (kids.get(i.parent) ?? kids.set(i.parent, []).get(i.parent)!).push(i.id);
  const kind = new Map<string, Kind>();
  const kindOf = (id: string, depth = 0): Kind => {
    const known = kind.get(id);
    if (known) return known;
    const i = byId.get(id)!;
    let k: Kind | null = i.state && CLOSED.test(i.state) ? 'closed' : PR_KINDS.has(i.type) || (i.state && ACTIVE.test(i.state)) ? 'active' : null;
    if (!k) { // a task without a state is as far along as its parts
      const ks = depth < 8 ? (kids.get(id) ?? []).map((c) => kindOf(c, depth + 1)) : [];
      k = ks.length && ks.every((x) => x === 'closed') ? 'closed' : ks.some((x) => x !== 'todo') ? 'active' : 'todo';
    }
    kind.set(id, k);
    return k;
  };
  D.items.forEach((i) => kindOf(i.id));
  const blockers = new Map<string, string[]>();
  for (const e of D.deps) (blockers.get(e.dst) ?? blockers.set(e.dst, []).get(e.dst)!).push(e.src);
  const waiting = (id: string) => (blockers.get(id) ?? []).filter((b) => kind.get(b) !== 'closed');
  const att = new Map<string, Attention['items'][number]>();
  for (const it of A?.items ?? []) { const o = att.get(it.entity); if (!o || it.severity < o.severity) att.set(it.entity, it); }
  // Lower is sooner: attention items by severity, then work in flight, then ready, then blocked.
  const score = (id: string) => kind.get(id) === 'closed' ? 99 : att.has(id) ? att.get(id)!.severity : waiting(id).length ? 6 : kind.get(id) === 'active' ? 3 : 4;
  const open = D.items.filter((i) => kind.get(i.id) !== 'closed').sort((a, b) => score(a.id) - score(b.id) || b.updated_at - a.updated_at);
  return { byId, kind, waiting, att, open };
}

/** `CON-2738`, `dashboard#62458` or the bare id, and the title without it. */
function workKey(i: { id: string; name: string }): [string, string] {
  const m = /^([A-Z][A-Z0-9]*-\d+|[\w.-]+#\d+):?\s*(.*)$/.exec(i.name);
  if (m && m[2]) return [m[1], m[2]];
  return [i.id.replace(/^[a-z_]+:/, ''), displayName(i)];
}

/** Leading "2026-11-05 23:00 CET, " or "done 2026-11-05, ": the row already says how fresh it is. */
const STAMP = /^(?:(done|EOD)\s+)?\d{4}-\d{2}-\d{2}(?:[ T]\d{1,2}:\d{2}(?::\d{2})?)?(?:\s*(?:[A-Z]{2,4}|UTC|Z))?(?:\s+EOD)?\s*[,:;.\u2014-]?\s*/i;
const unstamp = (t: string | undefined) => (t || '').replace(STAMP, '').replace(/^./, (c) => c.toUpperCase());

type FocusState = 'done' | 'waiting' | 'moving';
export function focusState(f: Focus): FocusState {
  if (f.status && DONE_STATUS.test(f.status.text)) return 'done';
  return f.blocked.length ? 'waiting' : 'moving';
}

// ------------------------------------------------------------------ refresh progress

const IC = {
  refresh: ['M20 11a8 8 0 0 0-14.6-4.5L4 8', 'M4 3v5h5', 'M4 13a8 8 0 0 0 14.6 4.5L20 16', 'M20 21v-5h-5'],
  clock: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M12 7v5l3 2'],
  play: ['M7 4l13 8-13 8z'],
  send: ['M21 3L10 14', 'M21 3l-7 18-4-7-7-4z'],
  memory: ['M4 6a8 3 0 1 0 16 0a8 3 0 1 0 -16 0', 'M4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6', 'M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3'],
  tool: ['M14.7 6.3a4 4 0 0 0 5 5L21 13l-8 8-3-3 8-8', 'M14.7 6.3L9 12', 'M3 21l6-6'],
  shell: ['M4 17l6-5-6-5', 'M12 19h8'],
  pen: ['M4 20h4L19 9l-4-4L4 16z', 'M13 7l4 4'],
  check: ['M5 12.5l4.5 4.5L19 7'],
  x: ['M6 6l12 12', 'M18 6L6 18'],
  note: ['M5 4h14v12H9l-4 4z'],
  coin: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M9 9.5c0-1.4 1.3-2 3-2s3 .6 3 2-1.3 1.8-3 2.2-3 .9-3 2.3 1.3 2 3 2 3-.6 3-2', 'M12 5.5v2', 'M12 16.5v2'],
};
type IconName = keyof typeof IC;
const ic = (name: IconName) => <Ico d={IC[name]} />;

// Steps of a refresh; /api/job/progress returns which one it reached (phase).
const STEPS: [IconName, string][] = [['clock', 'Queued'], ['play', 'Started'], ['send', 'Prompt sent'], ['memory', 'Reading memory'], ['tool', 'Checking sources'], ['pen', 'Writing focuses'], ['check', 'Finished']];
const ACT_ICON: Record<string, IconName> = { memory: 'memory', tool: 'tool', shell: 'shell', note: 'note' };
const isLive = (s: string) => s === 'queued' || s === 'running';

/** Poll the focus job's progress every 2s while it runs; once more when it ends, then reload the focuses. */
function useJobProgress(job: Job | null) {
  const id = job?.id, live = job ? isLive(job.state) : false;
  useEffect(() => {
    if (id == null) return;
    let stop = false, was = live;
    const tick = async () => {
      let p: JobProgress;
      try { p = withProgressDefaults(await api<JobProgress>('/api/job/progress?id=' + id)); } catch { return; }
      if (stop) return;
      set({ jobProgress: p });
      if (!isLive(p.job.state) && was) { was = false; clearInterval(t); loadTimeline(); }
    };
    tick();
    const t = setInterval(tick, 2000);
    if (!live) clearInterval(t);
    return () => { stop = true; clearInterval(t); };
  }, [id, live]);
}

const fmt = (n: number) => n >= 1e6 ? (n / 1e6).toFixed(n >= 1e7 ? 0 : 1) + 'M' : n >= 1e3 ? Math.round(n / 1e3) + 'k' : String(n || 0);
const dur = (s: number) => s >= 60 ? `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s` : `${s}s`;

/** What the refresh agent is doing: steps, a progress bar, tokens, tool calls and its latest actions. */
function JobCard({ job }: { job: Job }) {
  const P = useStore((s) => s.jobProgress);
  if (!P || P.job.id !== job.id) {
    const live = isLive(job.state);
    return (
      <section className={'jobcard' + (live ? ' running' : '')} data-state={job.state}>
        <span className="jhead">{ic(live ? 'refresh' : job.state === 'done' ? 'check' : 'x')}{live ? 'Refreshing focuses · starting' : `Last refresh ${job.state}`}</span>
      </section>
    );
  }
  const st = P.job.state, live = isLive(st), failed = st === 'failed' || st === 'canceled';
  const last = STEPS.length - 1;
  const pct = Math.round((100 * P.phase) / last);
  const ctx = P.context_window ? ` (${Math.round((100 * P.context) / P.context_window)}% context)` : '';
  const stat = (icon: IconName, label: string, value: ReactNode) => <span className="jstat">{ic(icon)}<b>{value}</b> {label}</span>;
  const body = (
    <>
      <div className="jsteps">{STEPS.map(([icon, label], i) => {
        const fail = failed && i === last;
        const s = fail ? 'failed' : i < P.phase || (!live && !failed) ? 'done' : i === P.phase && live ? 'now' : 'todo';
        return <span key={label} className="jstep" data-s={s}>{ic(fail ? 'x' : icon)}{fail ? st[0].toUpperCase() + st.slice(1) : label}</span>;
      })}</div>
      <div className={'jbar' + (live ? ' running' : '') + (failed ? ' failed' : '')} role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100} aria-label="Refresh progress">
        <span style={{ width: (failed ? 100 : pct) + '%' }} />
      </div>
      <div className="jstats">
        {stat('coin', 'tokens' + ctx, fmt(P.tokens))}
        {stat('tool', 'tool calls', P.tool_calls || 0)}
        {stat('clock', live ? 'elapsed' : 'took', dur(P.elapsed || 0))}
      </div>
      {P.activity.length ? (
        <ul className="jlog">{[...P.activity].reverse().slice(0, live ? 6 : 4).map((a, i) => (
          <li key={a.at + i} data-k={a.kind} className={i === 0 && live ? 'latest' : undefined}>{ic(ACT_ICON[a.kind] ?? 'note')}<span>{a.text}</span></li>))}
        </ul>
      ) : live ? <p className="muted small">{st === 'queued' ? 'Waiting for the job runner…' : 'Starting the agent…'}</p> : null}
    </>
  );
  const head = (
    <span className="jhead">{ic(live ? 'refresh' : failed ? 'x' : 'check')}
      {live ? `Refreshing focuses · ${STEPS[P.phase][1]}` : `Last refresh ${failed ? st : 'done'} · ${fmt(P.tokens)} tokens, ${P.tool_calls || 0} tool calls`}</span>
  );
  return (
    <section className={'jobcard' + (live ? ' running' : '')} data-state={st}>
      {live ? <>{head}{body}</> : <Fold id="today.lastjob" open={false} head={head}>{body}</Fold>}
    </section>
  );
}

// ------------------------------------------------------------------ Today

export function Today() {
  const F = useStore((s) => s.focuses);
  const timeline = useStore((s) => s.timeline);
  useJobProgress(F?.job ?? null);
  if (!F) return ( // still loading: a skeleton rather than "Nothing in flight"
    <div className="workview" id="timeline" aria-busy="true">
      <div className="today">
        <div className="skel" style={{ width: 140, height: 14, marginBottom: 10 }} />
        <div className="skel" style={{ width: 280, height: 34, marginBottom: 28 }} />
        {[4, 3].map((n, i) => (
          <section className="tsec" key={i}>
            <div className="skel" style={{ width: 120, height: 18, marginBottom: 12 }} />
            <div className="frows">{Array.from({ length: n }, (_, j) => <div key={j} className="skel" style={{ height: 20, margin: '13px 6px' }} />)}</div>
          </section>))}
      </div>
    </div>
  );
  const by: Record<FocusState, Focus[]> = { moving: [], waiting: [], done: [] };
  for (const f of F.focuses) by[focusState(f)].push(f);
  Object.values(by).forEach((l) => l.sort((a, b) => b.updated_at - a.updated_at));
  const job = F.job, running = !!job && isLive(job.state);
  const live = by.moving.length + by.waiting.length;
  const verdict = !live ? 'Nothing in flight'
    : [by.moving.length ? `${by.moving.length} moving` : null, by.waiting.length ? `${by.waiting.length} waiting on others` : null].filter(Boolean).join(', ');
  const group = (key: string, title: string, list: Focus[], fold = false) => {
    if (!list.length) return null;
    const head = <h3 className="tsec-head">{title}<span className="n">{list.length}</span></h3>;
    const body = <div className="frows">{list.map((f) => <FocusRow key={f.id} f={f} />)}</div>;
    return <section className="tsec">{fold ? <Fold id={'today.' + key} open={false} head={head}>{body}</Fold> : <>{head}{body}</>}</section>;
  };
  return (
    <div className="workview" id="timeline">
      <div className="today">
        <header className="today-head">
          <div>
            <p className="today-date">{new Date().toLocaleDateString([], { weekday: 'long', day: 'numeric', month: 'long' })}</p>
            <h2>{verdict}</h2>
          </div>
          <div className="today-tools">
            {job ? (
              <button type="button" className="link small" onClick={() => set({ jobDialog: job.id })}>
                {running ? `agent ${job.state}` : `${job.state === 'failed' ? 'last refresh failed' : 'refreshed'} ${ago(job.finished_at || job.created_at)}`}
              </button>
            ) : <span className="small">never refreshed</span>}
            <button type="button" className={'btn primary cta with-icon' + (running ? ' busy' : '')} disabled={running}
              onClick={() => runAction('refresh_focuses', {}, 'Refreshing focuses')}>{ic('refresh')}{running ? 'Refreshing…' : 'Refresh'}</button>
          </div>
        </header>
        {job ? <JobCard job={job} /> : null}
        {!F.focuses.length ? (
          <div className="today-empty"><p className="muted">Focuses are the threads you’re driving. Refresh asks an agent to group your latest memories into them and check GitHub, Linear and Slack.</p></div>
        ) : null}
        {group('moving', 'Moving', by.moving)}
        {group('waiting', 'Waiting on others', by.waiting)}
        {group('focus-done', 'Done', by.done, true)}
        {timeline && timeline.items.length ? (
          <section className="tsec all-work">
            <Fold id="today.work" open={false} head={<h3 className="tsec-head">All tracked work<span className="hint">tickets and pull requests, in order</span></h3>}>
              <Work D={timeline} />
            </Fold>
          </section>
        ) : null}
      </div>
    </div>
  );
}

/** "Prod backfill needs X (Quentin Verlhac, IAM; Fri)" -> who: "Quentin Verlhac", what: "Prod backfill needs X". */
function blocker(text: string) {
  const t = unstamp(text);
  const m = /^(.*?)\s*\(([^()]*)\)\s*\.?$/.exec(t);
  return m ? { who: m[2].split(/[,;]/)[0].trim(), what: m[1] } : { who: null, what: t };
}

/** Rows left open survive live re-renders and tab switches. */
const openFocus = new Set<string>();

/** One focus, one line: who it waits on, or what's next. Opening it adds the other blockers and its work. */
function FocusRow({ f }: { f: Focus }) {
  const [open, setOpen] = useState(openFocus.has(f.id));
  const state = focusState(f);
  const work = f.work.filter((w) => !(w.state && CLOSED.test(w.state)));
  const fresh = Math.max(f.updated_at, f.status ? f.status.at : 0);
  const bs = f.blocked.map((b) => ({ ...blocker(b.text), full: unstamp(b.text) }));
  const who = [...new Set(bs.map((b) => b.who).filter((w): w is string => !!w))];
  let head: ReactNode;
  if (state === 'waiting') head = who.length
    ? <><b>Waiting on </b>{who.slice(0, 2).join(' and ')}{who.length > 2 ? ` +${who.length - 2}` : ''}</>
    : <><b>Waiting: </b>{bs[0].what}</>;
  else if (state === 'done') head = f.status ? unstamp(f.status.text.replace(/^done\b\s*/i, '')) : 'Done';
  else head = f.next ? <><b>Next: </b>{unstamp(f.next.text)}</> : f.status ? unstamp(f.status.text) : <span className="muted">No status yet</span>;
  const tip = [f.status && unstamp(f.status.text), f.next && 'Next: ' + unstamp(f.next.text), ...bs.map((b) => 'Waiting: ' + b.full)].filter(Boolean).join('\n\n');
  return (
    <details className="frow" data-state={state} open={open}
      onToggle={(e) => { const o = e.currentTarget.open; if (o) openFocus.add(f.id); else openFocus.delete(f.id); setOpen(o); }}>
      <summary title={tip}>
        <span className="fdot" aria-hidden="true" />
        <span className="ftitle">{f.name}</span>
        <span className="fhead">{head}</span>
        <span className="fmeta">{ago(fresh).replace(' ago', '')}</span>
      </summary>
      <div className="fbody">
        {bs.map((b, i) => <p className="fbit blocked" key={i}>{b.who ? <><b>{b.who}</b> · </> : null}<Linkify text={b.what} /></p>)}
        {state === 'waiting' && f.next ? <p className="fbit next"><b>Then </b><Linkify text={unstamp(f.next.text)} /></p> : null}
        <div className="fwork">
          {work.map((w) => (
            <button key={w.id} type="button" className="wchip" data-k={w.state && /draft/i.test(w.state) ? 'draft' : 'active'}
              onClick={() => select(w.id)} title={`${w.name}${w.state ? ' · ' + w.state : ''}`}><span className="tkey">{workKey(w)[0]}</span></button>))}
          <button type="button" className="link small" onClick={() => select(f.id)}>Details</button>
        </div>
      </div>
    </details>
  );
}

/** All tracked tickets and PRs: what's next, what's stuck and on whom. */
function Work({ D }: { D: Timeline }) {
  const attention = useStore((s) => s.attention);
  const sel = useStore((s) => s.sel);
  const P = planTimeline(D, attention);
  const lane = new Map(D.lanes.map((l) => [l.id, l.name]));
  const unblocks = new Map<string, string[]>();
  for (const e of D.deps) if (P.kind.get(e.dst) !== 'closed') (unblocks.get(e.src) ?? unblocks.set(e.src, []).get(e.src)!).push(e.dst);
  const blocked = (i: WorkItem) => P.waiting(i.id).length > 0;
  // A wait worth watching: work already started, or held by something moving or owned elsewhere.
  const watch = (i: WorkItem) => P.kind.get(i.id) === 'active' || P.att.has(i.id)
    || P.waiting(i.id).some((b) => P.kind.get(b) === 'active' || P.byId.get(b)!.lane !== i.lane);
  const rest = P.open;
  const next = rest.filter((i) => !blocked(i) && (P.kind.get(i.id) === 'active' || P.att.has(i.id))).slice(0, 6);
  const parked = (i: WorkItem) => /^(backlog|triage|icebox|someday)$/i.test(i.state || '');
  const ready = rest.filter((i) => !blocked(i) && !next.includes(i) && P.kind.get(i.id) === 'todo' && !parked(i));
  next.push(...ready.splice(0, Math.max(0, 6 - next.length)));
  const waiting = rest.filter((i) => blocked(i) && watch(i));
  const later = rest.filter((i) => !next.includes(i) && !waiting.includes(i));
  const weekAgo = Date.now() / 1000 - 7 * 86400;
  const done = D.items.filter((i) => P.kind.get(i.id) === 'closed' && i.updated_at >= weekAgo).sort((a, b) => b.updated_at - a.updated_at);

  const status = (i: WorkItem): [string, string] => {
    const k = P.kind.get(i.id);
    if (k === 'closed') return ['done', i.state || 'done'];
    if (blocked(i)) return ['blocked', 'blocked'];
    if (k === 'active') return ['active', i.state || 'in progress'];
    return ['ready', i.state && !/^(todo|to do)$/i.test(i.state) ? i.state.toLowerCase() : 'ready'];
  };
  const pill = (i: WorkItem) => { const [k, t] = status(i); return <span className="pill" data-k={k}>{t.toLowerCase()}</span>; };
  const why = (i: WorkItem) => {
    const a = P.att.get(i.id);
    if (a) return a.reason;
    const keys = (unblocks.get(i.id) ?? []).map((d) => workKey(P.byId.get(d)!)[0]);
    return keys.length ? `Unblocks ${keys.slice(0, 3).join(', ')}${keys.length > 3 ? ` and ${keys.length - 3} more` : ''}` : null;
  };
  const meta = (i: WorkItem) => [i.lane !== i.id ? lane.get(i.lane) : null, ago(i.updated_at)].filter(Boolean).join(' · ');
  const moving: Record<string, number> = { active: 0, ready: 1, blocked: 2 };
  const Row = ({ i, extra }: { i: WorkItem; extra?: ReactNode }) => {
    const [key, title] = workKey(i);
    const att = P.att.get(i.id), reason = why(i);
    return (
      <li className={'trow' + (sel === i.id ? ' selected' : '')}>
        <button type="button" className="trow-main" onClick={() => select(i.id)} title={i.summary || i.name}>
          <span className="tkey">{key}</span><span className="ttitle">{title}</span>
          {att ? <span className="flag" data-sev={att.severity}>{att.label}</span> : null}
          {pill(i)}
        </button>
        <div className="trow-sub">
          {reason ? <span className="why">{reason.length > 140 ? reason.slice(0, 139) + '…' : reason}</span> : null}
          <span className="meta">{meta(i)}</span>
        </div>
        {extra}
      </li>
    );
  };
  const Blockers = ({ i }: { i: WorkItem }) => {
    const all = P.waiting(i.id).sort((a, b) => moving[status(P.byId.get(a)!)[0]] - moving[status(P.byId.get(b)!)[0]]);
    const shown = all.length > 4 ? all.slice(0, 3) : all;
    return (
      <ul className="blockers">
        {shown.map((b) => {
          const bi = P.byId.get(b)!, [key, title] = workKey(bi), other = bi.lane !== i.lane;
          return (
            <li key={b} className={other ? 'other' : ''}>
              <span className="elbow" aria-hidden="true" /><span className="by">blocked by</span>
              <button type="button" className="link" onClick={() => select(b)} title={bi.name}><span className="tkey">{key}</span> {title}</button>
              {pill(bi)}
              <span className="meta">{[other ? lane.get(bi.lane) : null, `quiet ${ago(bi.updated_at).replace(' ago', '')}`].filter(Boolean).join(' · ')}</span>
            </li>
          );
        })}
        {all.length > shown.length ? <li className="more"><button type="button" className="link small" onClick={() => select(i.id)}>and {all.length - shown.length} more blockers</button></li> : null}
      </ul>
    );
  };
  const section = (key: string, title: string, hint: string | null, items: WorkItem[], withBlockers = false, fold = false) => {
    if (!items.length) return null;
    const head = <h3 className="tsec-head">{title}<span className="n">{items.length}</span>{hint ? <span className="hint">{hint}</span> : null}</h3>;
    const list = <ul className="tlist">{items.map((i) => <Row key={i.id} i={i} extra={withBlockers ? <Blockers i={i} /> : undefined} />)}</ul>;
    return <section className="tsec">{fold ? <Fold id={'today.' + key} head={head}>{list}</Fold> : <>{head}{list}</>}</section>;
  };
  return (
    <div className="work">
      {section('next', 'Next', 'in order', next)}
      {section('waiting', 'Waiting', 'held by something else', waiting, true)}
      {section('later', 'Later', 'not started, or waiting on work that isn’t moving', later, false, true)}
      {section('done', 'Done this week', null, done, false, true)}
    </div>
  );
}

/** Project status at a glance: done / in progress / to do, and what can start now. */
export function WorkProgress() {
  const D = useStore((s) => s.timeline);
  const A = useStore((s) => s.attention);
  if (!D || !D.items.length || !get().project) return null;
  const P = planTimeline(D, A);
  const n: Record<Kind, number> = { closed: 0, active: 0, todo: 0 };
  for (const k of P.kind.values()) n[k]++;
  const ready = P.open.filter((i) => P.kind.get(i.id) === 'todo' && !P.waiting(i.id).length).length;
  const total = D.items.length, pct = (k: Kind) => `${(100 * n[k]) / total}%`;
  return (
    <div className="progress">
      <div className="bar-track" role="img" aria-label={`${n.closed} done, ${n.active} in progress, ${n.todo} to do`}>
        <span className="seg closed" style={{ width: pct('closed') }} /><span className="seg active" style={{ width: pct('active') }} />
      </div>
      <p className="small muted"><strong>{n.closed}/{total} done</strong> · {n.active} in progress · {n.todo} to do · <button type="button" className="link small" onClick={() => setTab('timeline')}>{ready} ready to start</button></p>
    </div>
  );
}

/** Open focuses, for the nav badge. */
export const openFocusCount = (F: { focuses: Focus[] } | null) => (F ? F.focuses.filter((f) => !(f.status && DONE_STATUS.test(f.status.text))).length : 0);
