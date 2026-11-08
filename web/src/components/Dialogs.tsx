import { useEffect, useRef, useState, type MouseEvent, type ReactNode } from 'react';
import Markdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { api, type Job, type Search as S, type Via } from '../api';
import { clearSearch, runSearch, select, setQuery, toast } from '../actions';
import { get, set, useStore } from '../store';
import { ago, plural } from '../util';
import { Marked, TypeIcon } from './bits';

/** A native modal dialog, open while `open` is true. `onClose` runs on Esc, a click outside it, or ×. */
function Modal({ open, onClose, className, label, children }: { open: boolean; onClose: () => void; className: string; label: string; children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const d = ref.current!;
    if (open && !d.open) d.showModal();
    if (!open && d.open) d.close();
  }, [open]);
  // A click on the backdrop lands on the dialog itself, outside its box.
  const outside = (e: MouseEvent<HTMLDialogElement>) => {
    if (e.target !== e.currentTarget) return;
    const r = e.currentTarget.getBoundingClientRect();
    if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) onClose();
  };
  return <dialog ref={ref} className={className} aria-label={label} onClose={onClose} onClick={outside}>{open ? children : null}</dialog>;
}

// ------------------------------------------------------------------ search

/** How a result was found, in words. Every search runs all of these and merges them. */
const VIA: Record<Via, [string, string]> = {
  id: ['Name', 'Matches its id, name or another name'],
  exact: ['Exact text', 'Contains exactly what you typed'],
  keyword: ['Words', 'Shares words with your search, spelling mistakes forgiven'],
  semantic: ['Meaning', 'Similar in meaning, even with different words'],
};

let picked = false; // closing after a pick keeps the matches highlighted on the map

/** Search in a modal: results as cards, picking one opens it in the panel. */
export function SearchDialog() {
  const open = useStore((s) => s.searchOpen);
  const query = useStore((s) => s.query);
  const search = useStore((s) => s.search);
  const [text, setText] = useState(query);
  useEffect(() => { if (open) setText(get().query); }, [open]);
  useEffect(() => {
    if (!open || text === get().query) return;
    const t = setTimeout(() => { setQuery(text); runSearch(); }, 220);
    return () => clearTimeout(t);
  }, [text, open]);
  const close = () => { if (picked) { picked = false; set({ searchOpen: false }); } else clearSearch(); };
  const pick = (id: string) => { picked = true; set({ searchOpen: false }); select(id); };
  return (
    <Modal open={open} onClose={close} className="search-dialog" label="Search memory">
      <div className="search-top">
        <input type="text" placeholder="Search memory" autoComplete="off" spellCheck={false} aria-label="Search memory" autoFocus
          value={text} onChange={(e) => setText(e.target.value)} onKeyDown={(e) => { if (e.key === 'Enter') { setQuery(text); runSearch(); } }} />
        <button type="button" className="panel-close" aria-label="Close search" title="Close (Esc)" onClick={close}>×</button>
      </div>
      <div className="search-body">
        {search && query.trim() ? <Results s={search} query={query} pick={pick} /> : <p className="muted search-hint">Names, facts and meaning. Results open in the map.</p>}
      </div>
    </Modal>
  );
}

function ViaTags({ via }: { via: Via[] }) {
  const list = via.filter((v) => VIA[v]);
  if (!list.length) return null;
  return <div className="via" aria-label={'Found by: ' + list.map((v) => VIA[v][0]).join(', ')}>
    {list.map((v) => <span key={v} className={'via-tag via-' + v} title={VIA[v][1]}>{VIA[v][0]}</span>)}
  </div>;
}

