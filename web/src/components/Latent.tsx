import { useEffect, useRef, useState } from 'react';
import { api, scopeQuery, type Latent as L } from '../api';
import { select } from '../actions';
import { useStore } from '../store';
import { T, typeColor } from '../theme';
import { displayName } from '../util';

type Pt = L['points'][number];

/** Entities placed by their embeddings, projected to 2D (PCA, server side). Nearby dots mean similar text. */
export function Latent() {
  const project = useStore((s) => s.project);
  const sel = useStore((s) => s.sel);
  const matches = useStore((s) => s.matches);
  const version = useStore((s) => s.stats?.version);
  const [L, setL] = useState<L | null>(null);
  const [hover, setHover] = useState<Pt | null>(null);
  const [size, setSize] = useState(0);
  const cv = useRef<HTMLCanvasElement>(null);
  const shown = useRef<{ p: Pt; x: number; y: number }[]>([]);

  useEffect(() => {
    let live = true;
    api<L>('/api/latent' + scopeQuery(project ?? '')).then((l) => live && setL(l), (e: Error) => live && setL({ error: e.message, points: [], explained: [] }));
    return () => { live = false; };
  }, [project, version]);

  useEffect(() => {
    const ro = new ResizeObserver(() => setSize((n) => n + 1));
    ro.observe(cv.current!);
    return () => ro.disconnect();
  }, []);

  useEffect(() => {
    const el = cv.current;
    if (!el || !L) return;
    const r = el.getBoundingClientRect(), dpr = window.devicePixelRatio || 1;
    el.width = r.width * dpr; el.height = r.height * dpr;
    const c = el.getContext('2d')!;
    c.setTransform(dpr, 0, 0, dpr, 0, 0);
    c.clearRect(0, 0, r.width, r.height);
    const s = Math.max(10, Math.min(r.width, r.height) / 2 - 40);
    shown.current = L.points.map((p) => ({ p, x: r.width / 2 + p.x * s, y: r.height / 2 - p.y * s }));
    const lit = (p: Pt) => p.id === sel || p === hover || !!(matches && matches.has(p.id));
    c.font = `12px ${T.font}`;
    for (const { p, x, y } of shown.current) {
      c.globalAlpha = matches && !lit(p) ? 0.2 : 1;
      c.beginPath(); c.arc(x, y, lit(p) ? 6 : 4.5, 0, 2 * Math.PI);
      c.fillStyle = typeColor(p.type); c.fill();
      if (lit(p)) { c.lineWidth = 2; c.strokeStyle = T.ink; c.stroke(); }
    }
    c.globalAlpha = 1;
    // Labels: highlighted ones first, then any other that fits without overlapping.
    const boxes: number[][] = [];
    c.textBaseline = 'middle';
    for (const { p, x, y } of [...shown.current].sort((a, b) => Number(lit(b.p)) - Number(lit(a.p)))) {
      if (matches && !lit(p)) continue;
      const text = displayName(p), w = c.measureText(text).width, box = [x + 8, y - 8, x + 12 + w, y + 8];
      if (!lit(p) && boxes.some((o) => box[0] < o[2] && o[0] < box[2] && box[1] < o[3] && o[1] < box[3])) continue;
      boxes.push(box);
      c.fillStyle = lit(p) ? T.ink : T.slate;
      c.fillText(text, x + 8, y);
    }
  }, [L, sel, matches, hover, size]);

  const hit = (ev: React.PointerEvent | React.MouseEvent): Pt | null => {
    const r = ev.currentTarget.getBoundingClientRect(), mx = ev.clientX - r.left, my = ev.clientY - r.top;
    let best: Pt | null = null, bd = 100; // within 10px
    for (const { p, x, y } of shown.current) { const d = (x - mx) ** 2 + (y - my) ** 2; if (d < bd) { bd = d; best = p; } }
    return best;
  };
  const n = L?.points.length ?? 0;
  const pct = (v: number) => Math.round(100 * v) + '%';
  return (
    <div className="workview latent" id="latent">
      <div className="latent-head">
        <h2>Latent space</h2>
        {L ? <p className="muted small">{L.error ? 'Could not load: ' + L.error
          : n < 3 ? 'Not enough embedded entities yet. They appear once meaning search has indexed them.'
            : `${n} entities placed by meaning: close together means similar text. The two axes hold ${pct(L.explained[0] + L.explained[1])} of the variation${L.model ? ` (${L.model}).` : '.'}`}</p> : null}
        <p className="latent-key">{[...new Set(L?.points.map((p) => p.type))].sort().map((t) => <span key={t}><i style={{ background: typeColor(t) }} />{t}</span>)}</p>
      </div>
      <canvas className="latent-canvas" ref={cv} style={{ cursor: hover ? 'pointer' : undefined }}
        aria-label="Entities placed by meaning: similar entities sit close together"
        onPointerMove={(e) => { const p = hit(e); if (p !== hover) setHover(p); }}
        onPointerLeave={() => setHover(null)}
        onClick={(e) => { const p = hit(e); if (p) select(p.id); }} />
    </div>
  );
}
