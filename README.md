# cairn

Persistent knowledge graph memory for AI agents, built for minimal latency.

Agents waste a dozen tool calls per session rebuilding context they already worked out last time. cairn caches that knowledge as a graph (entities, facts, relations) in SQLite and serves it over MCP. Its main lever is not a tool at all: a **session brief** is injected into context when the session starts, so most sessions begin warm with zero calls.

- **One Rust binary**, no runtime, no async executor, no network. ~2.8 MB static, SQLite bundled.
- **Coarse tools**: one `recall` returns matches, their facts, relations and neighborhood in one block; one `remember` saves a whole batch atomically.
- **Facts carry provenance**: each fact can cite a file or URL. When a cited file changes in git, the fact is flagged ⚠ stale instead of silently lying.
- **History, not overwrite**: `supersede` retires a fact and links its replacement.

## Latency

Measured on a Linux container, release build (`cargo run --release --example bench -- <entities> <facts_per_entity>`):

| Graph | recall (depth 1) p50 / p95 | brief (2k tokens) | remember (small batch) |
|---|---|---|---|
| 2k entities, 10k facts, 4k relations | 1.8 ms / 2.1 ms | 0.9 ms | 60 µs |
| 20k entities, 100k facts, 40k relations ¹ | 5.5 ms / 6.8 ms | 3.2 ms | 85 µs |

| Cold path | p50 |
|---|---|
| process spawn → MCP `initialize` response | 1.8 ms |
| process spawn → first `recall` result | 5.7 ms |
| `SessionStart` hook, end to end | 4.7 ms |

¹ Worst case on purpose: synthetic text drawn from a 32-word vocabulary, so every term matches ~15% of entries. Real graphs have far more distinctive terms and are faster.

How it stays fast:

- Full-text search runs AND first and widens to OR only when needed, dropping terms too common to rank meaningfully.
- When a query still matches more than 2,000 entries, bm25 scores only the newest 400 instead of all of them, because FTS5 scores every match before applying a LIMIT.
- Prefix matching applies to the last term only; Porter stemming covers inflections.
- An exact id or alias is a primary-key lookup with no full-text search.
- Partial indexes keep stale counts and brief ranking off table scans. The brief ranks a bounded candidate set however large the graph grows.
- WAL mode, prepared-statement cache, one transaction per write batch.

## Install

### As a Claude Code plugin (recommended)

```bash
# from a clone of this repo, or after pushing it to GitHub:
/plugin marketplace add <path-or-github-owner/cairn>
/plugin install cairn@cairn
```

The plugin bundles the MCP server, the `SessionStart` hook that injects the brief, an opt-in `Stop` hook, and the `project-memory` skill that teaches the agent the conventions.

The first session compiles the binary in the background with `cargo` into the plugin's data directory, and tells the agent memory arrives next session. To skip that, prebuild it:

```bash
cargo install --path .          # puts `cairn` on your PATH; the launcher finds it
```

### As a plain MCP server (any MCP client)

```bash
cargo install --path .
```

```json
{ "mcpServers": { "cairn": { "command": "cairn", "args": ["serve"], "env": { "CAIRN_PROJECT_DIR": "/path/to/project" } } } }
```

Clients without hooks can read the brief as the MCP resource `cairn://brief`.

## Where the graph lives

`<project root>/.cairn/graph.db`, where the project root is the enclosing git repo of `$CAIRN_PROJECT_DIR`, `$CLAUDE_PROJECT_DIR` or the working directory. A `.cairn/.gitignore` keeps it out of version control; delete that file to share the graph with your team through git.

Set `CAIRN_DB=/some/path.db` for one global graph across projects.

## Tools

| Tool | Purpose |
|---|---|
| `recall(query, depth=1, limit=6, budget_tokens=1500)` | Id/alias lookup or free-text search. Returns matching entities with facts (`#id`, source, ⚠ stale), relations, and neighbors up to 2 hops, in one budgeted block. |
| `remember(entities[], observations[], relations[])` | Batched, idempotent upsert. Unknown references are auto-created. Re-saving a known fact re-confirms it. |
| `supersede(fact_id, new_text?)` or `supersede(relation)` | Retire a fact (kept as history) and optionally record its replacement. |
| `confirm(fact_ids[])` | Clear the stale flag after re-checking. |
| `forget(entity)` or `forget(fact_id)` | Hard delete, for things that were wrong or should never have been stored. |

### Example

```json
{
  "entities": [{"id": "svc:auth", "name": "Auth service", "type": "service", "summary": "Issues and refreshes session tokens"}],
  "observations": [{"entity": "svc:auth", "text": "Refresh tokens rotate on every use", "source": "src/auth/refresh.rs:40"}],
  "relations": [{"from": "svc:auth", "rel": "depends_on", "to": "db:users"}]
}
```

`recall("auth")` then returns:

```
### Auth service `svc:auth` · service
Issues and refreshes session tokens
- Refresh tokens rotate on every use (#1, src/auth/refresh.rs:40)
→ depends_on → db:users `db:users`

#### `db:users` · thing
```

## Staleness

On every `SessionStart`, cairn diffs git `HEAD` against the `HEAD` it saw last time. Facts and relations whose `source` points at a changed file, and that were recorded before that commit, are flagged ⚠ stale. They show up at the top of the brief and inline in recalls until the agent `confirm`s or `supersede`s them. Run it by hand with `cairn refresh`.

Sources are parsed from free text: `src/a.rs`, `./src/a.rs:42`, `src/a.rs#L10-20`, and absolute paths inside the repo all resolve to `src/a.rs`. URLs and prose are kept as citations but never go stale.

## Hooks

| Hook | Behavior |
|---|---|
| `SessionStart` | Refresh git staleness, inject the brief (`CAIRN_BRIEF_TOKENS`, default 2000). |
| `Stop` | Off by default. With `CAIRN_NUDGE=1`, after `CAIRN_NUDGE_MIN_TOOLS` (default 15) tool calls without a `remember`, asks the agent once to save durable findings. Costs an extra model turn when it fires. |

Hooks never fail a session: errors degrade to no output and exit 0.

## CLI

```
cairn serve | brief [--budget N] | recall <query> [--depth N] | stats | refresh | path | hook <session-start|stop>
```

## Design notes

- **Schema**: `nodes`, `aliases`, `edges`, `observations` with validity windows (`valid_to IS NULL` = current) and partial unique indexes, so dedup applies only to live rows. One FTS5 table indexes entities (rowid `2n`) and facts (rowid `2n+1`), which makes deletes O(log n).
- **Cycle-safe traversal**: the graph may contain cycles and self-loops; that is real data. `recall`'s breadth-first expansion is the only walk over edges, and it always terminates. A visited set means each entity is expanded once. Depth is capped at 2, with at most 24 neighbors per node and `limit × 4` nodes in total. Tested against cycles, self-loops and a 40-node clique.
- **Entity resolution**: ids are normalized (lowercase, whitespace to `-`). Names and aliases resolve to their entity, so `"Auth service"`, `"auth"` and `"svc:auth"` reach the same node.
- **No embeddings yet**: FTS5 with Porter stemming plus graph expansion covers agent-written text well, with zero model calls. `sqlite-vec` hybrid search is the natural next step if recall quality on paraphrased queries matters.

## Development

```bash
cargo test                                   # unit, store, git staleness, MCP-over-stdio tests
cargo run --release --example bench          # latency on a 20k-entity graph
claude plugin validate .
```

## License

MIT
