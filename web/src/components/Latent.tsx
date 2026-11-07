import { useEffect, useMemo, useRef, useState } from 'react';
import { defineChart, dot, text } from '@tanstack/charts';
import { controlledSignal } from '@tanstack/charts/interaction/signal';
import { interactiveColorLegend, type InteractiveColorLegendChange } from '@tanstack/charts/legend';
import { scaleLinear } from '@tanstack/charts/scales/linear';
import { keyedSelection, whenSelected } from '@tanstack/charts/selection';
import { tooltip } from '@tanstack/charts/tooltip';
import { Chart } from '@tanstack/charts/react';
import { api, type Latent as L } from '../api';
import { select } from '../actions';
import { useStore } from '../store';
import { typeColor } from '../theme';
import { displayName } from '../util';

type Pt = L['points'][number];

/** Every embedding (entities and current facts) projected to 2D (PCA, server side). Nearby dots mean similar text. */
export function Latent() {
  const sel = useStore((s) => s.sel);
  const matches = useStore((s) => s.matches);
  const version = useStore((s) => s.stats?.version);
  const [L, setL] = useState<L | null>(null);
  const [hidden, setHidden] = useState<string[]>([]);
  const [box, setBox] = useState({ w: 1, h: 1 });
  const host = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let live = true;
    // Not scoped to the project: this view shows every embedding in the store.
    api<L>('/api/latent').then((l) => live && setL(l), (e: Error) => live && setL({ error: e.message, points: [], explained: [] }));
    return () => { live = false; };
  }, [version]);

  useEffect(() => {
    const el = host.current!;
    const ro = new ResizeObserver(() => setBox({ w: el.clientWidth || 1, h: el.clientHeight || 1 }));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const pts = L?.points ?? [];
  const entities = pts.filter((p) => p.kind === 'entity');
  const facts = pts.length - entities.length;
  const types = useMemo(() => [...new Set(pts.map((p) => p.type))].sort(), [L]);

  const definition = useMemo(() => {
    if (!pts.length) return null;
    const names = new Map(entities.map((p) => [p.id, displayName(p)]));
    const ents = pts.filter((p) => p.kind === 'entity'), fs = pts.filter((p) => p.kind === 'fact');
    const lit = matches ? pts.filter((p) => matches.has(p.id)) : [];
    const dim = matches ? 0.15 : 1;
    const selection = keyedSelection<Pt, string, number, number>({
      selected: controlledSignal(sel && names.has(sel) ? sel : null, (next) => { void select(next); }),
      key: (p) => p.id,
    });
    // Same units on both axes, so distances read the same in every direction.
    const r = box.w / box.h, pad = 1.08;
    const xd = r >= 1 ? [-pad * r, pad * r] : [-pad, pad], yd = r >= 1 ? [-pad, pad] : [-pad / r, pad / r];
    // A fact shares its entity's id, so it needs its own key or dots of one entity merge.
    const at = { x: 'x', y: 'y', z: 'type', key: (p: Pt) => (p.fact != null ? 'f' + p.fact : p.id) } as const;
    return defineChart({
      marks: [
        dot(fs, { ...at, id: 'facts', r: 2.5, fillOpacity: 0.5 * dim }),
        dot(ents, { ...at, id: 'entities', r: 4.5, fillOpacity: dim }),
        ...(lit.length ? [
          dot(lit, { ...at, id: 'matches', r: 5, stroke: 'var(--granite)', strokeWidth: 1.5 }),
          text(lit.filter((p) => p.kind === 'entity'), { x: 'x', y: 'y', key: at.key, text: (p) => displayName(p), dx: 8, anchor: 'start', fontSize: 12, fill: 'var(--granite)' }),
        ] : []),
        whenSelected(dot(pts, { ...at, id: 'selected', r: 6, stroke: 'var(--granite)', strokeWidth: 2 }), selection),
        whenSelected(text(ents, { x: 'x', y: 'y', key: at.key, text: (p) => displayName(p), dx: 9, anchor: 'start', fontSize: 12, fontWeight: 600, fill: 'var(--granite)' }), selection),
      ],
      scales: {
        x: { scale: scaleLinear().domain(xd), axis: false },
        y: { scale: scaleLinear().domain(yd), axis: false },
      },
      color: {
        domain: types,
        range: types.map(typeColor),
        legend: interactiveColorLegend({
          visible: controlledSignal<readonly string[], InteractiveColorLegendChange<string>>(types.filter((t) => !hidden.includes(t)), (v) => setHidden(types.filter((t) => !v.includes(t)))),
          ariaLabel: 'Show or hide types',
        }),
      },
      selection,
      tooltip: {
        use: tooltip,
        sticky: false,
        format: (pt) => pt.datum.kind === 'entity'
          ? `${displayName(pt.datum)}\n${pt.datum.type}`
          : `${pt.datum.name}\nFact about ${names.get(pt.datum.id) ?? pt.datum.id}`,
      },
    });
  }, [L, sel, matches, hidden, box, types]);

  const pct = (v: number) => Math.round(100 * v) + '%';
  return (
    <div className="workview latent" id="latent">
      <div className="latent-head">
        <h2>Latent space</h2>
        {L ? <p className="muted small">{L.error ? 'Could not load: ' + L.error
          : pts.length < 3 ? 'Not enough embeddings yet. They appear once meaning search has indexed them.'
            : `Every embedding: ${entities.length} entities (large dots) and ${facts} current facts (small dots), placed by meaning. Close together means similar text. The two axes hold ${pct(L.explained[0] + L.explained[1])} of the variation${L.model ? ` (${L.model}).` : '.'}`}</p>
          : <div className="skel" style={{ width: '60%', height: 14, margin: '6px 0' }} />}
      </div>
      <div className="latent-chart chart-card" ref={host}>
        {definition ? <Chart definition={definition} style={{ height: '100%' }}
          ariaLabel="Entities and facts placed by meaning: similar ones sit close together" /> : null}
      </div>
    </div>
  );
}
