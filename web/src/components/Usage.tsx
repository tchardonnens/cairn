import { useEffect, useState } from 'react';
import { api, type Usage as U } from '../api';
import { select } from '../actions';

const num = (n: number | undefined) => Number(n || 0).toLocaleString();
const tok = (n: number) => n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1e3 ? Math.round(n / 1e3) + 'k' : String(n || 0);
const Stat = ({ n, label }: { n: string; label: string }) => <div className="ustat"><b>{n}</b><span>{label}</span></div>;

/** How much cairn gets used: graph activity and cairn calls in agent session logs. */
export function Usage() {
  const [U, setU] = useState<U | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => { api<U>('/api/usage').then(setU, (e: Error) => setErr(e.message)); }, []);
  if (!U) return <div className="workview" id="usage"><div className="today"><p className="muted">{err ? 'Could not load usage: ' + err : 'Reading session logs…'}</p></div></div>;
  const G = U.graph, S = U.sessions;
  const since = U.since ? new Date(U.since * 1000).toLocaleDateString([], { day: 'numeric', month: 'long', year: 'numeric' }) : 'never';
  const max = Math.max(1, ...G.per_day.map((d) => d.facts));
  return (
    <div className="workview" id="usage">
      <div className="today">
        <header className="today-head"><div><p className="today-date">since {since}</p><h2>Usage</h2></div></header>
        <section className="tsec"><h3 className="tsec-head">Memory</h3>
          <div className="ugrid">
            <Stat n={num(G.entities)} label="entities" /><Stat n={num(G.live)} label="current facts" /><Stat n={num(G.superseded)} label="facts replaced" />
            <Stat n={num(G.relations)} label="relations" /><Stat n={num(G.reads)} label="entity reads" />
          </div>
        </section>
        {S ? (
          <section className="tsec">
            <h3 className="tsec-head">Agent sessions<span className="hint">{S.sources.map((x) => x.name).join(', ')}</span></h3>
            <div className="ugrid">
              <Stat n={`${S.with_cairn} / ${S.total}`} label="sessions used cairn" />
              <Stat n={num(S.calls.recall)} label="recalls" />
              <Stat n={num(S.recall_hits)} label={`recalls with results (${num(S.recall_empty)} empty)`} />
              <Stat n={tok(S.recall_tokens_median)} label="median tokens per recall" />
              <Stat n={num(S.calls.remember)} label="remembers" /><Stat n={num(S.calls.supersede)} label="supersedes" />
            </div>
            <table className="utable">
              <thead><tr><th>Agent</th><th>sessions</th><th>used cairn</th><th>recalls</th><th>remembers</th></tr></thead>
              <tbody>{S.sources.map((x) => (
                <tr key={x.name} title={x.dir}><td>{x.name}</td><td>{num(x.total)}</td><td>{num(x.with_cairn)}</td><td>{num(x.calls.recall)}</td><td>{num(x.calls.remember)}</td></tr>))}
              </tbody>
            </table>
            <table className="utable">
              <thead><tr><th>Median per session</th><th>with cairn</th><th>without</th></tr></thead>
              <tbody>
                <tr><td>tokens</td><td>{tok(S.with.tokens)}</td><td>{tok(S.without.tokens)}</td></tr>
                <tr><td>tool calls</td><td>{num(S.with.calls)}</td><td>{num(S.without.calls)}</td></tr>
              </tbody>
            </table>
            <p className="small muted">Sessions using cairn tend to be the long, multi-day tasks, so this is not a measure of savings. Token totals include cached tokens.</p>
          </section>
        ) : null}
        <section className="tsec"><h3 className="tsec-head">Facts saved per day</h3>
          <div className="ubars">{G.per_day.map((d) => (
            <div className="ubar" key={d.day} title={`${d.day}: ${d.facts}`}><span style={{ height: `${(100 * d.facts) / max}%` }} /><small>{d.day.slice(5)}</small></div>))}
          </div>
        </section>
        {G.top.length ? (
          <section className="tsec"><h3 className="tsec-head">Most read</h3>
            <ol className="utop">{G.top.map((t) => <li key={t.id}><button type="button" className="link" onClick={() => select(t.id)}>{t.name}</button><span className="meta"> {t.reads}</span></li>)}</ol>
          </section>
        ) : null}
        {U.jobs.length ? <p className="small muted">Agent jobs: {U.jobs.map((j) => `${j.count} ${j.state}`).join(', ')}</p> : null}
      </div>
    </div>
  );
}
