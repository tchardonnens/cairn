export function hash(s: string): number {
  let x = 2166136261;
  for (let i = 0; i < s.length; i++) { x ^= s.charCodeAt(i); x = Math.imul(x, 16777619); }
  return x >>> 0;
}
export const rand = (s: string) => (hash(s) % 100000) / 100000;

export function ago(ts: number): string {
  const s = Math.max(0, Date.now() / 1000 - ts);
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  if (s < 86400 * 14) { const d = Math.floor(s / 86400); return d === 1 ? 'yesterday' : `${d} days ago`; }
  return new Date(ts * 1000).toLocaleDateString();
}

export const relText = (r: string) => r.replace(/_/g, ' ');
export const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

export function readSaved(key: string): string | null {
  try { return localStorage.getItem(key); } catch { return null; }
}
export function save(key: string, value: string) {
  try { localStorage.setItem(key, value); } catch { /* storage unavailable */ }
}

/** Entities saved without a title carry their id as name ("decision:split-storage"); show it as words. */
export function displayName(n: { id: string; name: string }): string {
  const m = n.name === n.id && /^[a-z_]+:(.+)$/.exec(n.name);
  return m ? m[1].replace(/[-_]+/g, ' ').replace(/^./, (c) => c.toUpperCase()) : n.name;
}

export const isUrl = (s: string | null | undefined) => /^https?:\/\//i.test(s || '');
export const reduceMotion = matchMedia('(prefers-reduced-motion: reduce)');
export const darkScheme = matchMedia('(prefers-color-scheme: dark)');
