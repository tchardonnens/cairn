import { useEffect, useMemo, useRef, useState } from 'react';
import { defineChart, dot, text } from '@tanstack/charts';
import { controlledSignal } from '@tanstack/charts/interaction/signal';
import { interactiveColorLegend, type InteractiveColorLegendChange } from '@tanstack/charts/legend';
import { scaleLinear } from '@tanstack/charts/scales/linear';
import { keyedSelection, whenSelected } from '@tanstack/charts/selection';
import { tooltip } from '@tanstack/charts/tooltip';
import { Chart } from '@tanstack/charts/react';
import type { ChartRenderContext } from '@tanstack/charts';
import { api, type Latent as L } from '../api';
import { select } from '../actions';
import { useStore } from '../store';
import { typeColor } from '../theme';
import { displayName } from '../util';

type Pt = L['points'][number];
/** The camera: the data point at the centre of the plot and the zoom factor. Only the scales change; the dots keep their data positions. */
type View = { cx: number; cy: number; k: number };
const HOME: View = { cx: 0, cy: 0, k: 1 };
const K_MIN = 0.5, K_MAX = 400;
const clampK = (k: number) => Math.min(K_MAX, Math.max(K_MIN, k));
type Dom = { xd: [number, number]; yd: [number, number] };

/** Base domains with the same units on both axes, so distances read the same in every direction. */
function domains(box: { w: number; h: number }, v: View): Dom {
  const r = box.w / box.h, pad = 1.08;
  const hx = (r >= 1 ? pad * r : pad) / v.k, hy = (r >= 1 ? pad : pad / r) / v.k;
  return { xd: [v.cx - hx, v.cx + hx], yd: [v.cy - hy, v.cy + hy] };
}

