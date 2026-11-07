import { useEffect, useRef } from 'react';
import { explore, select, showAll } from '../actions';
import { attach, fit, relayout, zoomCenter } from '../graph';
import { set, useStore } from '../store';
import { save } from '../util';
import { TypeIcon } from './bits';

/** The map canvas. Kept mounted (hidden) on other tabs so the layout and view survive. */
export function MapView({ hidden }: { hidden: boolean }) {
  const ref = useRef<HTMLCanvasElement>(null);
  useEffect(() => attach(ref.current!, select, explore), []);
  return (
    <>
      <canvas id="graph" ref={ref} tabIndex={0} hidden={hidden}
        aria-label="Map of remembered entities. Use arrow keys to pan, plus and minus to zoom; the panel lists the same content." />
      {hidden ? null : <><FocusChip /><Legend /><div className="zoom">
        <button type="button" aria-label="Zoom in" onClick={() => zoomCenter(1.3)}>+</button>
        <button type="button" aria-label="Zoom out" onClick={() => zoomCenter(1 / 1.3)}>−</button>
        <button type="button" aria-label="Fit everything in view" onClick={() => fit()}>Fit</button>
      </div></>}
    </>
  );
}

function FocusChip() {
  const focus = useStore((s) => s.focus);
  const node = useStore((s) => s.node);
  if (!focus) return null;
  return (
    <div className="focus">
      <span>Around <strong>{node && node.id === focus ? node.name : focus}</strong></span>
      <button type="button" className="btn small" onClick={showAll}>Show all</button>
    </div>
  );
}

function Legend() {
  const stats = useStore((s) => s.stats);
  const hidden = useStore((s) => s.hidden);
  return (
    <div className="legend" aria-label="Entity types: select to hide or show">
      {(stats?.types ?? []).map((t) => {
        const shown = !hidden.has(t.type);
        return (
          <button key={t.type} type="button" aria-pressed={shown} title={shown ? `Hide ${t.type}` : `Show ${t.type}`}
            onClick={() => {
              const h = new Set(hidden);
              if (shown) h.add(t.type); else h.delete(t.type);
              save('cairn.hidden', JSON.stringify([...h]));
              set({ hidden: h });
              relayout();
            }}>
            <TypeIcon type={t.type} />{t.type}<span className="count">{t.count}</span>
          </button>
        );
      })}
    </div>
  );
}
