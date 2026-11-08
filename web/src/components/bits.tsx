// Small shared pieces. Agent-written text is only ever rendered as text (React escapes it).
import { useState, type ReactNode } from 'react';
import { select } from '../actions';
import { BRANDS, ICONS, iconFor } from '../icons';
import { useStore } from '../store';
import { shade, T, typeColor } from '../theme';
import { displayName, readSaved, save } from '../util';

/** An entity type's icon, coloured like the type. */
export function TypeIcon({ type, size = 16 }: { type: string; size?: number }) {
  useStore((s) => s.stats); // recolour when the theme or types change
  return (
    <svg className="ticon" viewBox="0 0 24 24" width={size} height={size} aria-hidden="true" style={{ color: shade(typeColor(type), T.ink, 0.35) }}>
      {ICONS[iconFor(type)].map((d) => <path key={d} d={d} />)}
    </svg>
  );
}

/** A line icon by path list. */
export function Ico({ d, size = 15 }: { d: string[]; size?: number }) {
  return <svg className="ticon" viewBox="0 0 24 24" width={size} height={size} aria-hidden="true">{d.map((p) => <path key={p} d={p} />)}</svg>;
}

export function EntityButton({ id, name, type }: { id: string; name: string; type?: string }) {
  return (
    <button type="button" className={type ? 'link with-icon' : 'link'} onClick={() => select(id)}>
      {type ? <TypeIcon type={type} /> : null}<span>{displayName({ id, name })}</span>
    </button>
  );
}

/** A section that folds away. Its open state survives re-renders and reloads. */
export function Fold({ id, head, open: dflt = true, children }: { id: string; head: ReactNode; open?: boolean; children: ReactNode }) {
  const key = 'cairn.open.' + id;
  const [open, setOpen] = useState(() => { const v = readSaved(key); return v === null ? dflt : v !== '0'; });
  return (
    <details className="fold" open={open} onToggle={(e) => { const o = e.currentTarget.open; if (o !== open) { setOpen(o); save(key, o ? '1' : '0'); } }}>
      <summary>{head}</summary>
      {children}
    </details>
  );
}

// ------------------------------------------------------------------ external links

