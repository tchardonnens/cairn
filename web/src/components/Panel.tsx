import { useEffect, useRef, useState, type ReactNode } from 'react';
import type { Attention, Entity, Fact, Overview } from '../api';
import { closePanel, copyText, explore, openSearch, runAction, select, setProject, setTab, toast } from '../actions';
import { get, memoryTab, set, useStore } from '../store';
import { ago, displayName, isUrl, plural, relText } from '../util';
import { EntityButton, Fold, LinkChip, Linkify, TypeIcon } from './bits';
import { WorkProgress } from './Today';

/** The right panel: an entity's details, or the overview. Only on the memory tabs. */
export function Panel() {
  const s = useStore((s) => s);
  const ref = useRef<HTMLElement>(null);
  const open = memoryTab(s) && (!!s.sel || s.overviewOpen);
  // Stay mounted for the slide-out, showing what was there when it closed.
  const [shown, setShown] = useState(open);
  const last = useRef<ReactNode>(null);
  useEffect(() => { document.body.classList.toggle('panel-closed', !open); }, [open]);
  useEffect(() => {
    if (open) { setShown(true); return; }
    const t = setTimeout(() => setShown(false), 200);
    return () => clearTimeout(t);
  }, [open]);
  useEffect(() => { if (ref.current) ref.current.scrollTop = 0; }, [s.node?.id]);
  if (open) last.current = s.sel ? (s.node ? <EntityView n={s.node} /> : <EntitySkeleton />) : <OverviewView />;
  if (!open && !shown) return null;
  return (
    <aside className={open ? 'panel' : 'panel closing'} id="panel" ref={ref} inert={!open}>
      <button type="button" className="panel-close" aria-label="Close panel" title="Close (Esc)" onClick={closePanel}>×</button>
      {last.current}
    </aside>
  );
}

function sourceEl(f: { source: string | null; text: string }, n?: Entity) {
  if (!f.source) return null;
  if (!isUrl(f.source)) return <span className="source">{f.source}</span>;
  return f.text.includes(f.source) || (n && n.aliases.includes(f.source)) ? null : <LinkChip url={f.source} />;
}

function EntitySkeleton() {
  return (
    <div aria-busy="true" aria-label="Loading">
      <div className="skel" style={{ width: '70%', height: 26, marginBottom: 12 }} />
      <div className="skel" style={{ width: '45%', height: 14, marginBottom: 20 }} />
      <div className="skel" style={{ height: 52, marginBottom: 32 }} />
      {[90, 75, 85, 60].map((w, i) => <div key={i} className="skel" style={{ width: w + '%', height: 14, marginBottom: 12 }} />)}
    </div>
  );
}

function EntityView({ n }: { n: Entity }) {
  const search = useStore((s) => s.search);
  const query = useStore((s) => s.query);
  const matched = new Set<number>();
  for (const r of search?.results ?? []) if (r.id === n.id) for (const f of r.matched) matched.add(f.id);
  const aka = n.aliases.filter((a) => a.toLowerCase() !== n.name.toLowerCase() && a !== n.id && !isUrl(a));
  const urls = n.aliases.filter(isUrl);
  return (
    <>
      {search ? <p><button type="button" className="link small" onClick={openSearch}>Back to results for “{query}”</button></p> : null}
      <h2>{displayName(n)}</h2>
      <div className="identity">
        <span className="type"><TypeIcon type={n.type} />{n.type}</span>
        <code className="id" title="Copy id">{n.id}</code>
        <button type="button" className="link small" onClick={() => copyText(n.id, 'Id copied')}>Copy id</button>
        {n.pinned ? <span>Pinned</span> : null}
      </div>
      {n.summary ? <p className="summary"><Linkify text={n.summary} /></p> : <p className="muted">No summary yet.</p>}
      {urls.length ? <p className="links">{urls.map((u) => <LinkChip key={u} url={u} />)}</p> : null}
      {aka.length ? <p className="muted small">Also known as {aka.join(', ')}</p> : null}
      <p className="muted small">Updated {ago(n.updated_at)}, first remembered {ago(n.created_at)}</p>
      <div className="actions"><button type="button" className="btn" onClick={() => explore(n.id)}>Explore around</button></div>

      <h3>Facts<span className="n">{n.fact_list.length}</span></h3>
      {!n.fact_list.length ? <p className="muted">Nothing recorded about this yet.</p> : null}
      <ul className="list">{n.fact_list.map((f) => <FactItem key={f.id} f={f} n={n} matched={matched.has(f.id)} />)}</ul>

      <h3>Connections<span className="n">{n.outgoing.length + n.incoming.length}</span></h3>
      {!n.outgoing.length && !n.incoming.length ? <p className="muted">Not connected to anything yet.</p> : null}
      <ul className="list">
        {n.outgoing.map((r) => (
          <li className="rel" key={'o' + r.rel + r.id}>
            <span className="verb">{relText(r.rel)}</span><EntityButton id={r.id} name={r.name} type={r.type} />
            {r.stale ? <span className="stale-note small">Source changed</span> : null}
          </li>))}
        {n.incoming.map((r) => (
          <li className="rel" key={'i' + r.rel + r.id}>
            <EntityButton id={r.id} name={r.name} type={r.type} /><span className="verb">{relText(r.rel)} this</span>
            {r.stale ? <span className="stale-note small">Source changed</span> : null}
          </li>))}
      </ul>
      {n.history.length ? (
        <details className="history">
          <summary>Earlier versions ({n.history.length})</summary>
          <ul className="list small">{n.history.map((f, i) => <li key={i}><s>{f.text}</s><div>Replaced {ago(f.retired_at)}</div></li>)}</ul>
        </details>
      ) : null}
    </>
  );
}

