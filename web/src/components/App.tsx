import { useEffect, useRef, type ReactNode } from 'react';
import { closePanel, openOverview, openSearch, poll, refresh, select, setProject, setTab } from '../actions';
import { fit, redraw } from '../graph';
import { get, memoryTab, useStore, type Tab } from '../store';
import { readTheme } from '../theme';
import { darkScheme, plural, readSaved, reduceMotion, save } from '../util';
import { Ico } from './bits';
import { JobDialog, SearchDialog, Toast } from './Dialogs';
import { Latent } from './Latent';
import { MapView } from './MapView';
import { openChecks, Panel } from './Panel';
import { Activity } from './Activity';
import { openFocusCount, Today } from './Today';
import { Usage } from './Usage';

export function App() {
  const tab = useStore((s) => s.tab);
  useEffect(() => {
    readTheme();
    const onScheme = () => { readTheme(); redraw(); };
    darkScheme.addEventListener('change', onScheme);
    refresh().then(() => { fit(false); poll(); });
    const t = setInterval(poll, 2000);
    const onKey = (ev: KeyboardEvent) => {
      if (document.querySelector('dialog[open]')) return; // dialogs handle their own keys
      const typing = /^(INPUT|TEXTAREA|SELECT)$/.test((document.activeElement as HTMLElement | null)?.tagName ?? '');
      if (ev.key === '/' && !typing) { ev.preventDefault(); openSearch(); }
      else if (ev.key === 'Escape') { if (get().sel) select(null); else if (get().overviewOpen) closePanel(); }
    };
    document.addEventListener('keydown', onKey);
    return () => { darkScheme.removeEventListener('change', onScheme); clearInterval(t); document.removeEventListener('keydown', onKey); };
  }, []);
  return (
    <>
      <TopBar />
      <main className="layout">
        <Nav />
        <section className="map" aria-label="Memory map">
          {tab === 'timeline' ? <Today /> : tab === 'usage' ? <Usage /> : tab === 'latent' ? <Latent /> : tab === 'activity' ? <Activity /> : null}
          <MapView hidden={tab !== 'map'} />
        </section>
        <PanelResize />
        <Panel />
      </main>
      <SearchDialog />
      <JobDialog />
      <Toast />
    </>
  );
}

const MARK = ['M6.2 21.2c-1.6 0-2.6-.9-2.4-1.9.3-1.3 2.4-2 4.9-2.1l6.1-.1c2.7 0 5 .7 5.3 2 .2 1.1-1 2.1-2.8 2.1z', 'M8.1 15.9c-1.2 0-1.9-.7-1.7-1.5.3-1.1 2-1.7 4-1.7 2.2 0 4.1.5 4.3 1.6.2.9-.7 1.6-2.2 1.6z', 'M9.6 11.4c-.9 0-1.4-.6-1.2-1.3.2-.9 1.4-1.4 2.7-1.4 1.5 0 2.7.5 2.8 1.3.1.8-.6 1.4-1.6 1.4z', 'M10.9 7.5c-.6 0-1-.5-.8-1 .2-.7 1-1 1.8-1 .9 0 1.6.4 1.6 1 0 .6-.5 1-1.2 1z'];

function TopBar() {
  const s = useStore((s) => s);
  const P = s.projects;
  const live = useRef<HTMLSpanElement>(null);
  useEffect(() => { // pulse the live dot on each live update
    const el = live.current;
    if (!el || !s.updatedAt || reduceMotion.matches) return;
    el.classList.remove('pulse'); void el.offsetWidth; el.classList.add('pulse');
  }, [s.updatedAt]);
  return (
    <header className="bar">
      <div className="brand">
        <svg className="mark" viewBox="0 0 24 24" aria-hidden="true">{MARK.map((d) => <path key={d} d={d} />)}</svg>
        <span className="word">cairn</span>
      </div>
      <form className="search" role="search" onSubmit={(e) => e.preventDefault()}>
        {/* Only opens the search modal; typing happens there. */}
        <input type="search" placeholder="Search memory" autoComplete="off" spellCheck={false} aria-label="Search memory" aria-keyshortcuts="/"
          value={s.query} readOnly onFocus={(e) => { e.currentTarget.blur(); openSearch(); }} />
        <kbd className="key" aria-hidden="true">/</kbd>
      </form>
      <div id="projectSlot">
        {P && (P.projects.length || P.me) ? (
          <div className="project-pick">
            <label htmlFor="projectSelect">Project</label>
            <select id="projectSelect" value={s.project ?? ''} onChange={(e) => setProject(e.target.value)}>
              {P.me ? <option value={P.mine}>My team ({P.me.entities})</option> : null}
              <option value="">All projects</option>
              {P.projects.map((p) => <option key={p.id} value={p.id}>{p.name} ({p.entities})</option>)}
              {P.unassigned > 0 ? <option value={P.none}>Not in a project ({P.unassigned})</option> : null}
            </select>
          </div>
        ) : null}
      </div>
      {memoryTab(s) ? (
        <button type="button" className="btn small" id="overviewBtn" aria-controls="panel"
          onClick={() => (s.overviewOpen && !s.sel ? closePanel() : openOverview())}>Overview</button>
      ) : null}
      <div className="status">
        {s.stats ? <>
          <span title={s.stats.db}>{plural(s.stats.entities, 'entity', 'entities')}, {plural(s.stats.facts, 'fact', 'facts')}</span>
          {s.stats.stale > 0 ? <button className="check" type="button" onClick={openChecks}>{s.stats.stale} to check</button> : null}
          <span ref={live} className="live on" title="Changes made by agents appear here automatically">{s.updatedAt ? 'Updated ' + s.updatedAt : 'Live'}</span>
        </> : null}
      </div>
    </header>
  );
}