const URL_RE = /https?:\/\/[^\s<>"'`)\]]+/g;

/** A short, human label for a link: `dashboard#71679`, `CON-3566`, a Notion page title. */
function linkLabel(u: URL): string {
  const p = u.pathname.split('/').filter(Boolean).map((s) => { try { return decodeURIComponent(s); } catch { return s; } });
  const words = (slug: string) => slug.replace(/-?[0-9a-f]{12,}$/i, '').replace(/-/g, ' ').trim();
  if (/github\.com$/.test(u.hostname) && p.length >= 2) {
    if (/^(pull|issues)$/.test(p[2]) && p[3]) return `${p[1]}#${p[3]}`;
    if (p[2] === 'commit' && p[3]) return `${p[1]}@${p[3].slice(0, 7)}`;
    if (/^(blob|tree)$/.test(p[2]) && p.length > 4) return `${p[1]}/${p.slice(4).join('/')}`;
    return p.slice(0, 2).join('/');
  }
  if (/linear\.app$/.test(u.hostname)) {
    const i = p.indexOf('issue');
    if (i >= 0 && p[i + 1]) return p[i + 1].toUpperCase();
    const j = p.findIndex((s) => s === 'project' || s === 'view');
    if (j >= 0 && p[j + 1]) return words(p[j + 1]) || 'Linear ' + p[j];
  }
  if (/notion\.(so|com|site)$/.test(u.hostname)) return words(p[p.length - 1] || '') || 'Notion page';
  if (/slack\.com$/.test(u.hostname)) return p[0] === 'archives' ? 'Slack message' : 'Slack';
  const rest = p.join('/');
  return u.hostname.replace(/^www\./, '') + (rest ? '/' + (rest.length > 28 ? rest.slice(0, 27) + '…' : rest) : '');
}

const PR_LINK = /^https?:\/\/(?:www\.)?github\.com\/[^/]+\/([^/]+)\/pull\/(\d+)/i;
// GitHub octicons (16px): pull request, draft, merged, closed. Class sets the colour.
const OPEN = 'M1.5 3.25a2.25 2.25 0 1 1 3 2.122v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.25 2.25 0 0 1 1.5 3.25Zm5.677-.177L9.573.677A.25.25 0 0 1 10 .854V2.5h1A2.5 2.5 0 0 1 13.5 5v5.628a2.251 2.251 0 1 1-1.5 0V5a1 1 0 0 0-1-1h-1v1.646a.25.25 0 0 1-.427.177L7.177 3.427a.25.25 0 0 1 0-.354ZM3.75 2.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm0 9.5a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm8.25.75a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0Z';
const PR_ICONS: Record<string, [string, string]> = {
  open: ['open', OPEN],
  'in review': ['open', OPEN],
  draft: ['draft', 'M3.25 1A2.25 2.25 0 0 1 4 5.372v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.251 2.251 0 0 1 3.25 1Zm9.5 14a2.25 2.25 0 1 1 0-4.5 2.25 2.25 0 0 1 0 4.5ZM2.5 3.25a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0ZM3.25 12a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm9.5 0a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5ZM14 7.5a1.25 1.25 0 1 1-2.5 0 1.25 1.25 0 0 1 2.5 0Zm0-4.25a1.25 1.25 0 1 1-2.5 0 1.25 1.25 0 0 1 2.5 0Z'],
  merged: ['merged', 'M5.45 5.154A4.25 4.25 0 0 0 9.25 7.5h1.378a2.251 2.251 0 1 1 0 1.5H9.25A5.734 5.734 0 0 1 5 7.123v3.505a2.25 2.25 0 1 1-1.5 0V5.372a2.25 2.25 0 1 1 1.95-.218ZM4.25 13.5a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5Zm8.5-4.5a.75.75 0 1 0 0-1.5.75.75 0 0 0 0 1.5ZM5 3.25a.75.75 0 1 0 0 .005V3.25Z'],
  closed: ['closed', 'M3.25 1A2.25 2.25 0 0 1 4 5.372v5.256a2.251 2.251 0 1 1-1.5 0V5.372A2.251 2.251 0 0 1 3.25 1Zm9.5 5.5a.75.75 0 0 1 .75.75v3.378a2.251 2.251 0 1 1-1.5 0V7.25a.75.75 0 0 1 .75-.75Zm-2.03-5.273a.75.75 0 0 1 1.06 0l.97.97.97-.97a.748.748 0 0 1 1.265.332.75.75 0 0 1-.205.729l-.97.97.97.97a.751.751 0 0 1-.018 1.042.751.751 0 0 1-1.042.018l-.97-.97-.97.97a.749.749 0 0 1-1.275-.326.749.749 0 0 1 .215-.734l.97-.97-.97-.97a.75.75 0 0 1 0-1.06ZM2.5 3.25a.75.75 0 1 0 1.5 0 .75.75 0 0 0-1.5 0ZM3.25 12a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Zm9.5 0a.75.75 0 1 0 0 1.5.75.75 0 0 0 0-1.5Z'],
};

/** A link to an outside source: the platform's logo and a short label, opening in a new tab. */
export function LinkChip({ url }: { url: string }) {
  const pr = PR_LINK.exec(url);
  const state = useStore((s) => (pr ? s.prs[`${pr[1]}#${pr[2]}`.toLowerCase()] : undefined));
  let u: URL;
  try { u = new URL(url); } catch { return <>{url}</>; }
  if (!/^https?:$/.test(u.protocol)) return <>{url}</>; // only web links, never javascript: and the like
  const brand = BRANDS.find(([re]) => re.test(u.hostname))?.[1];
  if (state) {
    const icon = PR_ICONS[state] ?? PR_ICONS.open;
    return (
      <a className={'ext pr-' + icon[0]} href={u.href} target="_blank" rel="noopener noreferrer" title={`PR ${state}: ${u.href}`}>
        <svg viewBox="0 0 16 16" role="img" aria-label={`PR ${state}`}><path d={icon[1]} /></svg>
        <span>{linkLabel(u)}</span>
      </a>
    );
  }
  return (
    <a className={'ext' + (brand ? '' : ' plain')} href={u.href} target="_blank" rel="noopener noreferrer" title={(brand ? brand.name + ': ' : '') + u.href}>
      <svg viewBox="0 0 24 24" aria-hidden="true" style={brand?.color ? { color: brand.color } : undefined}>
        {brand ? <path d={brand.d} /> : ICONS.external.map((d) => <path key={d} d={d} />)}
      </svg>
      <span>{linkLabel(u)}</span>
    </a>
  );
}

/** Text with each URL in it turned into a link chip. */
export function Linkify({ text }: { text: string }) {
  const out: ReactNode[] = [];
  let last = 0;
  for (const m of text.matchAll(URL_RE)) {
    const url = m[0].replace(/[.,;:!?]+$/, '');
    out.push(text.slice(last, m.index), <LinkChip key={m.index} url={url} />);
    last = m.index + url.length;
  }
  out.push(text.slice(last));
  return <>{out}</>;
}

/** Text with the searched words highlighted. */
export function Marked({ text, words }: { text: string; words: string[] }) {
  if (!words.length) return <>{text}</>;
  const re = new RegExp(`(${words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`, 'ig');
  return <>{text.split(re).map((part, i) => (i % 2 ? <mark key={i}>{part}</mark> : part))}</>;
}