function FactItem({ f, n, matched }: { f: Fact; n: Entity; matched: boolean }) {
  return (
    <li className={'fact' + (matched ? ' matched' : '')}>
      <p><Linkify text={f.text} /></p>
      <div className="meta">{sourceEl(f, n)}{f.stale ? <span className="stale-note">Source changed since</span> : null}</div>
    </li>
  );
}

function currentProject() {
  const { projects: P, project } = get();
  if (!P || !project) return null;
  if (project === P.none) return { kind: 'none' as const, id: P.none, name: 'Not in a project', entities: P.unassigned };
  if (project === P.mine && P.me) return { kind: 'mine' as const, id: P.mine, name: 'My team', entities: P.me.entities, me: P.me };
  const p = P.projects.find((p) => p.id === project);
  return p ? { kind: 'project' as const, ...p } : null;
}

function OverviewView() {
  const s = useStore((s) => s);
  const st = s.stats;
  if (st && st.entities === 0) {
    return <div className="empty"><h2>Nothing remembered yet</h2><p className="muted">Agents add to this map as they work.</p></div>;
  }
  const cur = currentProject();
  const ov = s.overview;
  const why: Record<string, string> = { loading: 'Meaning search is starting up.', off: 'Meaning search is off; exact and word search work.', failed: 'Meaning search is unavailable: ' + (st?.embed.error || '') };
  return (
    <>
      {cur ? (
        <>
          <h2>{cur.name}</h2>
          {cur.kind === 'mine' ? (
            <>
              <p className="muted small">{cur.me.teams.length
                ? `${cur.me.name}, ${cur.me.teams.map((t) => t.name).join(', ')}, and the projects and services they're linked to.`
                : `${cur.me.name} and what they're linked to. Link them to a team (member_of) to see the team's projects and services here.`}</p>
              <div className="actions">
                <button type="button" className="btn" onClick={() => select(cur.me.id)}>Open my profile</button>
                {cur.me.teams.map((t) => <button key={t.id} type="button" className="btn" onClick={() => select(t.id)}>Open {t.name}</button>)}
                <button type="button" className="btn" onClick={() => setProject('')}>Show all projects</button>
              </div>
            </>
          ) : cur.kind === 'none' ? (
            <p className="muted small">{plural(cur.entities, 'entity', 'entities')} linked to no project.</p>
          ) : (
            <>
              <p className="muted small">The project and the {plural(cur.entities - 1, 'entity', 'entities')} directly linked to it.</p>
              <WorkProgress />
              <div className="actions">
                <button type="button" className="btn" onClick={() => select(cur.id)}>Open project entity</button>
                <button type="button" className="btn" onClick={() => setProject('')}>Show all projects</button>
              </div>
            </>
          )}
        </>
      ) : (
        <>
          <h2>{st ? st.project.split(/[\\/]/).filter(Boolean).pop() || st.project : 'Project memory'}</h2>
          {st ? <p className="muted small path" title={st.db}>Memory for <code className="id">{st.project}</code></p> : null}
        </>
      )}
      {st && st.embed.state !== 'ready' ? <p className="note">{why[st.embed.state] || ''}</p> : null}
      {s.attention ? <AttentionView A={s.attention} /> : null}
      {ov ? <OverviewLists ov={ov} /> : null}
      {s.graphTotal > s.graphShown && !s.focus ? (
        <p className="muted small more">{s.project
          ? `The map shows ${s.graphShown} of the ${s.graphTotal} entities linked to this project.`
          : `The map shows the ${s.graphShown} most used of ${s.graphTotal} entities. Search to bring any of the others in.`}</p>
      ) : null}
    </>
  );
}

function OverviewLists({ ov }: { ov: Overview }) {
  return (
    <>
      {ov.stale.length ? (
        <>
          <h3>Worth checking<span className="n">{ov.stale.length}</span></h3>
          <p className="muted small">These facts cite files that changed since they were recorded. Ask an agent to check them.</p>
          <ul className="list">{ov.stale.map((f) => (
            <li className="fact" key={f.id}>
              <p><Linkify text={f.text} /></p>
              <div className="meta"><EntityButton id={f.entity} name={f.name} />{sourceEl(f)}<span className="stale-note">Source changed since</span></div>
            </li>))}
          </ul>
        </>
      ) : null}
      {ov.recent.length ? (
        <Fold id="recent" head={<h3>Recently changed<span className="n">{ov.recent.length}</span></h3>}>
          <ul className="list">{ov.recent.map((r) => (
            <li className="rel" key={r.id}><EntityButton id={r.id} name={r.name} type={r.type} /><span className="verb small when">{ago(r.updated_at)}</span></li>))}
          </ul>
        </Fold>
      ) : null}
      {ov.prs.length ? <PullRequests prs={ov.prs} /> : null}
    </>
  );
}

