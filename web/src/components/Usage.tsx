import { useEffect, useMemo, useState } from 'react';
import { areaY, barX, barY, colorLegend, defineChart, lineY, stack } from '@tanstack/charts';
import { scaleBand } from '@tanstack/charts/scales/band';
import { scaleLinear } from '@tanstack/charts/scales/linear';
import { scalePoint } from '@tanstack/charts/scales/point';
import { tooltip } from '@tanstack/charts/tooltip';
import { Chart } from '@tanstack/charts/react';
import { api, type Usage as U } from '../api';
import { select } from '../actions';
import { Ico } from './bits';

const num = (n: number | undefined) => Number(n || 0).toLocaleString();
const tok = (n: number) => n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1e3 ? Math.round(n / 1e3) + 'k' : String(n || 0);
const pct = (a: number, b: number) => (b ? Math.round((100 * a) / b) : 0) + '%';
const short = (day: string) => new Date(day + 'T12:00').toLocaleDateString([], { month: 'short', day: 'numeric' });
const wholeTicks = { format: (v: number) => (Number.isInteger(v) ? String(v) : '') };

// Every day between the first and last, so quiet days show as zero instead of disappearing.
function fillDays<T extends { day: string }>(rows: readonly T[], blank: (day: string) => T): T[] {
  if (!rows.length) return [];
  const by = new Map(rows.map((r) => [r.day, r]));
  const out: T[] = [];
  for (let d = new Date(rows[0].day + 'T12:00'), end = new Date(rows[rows.length - 1].day + 'T12:00'); d <= end; d.setDate(d.getDate() + 1)) {
    const day = d.toLocaleDateString('en-CA');
    out.push(by.get(day) ?? blank(day));
  }
  return out;
}

const I = {
  db: 'M4 6c0-1.7 3.6-3 8-3s8 1.3 8 3-3.6 3-8 3-8-1.3-8-3zM4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3',
  fact: 'M6 3h9l4 4v14H6zM14 3v5h5M9 13h7M9 17h5',
  swap: 'M4 8h13l-3-3M20 16H7l3 3',
  link: 'M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1',
  eye: 'M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12zM12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z',
  bot: 'M12 3v3M6 8h12a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2zM9 13h.01M15 13h.01',
  search: 'M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM20 20l-4-4',
  target: 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8z',
  coin: 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM9 9.5c0-1 1.3-1.8 3-1.8s3 .8 3 1.8-1.3 1.6-3 1.8-3 .8-3 1.9 1.3 1.8 3 1.8 3-.8 3-1.8M12 6v1.7M12 16v2',
};

/** One KPI tile. Every row has a fixed place, so values, labels and details line up across tiles. */
function Kpi({ icon, value, label, sub }: { icon: string; value: string; label: string; sub?: string }) {
  return (
    <div className="flex min-w-0 flex-col items-start gap-1 rounded-xl border border-contour bg-paper px-4 py-3.5">
      <span className="mb-1.5 grid size-8 place-items-center rounded-lg bg-trail/15 text-trail"><Ico d={[icon]} size={16} /></span>
      <b className="text-2xl leading-none font-semibold tabular-nums">{value}</b>
      <span className="w-full truncate text-[0.8125rem]" title={label}>{label}</span>
      <span className="min-h-[1lh] w-full truncate text-[0.8125rem] text-slate">{sub}</span>
    </div>
  );
}

function Card({ title, hint, wide, children }: { title: string; hint?: string; wide?: boolean; children: React.ReactNode }) {
  return (
    <section className={'chart-card min-w-0 rounded-xl border border-contour bg-paper px-4 pt-3.5 pb-3' + (wide ? ' col-span-full' : '')}>
      <header className="mb-2 flex items-baseline gap-3">
        <h3 className="m-0 text-[0.9375rem] font-semibold">{title}</h3>
        {hint ? <span className="ml-auto text-right text-[0.8125rem] text-slate">{hint}</span> : null}
      </header>
      {children}
    </section>
  );
}

const GROWTH = ['Facts added', 'Facts replaced or forgotten', 'New entities'] as const;

