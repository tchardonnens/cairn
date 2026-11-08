import { useSyncExternalStore } from 'react';
import type { Attention, Entity, Focuses, JobProgress, Overview, Projects, Search, Stats, Timeline } from './api';
import { readSaved } from './util';

export type Tab = 'timeline' | 'map' | 'activity' | 'latent' | 'usage';
const TABS: Tab[] = ['timeline', 'map', 'activity', 'latent', 'usage'];
const savedTab = readSaved('cairn.tab');

export interface State {
  tab: Tab;
  project: string | null;   // '' = whole map, null until chosen (then: my view)
  projects: Projects | null;
  stats: Stats | null;
  overview: Overview | null;
  attention: Attention | null;
  timeline: Timeline | null;
  focuses: Focuses | null;
  jobProgress: JobProgress | null;
  prs: Record<string, string>; // lowercase `repo#number` -> PR state
  sel: string | null;        // selected entity id
  node: Entity | null;       // its details
  overviewOpen: boolean;
  focus: string | null;      // entity whose neighbourhood the map shows
  query: string;
  search: Search | null;
  matches: Set<string> | null;
  searchOpen: boolean;
  hidden: Set<string>;       // entity types hidden on the map
  graphShown: number;        // entities on the map / in scope
  graphTotal: number;
  updatedAt: string | null;  // last live update, for the status dot
  toast: { msg: string; error: boolean; n: number } | null;
  jobDialog: number | null;
}

let state: State = {
  tab: TABS.find((t) => t === savedTab) ?? 'timeline',
  project: readSaved('cairn.project'),
  projects: null, stats: null, overview: null, attention: null, timeline: null, focuses: null, jobProgress: null, prs: {},
  sel: null, node: null, overviewOpen: false, focus: null,
  query: '', search: null, matches: null, searchOpen: false,
  hidden: new Set(JSON.parse(readSaved('cairn.hidden') || '["issue","pull_request"]') as string[]),
  graphShown: 0, graphTotal: 0, updatedAt: null, toast: null, jobDialog: null,
};

const listeners = new Set<() => void>();
export const get = () => state;
export function set(patch: Partial<State>) {
  state = { ...state, ...patch };
  listeners.forEach((l) => l());
}
export function subscribe(l: () => void) { listeners.add(l); return () => { listeners.delete(l); }; }

export function useStore<T>(pick: (s: State) => T): T {
  return useSyncExternalStore(subscribe, () => pick(state));
}

export const memoryTab = (s: State = state) => s.tab === 'map' || s.tab === 'activity' || s.tab === 'latent';