const SEVERITY = ['Act now', 'Soon', 'Worth knowing'];
export const JOB_LIVE = new Set(['queued', 'running']);

/** What needs doing, with one-click agent runs, and the agent jobs started from it. */
function AttentionView({ A }: { A: Attention }) {
  const liveJob = new Map(A.jobs.filter((j) => JOB_LIVE.has(j.state)).map((j) => [j.key, j]));
  const SHOWN = 4;
  const item = (it: Attention['items'][number]) => {
    const job = liveJob.get(it.key);
    return (
      <li className="att" data-sev={it.severity} key={it.key}>
        <div className="att-head">
          <span className="att-kind" title={SEVERITY[it.severity]}>{it.label}</span>
          <EntityButton id={it.entity} name={it.name} />
          {it.url ? <LinkChip url={it.url} /> : null}
        </div>
        <p className="att-reason" title={it.reason}><Linkify text={it.reason} /></p>
        <div className="actions tight">
          {it.runnable ? (job
            ? <span className="job-chip" data-state={job.state}>Agent {job.state}</span>
            : <button type="button" className="btn primary small" onClick={() => runAction('run', { key: it.key }, 'Agent job queued')}>Run agent</button>) : null}
          {it.runnable ? <button type="button" className="link small" onClick={() => copyText(it.prompt, 'Prompt copied')}>Copy prompt</button> : null}
          <button type="button" className="link small" onClick={() => runAction('dismiss', { key: it.key }, 'Dismissed until it changes')}>Dismiss</button>
        </div>
      </li>
    );
  };
  const live = A.jobs.filter((j) => JOB_LIVE.has(j.state)).length;
  return (
    <>
      {!A.items.length ? (
        <><h3>Needs attention</h3><p className="muted small">Nothing right now: no failing CI, conflicts, pending reviews or stalled work in memory.</p></>
      ) : (
        <>
          <h3>Needs attention<span className="n">{A.items.length}</span></h3>
          <ul className="list attention">{A.items.slice(0, SHOWN).map(item)}</ul>
          {A.items.length > SHOWN ? (
            <Fold id="attention.more" open={false} head={<h3 className="small muted">{A.items.length - SHOWN} more</h3>}>
              <ul className="list attention">{A.items.slice(SHOWN).map(item)}</ul>
            </Fold>
          ) : null}
        </>
      )}
      {A.jobs.length ? (
        <Fold id="jobs" head={<h3>Agent jobs<span className="n">{live || A.jobs.length}</span></h3>}>
          <ul className="list">{A.jobs.slice(0, 10).map((j) => (
            <li className="rel job" key={j.id}>
              <span className="job-chip" data-state={j.state}>{j.state}</span>
              <button type="button" className="link" onClick={() => set({ jobDialog: j.id })}>#{j.id} {j.kind.replace(/_/g, ' ')}</button>
              <EntityButton id={j.entity} name={j.entity} />
              <span className="verb small when">{ago(j.finished_at || j.started_at || j.created_at)}</span>
              {JOB_LIVE.has(j.state) ? <button type="button" className="link small" onClick={() => runAction('cancel', { job: j.id }, 'Job canceled')}>Cancel</button> : null}
            </li>))}
          </ul>
        </Fold>
      ) : null}
    </>
  );
}

const PR_ORDER = ['in review', 'open', 'draft', 'merged', 'closed'];

/** Tracked pull requests, grouped by state: what's moving first. */
function PullRequests({ prs }: { prs: Overview['prs'] }) {
  const groups = new Map<string, Overview['prs']>([...PR_ORDER.map((s): [string, Overview['prs']] => [s, []]), ['state unknown', []]]);
  for (const p of prs) (groups.get(p.state ?? '') ?? groups.get('state unknown')!).push(p);
  const active = prs.filter((p) => ['in review', 'open', 'draft'].includes(p.state ?? '')).length;
  const body: ReactNode[] = [];
  for (const [state, list] of groups) {
    if (!list.length) continue;
    body.push(
      <p className="pr-state" key={'h' + state}><span className="pr-chip" data-state={state}>{state}</span><span className="n">{list.length}</span></p>,
      <ul className="list" key={'l' + state}>{list.map((p) => (
        <li className="rel" key={p.id}><EntityButton id={p.id} name={p.name} type="pull_request" /><span className="verb small when">{ago(p.updated_at)}</span></li>))}
      </ul>);
  }
  return <Fold id="prs" head={<h3>Pull requests<span className="n">{active ? `${active} open` : prs.length}</span></h3>}>{body}</Fold>;
}

/** The "N to check" button in the top bar opens the overview. */
export function openChecks() { if (!memoryTab()) setTab('map'); set({ sel: null, node: null, overviewOpen: true }); }
export { toast };