/** How much cairn gets used: graph activity and cairn calls in agent session logs. */
export function Usage() {
  const [U, setU] = useState<U | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => { api<U>('/api/usage').then(setU, (e: Error) => setErr(e.message)); }, []);

  const charts = useMemo(() => {
    if (!U) return null;
    const G = U.graph, S = U.sessions;
    const days = fillDays(G.per_day, (day) => ({ day, facts: 0, replaced: 0, entities: 0 }));

    const growthRows = days.flatMap((d) => [
      { day: short(d.day), series: GROWTH[0], n: d.facts },
      { day: short(d.day), series: GROWTH[1], n: d.replaced },
      { day: short(d.day), series: GROWTH[2], n: d.entities },
    ]);
    const growth = defineChart({
      marks: [barY(growthRows, { x: 'day', y: 'n', color: 'series', z: 'series', inset: 1 })],
      scales: {
        x: { scale: () => scaleBand<string>().padding(0.25) },
        y: { scale: scaleLinear, nice: true, grid: true, axis: { ticks: wholeTicks } },
      },
      color: { domain: [...GROWTH], legend: colorLegend() },
      tooltip,
    });

    let total = 0;
    const cumRows = days.map((d) => ({ day: short(d.day), facts: (total += d.facts - d.replaced) }));
    const cumulative = defineChart({
      marks: [
        areaY(cumRows, { x: 'day', y: 'facts', fillOpacity: 0.18 }),
        lineY(cumRows, { x: 'day', y: 'facts', points: true }),
      ],
      scales: {
        x: { scale: () => scalePoint<string>().padding(0.1) },
        y: { scale: scaleLinear, nice: true, grid: true },
      },
      tooltip,
    });

    const types = G.types.slice(0, 10);
    const typeChart = defineChart({
      marks: [barX(types, { x: 'count', y: 'type', inset: 2 })],
      scales: {
        x: { scale: scaleLinear, nice: true, grid: true, axis: { ticks: wholeTicks } },
        y: { scale: () => scaleBand<string>().domain(types.map((t) => t.type)).padding(0.2) },
      },
      tooltip,
    });

    let sessionChart = null, callChart = null;
    if (S && S.per_day.length) {
      const sd = fillDays(S.per_day, (day) => ({ day, sessions: 0, with_cairn: 0, recalls: 0, other_calls: 0 }));
      const sessionRows = sd.flatMap((d) => [
        { day: short(d.day), kind: 'Used cairn', n: d.with_cairn },
        { day: short(d.day), kind: 'Without cairn', n: d.sessions - d.with_cairn },
      ]);
      sessionChart = defineChart({
        marks: [barY(sessionRows, { x: 'day', y: 'n', color: 'kind', layout: stack({ order: ['Used cairn', 'Without cairn'] }), inset: 1 })],
        scales: {
          x: { scale: () => scaleBand<string>().padding(0.25) },
          y: { scale: scaleLinear, nice: true, grid: true, axis: { ticks: wholeTicks } },
        },
        color: { domain: ['Used cairn', 'Without cairn'], legend: colorLegend() },
        tooltip,
      });
      const callRows = sd.flatMap((d) => [
        { day: short(d.day), kind: 'Recalls', n: d.recalls },
        { day: short(d.day), kind: 'Writes', n: d.other_calls },
      ]);
      callChart = defineChart({
        marks: [lineY(callRows, { x: 'day', y: 'n', color: 'kind', z: 'kind', points: true })],
        scales: {
          x: { scale: () => scalePoint<string>().padding(0.1) },
          y: { scale: scaleLinear, nice: true, grid: true, axis: { ticks: wholeTicks } },
        },
        color: { domain: ['Recalls', 'Writes'], legend: colorLegend() },
        tooltip,
      });
    }
    return { growth, cumulative, typeChart, typeCount: types.length, sessionChart, callChart };
  }, [U]);

  if (err) return <div className="workview" id="usage"><div className="today"><p className="muted">Could not load usage: {err}</p></div></div>;
  if (!U || !charts) return (
    <div className="workview" id="usage" aria-busy="true">
      <div className="today max-w-[1120px]!">
        <div className="skel mb-2.5 h-3.5 w-36" /><div className="skel mb-7 h-8 w-40" />
        <div className="mb-5 grid grid-cols-[repeat(auto-fill,minmax(165px,1fr))] gap-2.5">
          {Array.from({ length: 6 }, (_, i) => <div key={i} className="skel h-[126px] rounded-xl!" />)}
        </div>
        <div className="grid grid-cols-[repeat(auto-fit,minmax(min(380px,100%),1fr))] gap-3.5">
          <div className="skel col-span-full h-[290px] rounded-xl!" />
          {Array.from({ length: 4 }, (_, i) => <div key={i} className="skel h-[270px] rounded-xl!" />)}
        </div>
      </div>
    </div>
  );
  const G = U.graph, S = U.sessions;
  const since = U.since ? new Date(U.since * 1000).toLocaleDateString([], { day: 'numeric', month: 'long', year: 'numeric' }) : 'never';
  const recalls = S ? S.recall_hits + S.recall_empty : 0;
  const writes = S ? Object.entries(S.calls).filter(([k]) => k !== 'recall').reduce((a, [, v]) => a + v, 0) : 0;
  const maxReads = Math.max(1, ...G.top.map((t) => t.reads));

  return (
    <div className="workview" id="usage">
      <div className="today max-w-[1120px]!">
        <header className="today-head"><div><p className="today-date">since {since}</p><h2>Usage</h2></div></header>

        <div className="mb-5 grid grid-cols-[repeat(auto-fill,minmax(165px,1fr))] gap-2.5">
          <Kpi icon={I.db} value={num(G.entities)} label="entities" sub={`${num(G.relations)} relations`} />
          <Kpi icon={I.fact} value={num(G.live)} label="current facts" sub={`${num(G.superseded)} replaced`} />
          <Kpi icon={I.eye} value={num(G.reads)} label="entity reads" />
          {S ? <>
            <Kpi icon={I.bot} value={pct(S.with_cairn, S.total)} label="sessions used cairn" sub={`${S.with_cairn} of ${S.total}`} />
            <Kpi icon={I.target} value={pct(S.recall_hits, recalls)} label="recalls with results" sub={`of ${num(recalls)} recalls`} />
            <Kpi icon={I.coin} value={tok(S.recall_tokens_median)} label="tokens per recall" sub="median" />
          </> : null}
        </div>

        <div className="mb-4 grid grid-cols-[repeat(auto-fit,minmax(min(380px,100%),1fr))] gap-3.5">
          <Card title="Memory activity per day"  wide>
            <Chart definition={charts.growth} height={240} ariaLabel="Facts added, facts replaced and new entities per day" />
          </Card>
          <Card title="Current facts over time">
            <Chart definition={charts.cumulative} height={220} ariaLabel="Number of current facts over time" />
          </Card>
          <Card title="Entities by type" hint={G.types.length > charts.typeCount ? `top ${charts.typeCount} of ${G.types.length}` : undefined}>
            <Chart definition={charts.typeChart} height={Math.max(160, charts.typeCount * 24 + 40)} ariaLabel="Number of entities per type" />
          </Card>
          {charts.sessionChart ? (
            <Card title="Agent sessions per day" hint={S!.sources.filter((x) => x.total).map((x) => x.name).join(', ')}>
              <Chart definition={charts.sessionChart} height={220} ariaLabel="Agent sessions per day, with and without cairn" />
            </Card>
          ) : null}
          {charts.callChart ? (
            <Card title="cairn calls per day" hint={`${num(recalls)} recalls, ${num(writes)} writes`}>
              <Chart definition={charts.callChart} height={220} ariaLabel="cairn recalls and writes per day" />
            </Card>
          ) : null}

          {S ? (
            <Card title="Agents">
              <table className="w-full border-collapse tabular-nums mb-3 [&_th]:py-1.5 [&_th]:pr-3 [&_th]:text-left [&_th]:text-[0.8125rem] [&_th]:font-semibold [&_th]:text-slate [&_td]:py-1.5 [&_td]:pr-3 [&_td]:border-t [&_td]:border-contour">
                <thead><tr><th>Agent</th><th>Sessions</th><th>Used cairn</th><th>Recalls</th><th>Writes</th></tr></thead>
                <tbody>{S.sources.map((x) => (
                  <tr key={x.name} title={x.dir} className={x.total ? '' : 'text-slate'}>
                    <td>{x.name}</td><td>{num(x.total)}</td>
                    <td>{num(x.with_cairn)} <span className="text-slate text-[0.8125rem]">{x.total ? pct(x.with_cairn, x.total) : ''}</span></td>
                    <td>{num(x.calls.recall)}</td>
                    <td>{num(Object.entries(x.calls).filter(([k]) => k !== 'recall').reduce((a, [, v]) => a + v, 0))}</td>
                  </tr>))}
                </tbody>
              </table>
              <table className="w-full border-collapse tabular-nums mb-3 [&_th]:py-1.5 [&_th]:pr-3 [&_th]:text-left [&_th]:text-[0.8125rem] [&_th]:font-semibold [&_th]:text-slate [&_td]:py-1.5 [&_td]:pr-3 [&_td]:border-t [&_td]:border-contour">
                <thead><tr><th>Median per session</th><th>With cairn</th><th>Without</th></tr></thead>
                <tbody>
                  <tr><td>Tokens</td><td>{tok(S.with.tokens)}</td><td>{tok(S.without.tokens)}</td></tr>
                  <tr><td>Tool calls</td><td>{num(S.with.calls)}</td><td>{num(S.without.calls)}</td></tr>
                </tbody>
              </table>
              <p className="m-0 text-[0.8125rem] text-slate">Sessions that use cairn tend to be long, multi-day tasks, so this doesn't measure savings. Token totals include cached tokens.</p>
            </Card>
          ) : null}

          {G.top.length ? (
            <Card title="Most read entities">
              <ol className="m-0 list-none p-0">{G.top.map((t, i) => (
                <li key={t.id} className="grid grid-cols-[1.4em_minmax(0,1fr)_90px_2.5em] items-center gap-2 py-1">
                  <span className="text-[0.8125rem] text-slate tabular-nums">{i + 1}</span>
                  <button type="button" className="link truncate text-left" onClick={() => select(t.id)} title={t.name}>{t.name}</button>
                  <span className="h-2 overflow-hidden rounded-full bg-contour" aria-hidden="true"><span className="block h-full rounded-full bg-trail" style={{ width: `${(100 * t.reads) / maxReads}%` }} /></span>
                  <span className="text-right text-slate tabular-nums">{t.reads}</span>
                </li>))}
              </ol>
            </Card>
          ) : null}
        </div>
        {U.jobs.length ? <p className="small muted">Agent jobs: {U.jobs.map((j) => `${j.count} ${j.state}`).join(', ')}</p> : null}
      </div>
    </div>
  );
}