/** Every embedding (entities and current facts) projected to 2D (PCA, server side). Nearby dots mean similar text. */
export function Latent() {
  const sel = useStore((s) => s.sel);
  const matches = useStore((s) => s.matches);
  const version = useStore((s) => s.stats?.version);
  const [L, setL] = useState<L | null>(null);
  const [hidden, setHidden] = useState<string[]>([]);
  const [box, setBox] = useState({ w: 1, h: 1 });
  const [view, setView] = useState<View>(HOME);
  const host = useRef<HTMLDivElement>(null);
  // Latest render context (plot rectangle and surface), read by the gesture handlers below.
  const rendered = useRef<ChartRenderContext<any, any, any> | null>(null);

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

  // Wheel or trackpad pinch zooms about the pointer; dragging pans; two fingers pinch-zoom and pan on touch.
  useEffect(() => {
    const el = host.current!;
    const box0 = () => ({ w: el.clientWidth || 1, h: el.clientHeight || 1 });
    /** Client coordinates to data coordinates through the current plot rectangle (null before the first render). */
    const toData = (clientX: number, clientY: number, dom: Dom) => {
      const ctx = rendered.current;
      if (!ctx) return null;
      const r = ctx.svg.getBoundingClientRect(), c = ctx.scene.chart;
      const fx = (clientX - r.left - c.x) / c.width, fy = (clientY - r.top - c.y) / c.height;
      return { x: dom.xd[0] + fx * (dom.xd[1] - dom.xd[0]), y: dom.yd[1] - fy * (dom.yd[1] - dom.yd[0]), fx, fy };
    };
    /** Zoom by `f` keeping the data point under (clientX, clientY) fixed on screen. */
    const zoomAt = (v: View, f: number, clientX: number, clientY: number): View => {
      const p = toData(clientX, clientY, domains(box0(), v));
      const k = clampK(v.k * f);
      if (!p) return { ...v, k };
      const s = v.k / k;
      return { cx: p.x - (p.x - v.cx) * s, cy: p.y - (p.y - v.cy) * s, k };
    };
    /** Move the view so the content follows the pointer by (dx, dy) pixels. */
    const pan = (v: View, dx: number, dy: number): View => {
      const c = rendered.current?.scene.chart;
      if (!c) return v;
      const { xd, yd } = domains(box0(), v);
      return { ...v, cx: v.cx - dx * (xd[1] - xd[0]) / c.width, cy: v.cy + dy * (yd[1] - yd[0]) / c.height };
    };
    const inPlot = (t: EventTarget | null) => {
      const svg = rendered.current?.svg;
      return !!svg && t instanceof Element && svg.contains(t) && !t.closest('button');
    };

    const onWheel = (e: WheelEvent) => {
      if (!inPlot(e.target)) return;
      e.preventDefault();
      const dy = e.deltaY * (e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? 400 : 1);
      // Trackpad pinch arrives as ctrl+wheel with small deltas; give it more gain.
      const f = Math.exp(-dy * (e.ctrlKey ? 0.01 : 0.0015));
      setView((v) => zoomAt(v, f, e.clientX, e.clientY));
    };

    const pointers = new Map<number, { x: number; y: number }>();
    let start: { x: number; y: number } | null = null, dragging = false, swallowClick = false;
    let pinch: { d: number; mx: number; my: number } | null = null;
    const spread = () => {
      const [a, b] = [...pointers.values()];
      return { d: Math.hypot(a.x - b.x, a.y - b.y) || 1, mx: (a.x + b.x) / 2, my: (a.y + b.y) / 2 };
    };
    const onDown = (e: PointerEvent) => {
      if (e.button !== 0 || !inPlot(e.target)) return;
      pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      if (pointers.size === 1) { start = { x: e.clientX, y: e.clientY }; dragging = false; }
      if (pointers.size === 2) { pinch = spread(); dragging = true; }
    };
    const onMove = (e: PointerEvent) => {
      const prev = pointers.get(e.pointerId);
      if (!prev) return;
      if (!dragging && start && Math.hypot(e.clientX - start.x, e.clientY - start.y) > 4) {
        dragging = true;
        el.setPointerCapture(e.pointerId);
        el.classList.add('panning');
      }
      if (!dragging) return;
      if (pinch && pointers.size === 2) {
        pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
        const now = spread(), was = pinch;
        pinch = now;
        setView((v) => zoomAt(pan(v, now.mx - was.mx, now.my - was.my), now.d / was.d, now.mx, now.my));
        return;
      }
      const dx = e.clientX - prev.x, dy = e.clientY - prev.y;
      pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      setView((v) => pan(v, dx, dy));
    };
    const onUp = (e: PointerEvent) => {
      if (!pointers.delete(e.pointerId)) return;
      if (pointers.size < 2) pinch = null;
      if (pointers.size === 1) { const [p] = pointers.values(); start = p; }
      if (pointers.size === 0) {
        if (dragging) swallowClick = true;
        dragging = false; start = null;
        el.classList.remove('panning');
      }
    };
    // A drag ends with a click on whatever is under the pointer; that must not change the selection.
    const onClick = (e: MouseEvent) => {
      if (swallowClick) { swallowClick = false; e.stopPropagation(); e.preventDefault(); }
    };
    const onDbl = (e: MouseEvent) => { if (inPlot(e.target)) setView((v) => zoomAt(v, 2, e.clientX, e.clientY)); };

    el.addEventListener('wheel', onWheel, { passive: false });
    el.addEventListener('pointerdown', onDown);
    el.addEventListener('pointermove', onMove);
    el.addEventListener('pointerup', onUp);
    el.addEventListener('pointercancel', onUp);
    el.addEventListener('click', onClick, true);
    el.addEventListener('dblclick', onDbl);
    return () => {
      el.removeEventListener('wheel', onWheel);
      el.removeEventListener('pointerdown', onDown);
      el.removeEventListener('pointermove', onMove);
      el.removeEventListener('pointerup', onUp);
      el.removeEventListener('pointercancel', onUp);
      el.removeEventListener('click', onClick, true);
      el.removeEventListener('dblclick', onDbl);
    };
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
    const { xd, yd } = domains(box, view);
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
      clip: true,
      tooltip: {
        use: tooltip,
        sticky: false,
        format: (pt) => pt.datum.kind === 'entity'
          ? `${displayName(pt.datum)}\n${pt.datum.type}`
          : `${pt.datum.name}\nFact about ${names.get(pt.datum.id) ?? pt.datum.id}`,
      },
    });
  }, [L, sel, matches, hidden, box, types, view]);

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
        {definition ? <Chart definition={definition} style={{ height: '100%' }} onRender={(ctx) => { rendered.current = ctx; }}
          ariaLabel="Entities and facts placed by meaning: similar ones sit close together. Scroll or pinch to zoom, drag to pan." /> : null}
        {view !== HOME ? <button type="button" className="latent-reset" onClick={() => setView(HOME)}>Reset view</button> : null}
      </div>
    </div>
  );
}