const NAV: { cat: string; tabs: { id: Tab; label: string; icon: string[] }[] }[] = [
  { cat: 'Work', tabs: [{ id: 'timeline', label: 'Today', icon: ['M4 5h16v15H4z', 'M4 10h16', 'M8 3v4', 'M16 3v4', 'M8 14h3'] }] },
  { cat: 'Memory', tabs: [
    { id: 'map', label: 'Map', icon: ['M9 4L3 6.5v13.5l6-2.5 6 2.5 6-2.5V4l-6 2.5z', 'M9 4v13.5', 'M15 6.5V20'] },
    { id: 'activity', label: 'Activity', icon: ['M3 12h4l3-8 4 16 3-8h4'] },
    { id: 'latent', label: 'Latent space', icon: ['M6 7a2 2 0 1 0 0-.01', 'M17 6a2 2 0 1 0 0-.01', 'M11 13a2 2 0 1 0 0-.01', 'M7 18a2 2 0 1 0 0-.01', 'M18 17a2 2 0 1 0 0-.01'] },
  ] },
  { cat: 'Insights', tabs: [{ id: 'usage', label: 'Usage', icon: ['M3 21h18', 'M6 21v-7', 'M11 21V5', 'M16 21v-10', 'M21 21v-4'] }] },
];

function Nav() {
  const tab = useStore((s) => s.tab);
  const count = useStore((s) => openFocusCount(s.focuses));
  const items: ReactNode[] = [];
  for (const { cat, tabs } of NAV) {
    const id = 'cat' + cat;
    items.push(<p className="tabs-cat" id={id} key={id}>{cat}</p>,
      <div role="tablist" aria-orientation="vertical" aria-labelledby={id} key={id + 'l'}>
        {tabs.map((t) => (
          <button key={t.id} type="button" role="tab" aria-selected={tab === t.id} onClick={() => setTab(t.id)}>
            <Ico d={t.icon} size={16} /><span>{t.label}</span>
            {t.id === 'timeline' ? <span className="count">{count || ''}</span> : null}
          </button>))}
      </div>);
  }
  return <nav className="tabs" aria-label="Views">{items}</nav>;
}

const PANEL_MIN = 300;
function setPanelWidth(w: number, persist: boolean) {
  const max = Math.max(PANEL_MIN, Math.round(window.innerWidth * 0.7));
  const v = Math.round(Math.min(max, Math.max(PANEL_MIN, w)));
  document.documentElement.style.setProperty('--panel-w', v + 'px');
  if (persist) save('cairn.panelWidth', String(v));
  return v;
}

/** Drag (or arrow keys) to resize the side panel; double-click resets it. */
function PanelResize() {
  const ref = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; w: number } | null>(null);
  const width = () => document.getElementById('panel')?.getBoundingClientRect().width ?? 400;
  useEffect(() => {
    setPanelWidth(Number(readSaved('cairn.panelWidth')) || 400, false);
    const onResize = () => setPanelWidth(width(), false);
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);
  return (
    <div className="panel-resize" ref={ref} role="separator" aria-orientation="vertical" aria-controls="panel" aria-label="Resize side panel" tabIndex={0}
      onPointerDown={(ev) => { ev.currentTarget.setPointerCapture(ev.pointerId); drag.current = { x: ev.clientX, w: width() }; ev.currentTarget.classList.add('dragging'); document.body.classList.add('resizing'); }}
      // The panel is on the right, so dragging left widens it.
      onPointerMove={(ev) => { if (drag.current) setPanelWidth(drag.current.w + drag.current.x - ev.clientX, false); }}
      onPointerUp={(ev) => { if (!drag.current) return; drag.current = null; ev.currentTarget.classList.remove('dragging'); document.body.classList.remove('resizing'); setPanelWidth(width(), true); }}
      onDoubleClick={() => setPanelWidth(400, true)}
      onKeyDown={(ev) => {
        const step = ev.shiftKey ? 80 : 20;
        if (ev.key === 'ArrowLeft') setPanelWidth(width() + step, true);
        else if (ev.key === 'ArrowRight') setPanelWidth(width() - step, true);
        else return;
        ev.preventDefault();
      }} />
  );
}
