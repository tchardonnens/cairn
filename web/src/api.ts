// Shapes of cairn's JSON API (src/ui.rs). The server is ours and local, so responses are trusted as typed.

export type Ts = number; // unix seconds

export interface Stats {
  db: string; project: string; version: string;
  entities: number; facts: number; relations: number; stale: number;
  types: { type: string; count: number }[];
  embed: { state: 'ready' | 'loading' | 'off' | 'failed'; model?: string; error?: string };
}

export interface GraphNode {
  id: string; name: string; type: string; summary: string;
  degree: number; facts: number; stale: number; pinned: boolean; updated_at: Ts;
}
export interface GraphEdge { src: string; dst: string; rel: string; stale: boolean }
export interface Graph { nodes: GraphNode[]; edges: GraphEdge[]; total: number }

export interface Fact { id: number; text: string; source: string | null; stale: boolean; created_at: Ts }
export interface Link { id: string; name: string; type: string; rel: string; stale: boolean; source: string | null }
export interface Entity {
  id: string; name: string; type: string; summary: string; aliases: string[];
  created_at: Ts; updated_at: Ts; pinned: boolean; degree: number;
  fact_list: Fact[]; outgoing: Link[]; incoming: Link[];
  history: { text: string; retired_at: Ts }[];
}

export type Via = 'id' | 'exact' | 'keyword' | 'semantic';
export interface SearchResult {
  id: string; name: string; type: string; summary: string; degree: number; updated_at: Ts;
  via: Via[]; matched: { id: number; text: string; via: Via[] }[];
}
export interface Search { results: SearchResult[]; notes: string[]; error?: string }

export interface Projects {
  mine: string; none: string; unassigned: number;
  me: { id: string; name: string; entities: number; teams: { id: string; name: string }[] } | null;
  projects: { id: string; name: string; type: string; entities: number }[];
}

export interface Overview {
  stale: { id: number; entity: string; name: string; text: string; source: string | null }[];
  recent: { id: string; name: string; type: string; updated_at: Ts }[];
  prs: { id: string; name: string; state: string | null; updated_at: Ts }[];
}

export type JobState = 'queued' | 'running' | 'done' | 'failed' | 'canceled';
export interface Job {
  id: number; key: string; kind: string; entity: string; state: JobState; cwd: string; log_path: string | null;
  created_at: Ts; started_at: Ts | null; finished_at: Ts | null; exit_code: number | null; outcome: string | null;
}
export interface AttentionItem {
  key: string; kind: string; label: string; entity: string; name: string; reason: string; prompt: string;
  severity: 0 | 1 | 2; runnable: boolean; url: string | null;
}
export interface Attention { items: AttentionItem[]; jobs: Job[] }

export interface WorkItem {
  id: string; name: string; type: string; state: string | null; summary: string; note: string;
  lane: string; parent: string | null; url: string | null; updated_at: Ts;
}
export interface Timeline { items: WorkItem[]; deps: { src: string; dst: string }[]; lanes: { id: string; name: string }[] }

export interface Note { id: number; text: string; at: Ts }
export interface Focus {
  id: string; name: string; summary: string; updated_at: Ts;
  status: Note | null; next: Note | null; blocked: Note[]; notes: Note[];
  work: { id: string; name: string; type: string; state: string | null; url: string | null; updated_at: Ts }[];
}
export interface Focuses { focuses: Focus[]; job: Job | null }

export interface JobProgress {
  job: Job; phase: number; tokens: number; context: number; context_window: number | null;
  tool_calls: number; elapsed: number; prompt_sent: boolean; done: boolean;
  activity: { kind: string; text: string; at: string }[];
}
/** The session fields are absent when the job's Codex session file can't be found. */
export const withProgressDefaults = (p: Partial<JobProgress> & Pick<JobProgress, 'job' | 'phase' | 'elapsed'>): JobProgress =>
  ({ tokens: 0, context: 0, context_window: null, tool_calls: 0, prompt_sent: false, done: false, activity: [], ...p });

/** One embedding: an entity (`name` is its name) or a current fact (`name` is the fact's text, `id` its entity). */
export interface Latent { points: { id: string; name: string; type: string; kind: 'entity' | 'fact'; fact?: number; x: number; y: number }[]; explained: number[]; model?: string; error?: string }

/** One change to memory, for the Activity feed. `kind` says what happened. */
export interface ActivityEvent {
  ts: Ts; key: string; kind: 'entity' | 'fact' | 'retired' | 'link' | 'unlink';
  entity: { id: string; name: string; type: string };
  text?: string; replaces?: string; rel?: string; other?: { id: string; name: string; type: string };
}
export interface Activity { events: ActivityEvent[]; next: string | null }

export interface Usage {
  since: Ts | null;
  graph: { entities: number; live: number; superseded: number; relations: number; reads: number;
    per_day: { day: string; facts: number; replaced: number; entities: number }[];
    top: { id: string; name: string; reads: number }[]; types: { type: string; count: number }[] };
  sessions: null | {
    total: number; with_cairn: number; recall_hits: number; recall_empty: number; recall_tokens_median: number;
    calls: Record<string, number>; with: { tokens: number; calls: number }; without: { tokens: number; calls: number };
    sources: { name: string; dir: string; total: number; with_cairn: number; calls: Record<string, number> }[];
    per_day: { day: string; sessions: number; with_cairn: number; recalls: number; other_calls: number }[];
  };
  jobs: { state: string; count: number }[];
}

const TOKEN = document.querySelector<HTMLMetaElement>('meta[name="cairn-token"]')?.content ?? '';

export async function api<T>(path: string): Promise<T> {
  const r = await fetch(path, { cache: 'no-store' });
  const j = await r.json().catch(() => ({ error: r.statusText }));
  if (!r.ok) throw new Error(j.error || r.statusText);
  return j as T;
}

/** The UI's only writes: run, dismiss, cancel, refresh_focuses. */
export async function postAction(name: string, args: Record<string, unknown>): Promise<string> {
  const r = await fetch('/api/action/' + name, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Cairn-Token': TOKEN },
    body: JSON.stringify(args),
  });
  const j = await r.json().catch(() => ({ error: r.statusText }));
  if (!r.ok || j.error) throw new Error(j.error || r.statusText);
  return j.text;
}

export const scopeQuery = (project: string) => (project ? '?project=' + encodeURIComponent(project) : '');
