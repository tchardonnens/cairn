import { useEffect, useRef, useState } from 'react';
import { api, type Activity as A, type ActivityEvent as Ev } from '../api';
import { useStore } from '../store';
import { relText } from '../util';
import { EntityButton, TypeIcon } from './bits';

/** Consecutive changes to one entity read as one card. */
interface Card { key: string; entity: Ev['entity']; ts: number; events: Ev[] }

function cards(events: Ev[]): Card[] {
  const out: Card[] = [];
  for (const e of events) {
    // An agent's batch touches several entities at once; gather each entity's part.
    const near = out.findLast((c) => c.entity.id === e.entity.id && c.ts - e.ts < 3600 && day(c.ts) === day(e.ts));
    if (near) near.events.push(e);
    else out.push({ key: e.key, entity: e.entity, ts: e.ts, events: [e] });
  }
  return out;
}

const day = (ts: number) => new Date(ts * 1000).toDateString();
function dayLabel(ts: number) {
  const d = new Date(ts * 1000), t = new Date();
  const y = new Date(t); y.setDate(t.getDate() - 1);
  if (d.toDateString() === t.toDateString()) return 'Today';
  if (d.toDateString() === y.toDateString()) return 'Yesterday';
  return d.toLocaleDateString([], { weekday: 'long', day: 'numeric', month: 'long', year: d.getFullYear() === t.getFullYear() ? undefined : 'numeric' });
}
const time = (ts: number) => new Date(ts * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

/** One change, as a sentence. The card's heading already names the entity. */
function Change({ e }: { e: Ev }) {
  switch (e.kind) {
    case 'entity': return <li className="act-new">Remembered as a new {e.entity.type}</li>;
    case 'fact': return e.replaces
      ? <li className="act-upd"><span className="act-tag">Updated</span>{e.text}<s>{e.replaces}</s></li>
      : <li className="act-add"><span className="act-tag">Noted</span>{e.text}</li>;
    case 'retired': return <li className="act-del"><span className="act-tag">No longer true</span><s>{e.text}</s></li>;
    case 'link':
    case 'unlink': return (
      <li className={e.kind === 'link' ? 'act-link' : 'act-del'}>
        <span className="act-tag">{e.kind === 'link' ? 'Linked' : 'Unlinked'}</span>
        {relText(e.rel ?? '')} {e.other ? <EntityButton id={e.other.id} name={e.other.name} type={e.other.type} /> : null}
      </li>);
  }
}

/** Every change agents made to memory, newest first, for everything or one project. */
export function Activity() {
  const version = useStore((s) => s.stats?.version);
  const project = useStore((s) => s.project) ?? '';
  const [events, setEvents] = useState<Ev[] | null>(null);
  const [next, setNext] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const loading = useRef(false);
  const end = useRef<HTMLDivElement>(null);
  const url = (before?: string) => '/api/activity?' + new URLSearchParams({ ...(project ? { project } : {}), ...(before ? { before } : {}) });

  // First page, again whenever the project changes.
  useEffect(() => {
    let live = true;
    setEvents(null); setErr(null);
    api<A>(url()).then((a) => { if (live) { setEvents(a.events); setNext(a.next); } }, (e: Error) => live && setErr(e.message));
    return () => { live = false; };
  }, [project]);

  // Live: new changes slide in at the top; pages already loaded stay.
  useEffect(() => {
    if (!events) return;
    api<A>(url()).then((a) => setEvents((cur) => {
      if (!cur) return cur;
      const seen = new Set(cur.map((e) => e.key));
      const fresh = a.events.filter((e) => !seen.has(e.key) && e.ts >= (cur[0]?.ts ?? 0));
      return fresh.length ? [...fresh, ...cur] : cur;
    }), () => {});
  }, [version]);

  // Older pages load as the end of the list scrolls into view.
  useEffect(() => {
    const el = end.current;
    if (!el || !next) return;
    const io = new IntersectionObserver(([hit]) => {
      if (!hit.isIntersecting || loading.current) return;
      loading.current = true;
      api<A>(url(next)).then((a) => { setEvents((cur) => [...(cur ?? []), ...a.events]); setNext(a.next); },
        (e: Error) => setErr(e.message)).finally(() => { loading.current = false; });
    }, { rootMargin: '600px' });
    io.observe(el);
    return () => io.disconnect();
  }, [next, events === null]);

  const list = events ? cards(events) : [];
  return (
    <div className="workview" id="activity">
      <div className="today">
        <header className="today-head">
          <div><p className="today-date">Memory</p><h2>Activity</h2></div>
        </header>
        {err ? <p className="muted">Could not load activity: {err}</p> : null}
        {!events && !err ? <div aria-busy="true">{[0, 1, 2, 3].map((i) => <div key={i} className="skel" style={{ height: 76, marginBottom: 12, borderRadius: 12 }} />)}</div> : null}
        {events && !list.length ? <p className="today-empty muted">Nothing recorded yet.</p> : null}
        <ol className="act">
          {list.map((c, i) => (
            <li key={c.key}>
              {i === 0 || day(list[i - 1].ts) !== day(c.ts) ? <h3 className="act-day">{dayLabel(c.ts)}</h3> : null}
              <article className="act-card">
                <header>
                  <TypeIcon type={c.entity.type} />
                  <EntityButton id={c.entity.id} name={c.entity.name} />
                  <time dateTime={new Date(c.ts * 1000).toISOString()} title={new Date(c.ts * 1000).toLocaleString()}>{time(c.ts)}</time>
                </header>
                <ul>{c.events.map((e) => <Change key={e.key} e={e} />)}</ul>
              </article>
            </li>))}
        </ol>
        {next ? <div ref={end} className="act-more"><div className="skel" style={{ height: 76, borderRadius: 12 }} /></div>
          : events && list.length ? <p className="act-end muted small">That's everything since the first memory.</p> : null}
      </div>
    </div>
  );
}
