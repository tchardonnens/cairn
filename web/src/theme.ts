import { darkScheme, hash } from './util';

const PALETTE = {
  light: ['#3b82f6', '#f59e0b', '#10b981', '#ec4899', '#8b5cf6', '#06b6d4', '#84cc16', '#f97316', '#6366f1', '#14b8a6', '#ef4444', '#a855f7'],
  dark: ['#60a5fa', '#fbbf24', '#34d399', '#f472b6', '#a78bfa', '#22d3ee', '#a3e635', '#fb923c', '#818cf8', '#2dd4bf', '#f87171', '#c084fc'],
};

/** Colours the canvases need, read from the CSS variables. */
export const T = { mist: '', paper: '', ink: '', slate: '', edge: '', trail: '', lichen: '', font: '', palette: PALETTE.light };

let colors = new Map<string, string>();

export function readTheme() {
  const cs = getComputedStyle(document.documentElement);
  const v = (n: string) => cs.getPropertyValue(n).trim();
  Object.assign(T, {
    mist: v('--mist'), paper: v('--paper'), ink: v('--granite'), slate: v('--slate'),
    edge: v('--edge'), trail: v('--trail'), lichen: v('--lichen'),
    font: v('--font'), palette: darkScheme.matches ? PALETTE.dark : PALETTE.light,
  });
  colors = new Map();
}

/** Colour per type: stable hash slot, linear probing among the types we know. */
export function typeColor(type: string): string {
  let c = colors.get(type);
  if (!c) {
    const used = new Set(colors.values());
    let i = hash(type) % T.palette.length;
    for (let k = 0; k < T.palette.length && used.has(T.palette[i]); k++) i = (i + 1) % T.palette.length;
    c = T.palette[i];
    colors.set(type, c);
  }
  return c;
}

/** Mix two #rrggbb colours: t = 0 gives a, t = 1 gives b. */
export function shade(a: string, b: string, t: number): string {
  const pa = parseInt(a.slice(1), 16), pb = parseInt(b.slice(1), 16);
  const ch = (p: number, sh: number) => (p >> sh) & 255;
  const mix = (sh: number) => Math.round(ch(pa, sh) + (ch(pb, sh) - ch(pa, sh)) * t);
  return '#' + ((mix(16) << 16) | (mix(8) << 8) | mix(0)).toString(16).padStart(6, '0');
}