function Results({ s, query, pick }: { s: S; query: string; pick: (id: string) => void }) {
  const q = query.trim();
  const words = q.split(/\s+/).filter((w) => w.length > 1);
  const notes = s.notes.filter((n) => !n.startsWith('filter ')).map((note) => {
    if (!note.startsWith('corrected ')) return <p className="note" key={note}>{note}</p>;
    let fixed = query;
    for (const pair of note.slice('corrected '.length).split(', ')) {
      const [from, to] = pair.split(' → ');
      fixed = fixed.replace(new RegExp(`\\b${from.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\b`, 'i'), to);
    }
    return <p className="note" key={note}>Showing results for <strong>{fixed}</strong></p>;
  });
  return (
    <>
      <h2>{s.results.length ? plural(s.results.length, 'match', 'matches') : 'No matches'}<span className="n"> for “{q}”</span></h2>
      {s.error ? <p className="note">{s.error}</p> : null}
      {notes}
      {!s.results.length ? <p className="muted">Nothing remembered about this yet.</p> : null}
      <ul className="results">{s.results.map((r) => {
        const more = r.matched.length - 2;
        return (
          <li key={r.id}><button type="button" className="result" onClick={() => pick(r.id)}>
            <div className="head"><TypeIcon type={r.type} /><span className="name"><Marked text={r.name} words={words} /></span><ViaTags via={r.via} /></div>
            <div className="line">{r.type} · <code className="id">{r.id}</code> · {plural(r.degree, 'link', 'links')} · {ago(r.updated_at)}</div>
            {r.summary ? <p className="summary"><Marked text={r.summary} words={words} /></p> : null}
            {r.matched.slice(0, 2).map((f) => <blockquote key={f.id}><Marked text={f.text} words={words} /></blockquote>)}
            {more > 0 ? <p className="more-facts">+{plural(more, 'more matching fact', 'more matching facts')}</p> : null}
          </button></li>
        );
      })}</ul>
    </>
  );
}

// ------------------------------------------------------------------ job

/** A job's prompt and log. */
export function JobDialog() {
  const id = useStore((s) => s.jobDialog);
  const [d, setD] = useState<{ job: Job; prompt: string; log: string | null } | null>(null);
  useEffect(() => {
    setD(null);
    if (id == null) return;
    api<{ job: Job; prompt: string; log: string | null }>('/api/job?id=' + id).then(setD, (e: Error) => { toast(e.message, true); set({ jobDialog: null }); });
  }, [id]);
  const close = () => set({ jobDialog: null });
  return (
    <Modal open={id != null && d != null} onClose={close} className="job-dialog" label="Agent job">
      {d ? <>
        <h2>Job #{d.job.id} · {d.job.state}</h2>
        <p className="muted small">In <code>{d.job.cwd}</code>{d.job.log_path ? <> · log <code>{d.job.log_path}</code></> : null}</p>
        <h3>Prompt</h3><Md text={d.prompt} />
        <Output log={d.log} />
        <div className="actions"><button type="button" className="btn" onClick={close}>Close</button></div>
      </> : null}
    </Modal>
  );
}

/** The agent's final answer as Markdown; the run before it (commands, tool calls) as plain log text. */
function Output({ log }: { log: string | null }) {
  if (!log) return <><h3>Output</h3><p className="muted">(nothing yet)</p></>;
  // Codex ends its log with "tokens used\n<n>\n<final answer>".
  const m = /\ntokens used\n[\d,]+\n([\s\S]*)$/.exec(log);
  if (!m) return <><h3>Output</h3><pre className="job-pre">{log}</pre></>;
  return <>
    <h3>Answer</h3><Md text={m[1]} />
    <details className="job-log"><summary>Full log</summary><pre className="job-pre">{log.slice(0, m.index)}</pre></details>
  </>;
}

/** Agent text as Markdown. Raw HTML stays text; links open in a new tab. */
function Md({ text }: { text: string }) {
  return (
    <div className="job-pre md">
      <Markdown remarkPlugins={[remarkGfm]} components={{ a: ({ node: _, ...p }) => <a {...p} target="_blank" rel="noopener noreferrer" /> }}>{text}</Markdown>
    </div>
  );
}

// ------------------------------------------------------------------ toast

export function Toast() {
  const t = useStore((s) => s.toast);
  const [show, setShow] = useState(false);
  useEffect(() => {
    if (!t) return;
    setShow(true);
    const h = setTimeout(() => setShow(false), t.error ? 6000 : 2200);
    return () => clearTimeout(h);
  }, [t]);
  return <div className={'toast' + (show ? ' show' : '') + (t?.error ? ' error' : '')} role="status" aria-live="polite">{t?.msg}</div>;
}
