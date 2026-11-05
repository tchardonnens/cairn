# cairn

Persistent knowledge graph memory for AI agents, built for minimal latency.

Agents waste a dozen tool calls per session rebuilding context they already worked out last time. cairn caches that knowledge as a graph (entities, facts, relations) in SQLite and serves it over MCP. The agent pulls what it needs with one `recall`: hybrid search over exact strings, keywords and meaning, narrowed by metadata, returning matches with their facts and graph neighborhood in a single block.

- **One Rust binary.** No async runtime and no server process to run. SQLite and the embedding model run in-process.
- **Hybrid retrieval.** Exact (ids, literal substrings), keyword (BM25, typo-tolerant) and semantic (embeddings) channels, fused by reciprocal rank. Metadata filters apply to all of them, or work alone.
- **Pull, not push.** Nothing is injected into context unless you opt in.
- **Facts carry provenance.** Each fact can cite a file or URL. When a cited file changes in git, the fact is flagged ⚠ stale instead of silently lying.
- **History, not overwrite.** `supersede` retires a fact and links its replacement.

## Latency

Release build, Linux container (`cargo run --release --example bench -- <entities> <facts_per_entity>`). Vectors are 512-dim int8, the size `potion-retrieval-32M` produces.

| `recall` p50 (p95) | 2k entities, 10k facts | 20k entities, 100k facts ¹ |
|---|---|---|
| hybrid (all channels) | 3.4 ms (3.9) | 7.0 ms (8.3) |
| hybrid, query with typos | 3.3 ms (4.1) | 6.6 ms (7.3) |
| keyword | 1.7 ms (2.1) | 5.0 ms (6.3) |
| semantic | 2.0 ms (2.1) | 2.3 ms (2.6) |
| exact substring | 1.9 ms (4.8) | 2.1 ms (6.3) |
| hybrid + metadata filter | 3.3 ms (4.0) | 11.1 ms (12.4) |
| metadata filter only | 0.4 ms (0.5) | 1.7 ms (1.8) |

| Other | |
|---|---|
| `remember`, small batch | ~100 µs |
| spawn → MCP `initialize` | 2.5 ms (the model loads in the background; queries never wait for it) |
| vector index load (once per server process) | 14 ms per 12k rows |

¹ Worst case on purpose: synthetic text from a 32-word vocabulary, so every term matches ~15% of entries. Real graphs have far more distinctive terms.

The semantic numbers above use a hash embedder as a stand-in, because the build sandbox couldn't download models. They cover the vector index search, which is the per-query cost that scales with graph size. Model2Vec encoding of the short query is a token lookup plus a mean, and adds little on top, but it wasn't measured here.

## Search

`recall` runs up to four channels and fuses them with weighted reciprocal-rank fusion (RRF). Each channel adds `weight / (10 + rank)` for the first position at which an entity appears. RRF needs no calibration between bm25, cosine and literal-match scores, which is why it's the standard way to combine heterogeneous retrievers.

| Channel | What it matches | How |
|---|---|---|
| **exact id** | `svc:auth`, an alias, or a name | primary-key and alias lookup. A bare id skips all other channels. |
| **exact substring** | literal strings: `RATE_LIMIT_MAX`, `src/auth.rs`, `"every use"` | FTS5 trigram index (case- and diacritic-insensitive; optional `case_sensitive`). In hybrid mode it runs on quoted parts and on identifier-like tokens (snake_case, dotted, paths, camelCase). |
| **keyword** | words, inflections (`rotating` ≈ `rotate`), typos | FTS5 BM25 with Porter stemming. AND first, OR fallback that drops terms too common to rank. Unknown words are corrected against the graph's own vocabulary; see below. |
| **semantic** | paraphrases: "login throttling" finds "rate limited" | embeddings in an in-memory int8 index. Exact scan up to 20k rows, then a sign-bit Hamming prefilter with int8 rescoring. Hits below a similarity floor (`CAIRN_MIN_SIM`, default 0.3) are dropped. |

`mode` restricts recall to one kind: `hybrid` (default), `exact`, `keyword` or `semantic`.

**Typo correction.** The vocabulary table tracks every word in the graph with its document frequency, updated on every write. Only words that appear nowhere in the graph get corrected:

- Short words (≤5 chars) are checked by generating every single-edit variant, which catches transpositions like `atuh → auth`.
- Longer words get trigram candidate retrieval plus edit-distance verification (≤1 edit up to 8 chars, ≤2 above), so `authentification → authentication`.
- The last word is never corrected if it's a prefix of a real word, since it's probably still being typed.

Corrections are reported in the result (`> corrected atuh → auth`). An exact-mode miss suggests spellings instead.

**Metadata filters** constrain every channel, and with no query they list what they select:

| Filter | Example | Selects |
|---|---|---|
| `type` | `"service"` or `["service", "database"]` | entities of these types |
| `namespace` | `"svc"` → `svc:*`; `"mod:billing/"` | entities whose id has the prefix |
| `source` | `"src/auth/"`, `"https://wiki…"` | facts citing a path or URL prefix (only those facts are shown) |
| `related_to` | `"svc:auth"` | that entity and its direct neighbors |
| `since` | `"12h"`, `"7d"`, `"2026-10-01"` | entities updated / facts recorded since |
| `stale` | `true` | facts flagged stale |
| `pinned` | `true` | pinned entities |

```json
{"query": "how are tokens refreshed", "filter": {"namespace": "svc", "since": "30d"}}
{"filter": {"source": "src/auth/"}}
{"query": "RATE_LIMIT_MAX", "mode": "exact", "case_sensitive": true}
```

## Embeddings

Set with `CAIRN_EMBED`:

| Provider | Setting | Notes |
|---|---|---|
| **local** (default) | `CAIRN_EMBED_MODEL` = Hugging Face repo or local folder, default `minishlab/potion-retrieval-32M` | [Model2Vec](https://github.com/MinishLab/model2vec) static embeddings, in-process. Downloaded once to the Hugging Face cache on first use. `minishlab/potion-base-8M` is smaller (256-dim). |
| **http** | `CAIRN_EMBED_URL`, `CAIRN_EMBED_MODEL`, `CAIRN_EMBED_API_KEY` | Any OpenAI-compatible `/v1/embeddings`: Mistral (`https://api.mistral.ai/v1/embeddings`, `mistral-embed`), OpenAI, Ollama. Better quality, but a network round trip on every query. |
| **hash** | | Feature-hashed words and trigrams. Lexical, not semantic; for tests and air-gapped use. |
| **off** | | No vectors. Exact, keyword and metadata search still work. |

Nothing waits for the model:

- The server loads it on a background thread. Until it's ready, hybrid search runs without the semantic channel, and semantic mode falls back to keyword search with a note.
- Writes queue rows for embedding. A background worker embeds them in batches, and the running server picks up new vectors incrementally.
- Facts are embedded with their entity's name ("Auth service: refresh tokens rotate on every use"), so a fact is understood in context.
- Changing the model re-embeds everything automatically. `cairn reindex` does it eagerly.

## See and edit the graph

```bash
cairn ui            # http://cairn.localhost:7878, from inside the project
cairn ui --open     # and open the browser
```

A local page that draws the graph as a map. Each entity is a badge sized by how connected it is, with an icon for its type and its title underneath. The layout reserves room for every title, so none overlap a neighbour, and fitting the view never shrinks titles below a readable size: a graph too dense for the screen stays readable and you pan to the rest. Types are free-form, so icons are matched by keyword: `db`, `postgres` and `datastore` all get the database icon, and `microservice` gets the service icon. The set covers services, databases, tables, endpoints, modules, packages, files, code, people, teams, decisions, conventions, concepts, queues, external providers, config, jobs, tests, warnings, docs, repos, secrets, security, metrics and UI; anything else gets a neutral icon. A lichen dot marks entities holding stale facts, and a pin marks pinned ones.

The page opens on **Today**: one card per *focus*, a thread of work you're driving now (an entity of type `focus`). Each card shows only the focus's `Status:`, `Next:` and `Blocked:` facts and the work linked to it with `part_of`. The Refresh button runs an agent job (`CAIRN_JOB_CMD`, see [Agent jobs](#agent-jobs)) that groups recent memories into focuses and checks their PRs, Linear issues and Slack threads read-only, then rewrites those facts. A run can use a lot of tokens (a large graph took about 1.7M), so it never runs on its own unless you set `CAIRN_FOCUS_EVERY` (e.g. `4h`); it then runs at most that often, and only when memory changed. All tracked tickets and PRs stay below, folded, in the order to do them. Data: `GET /api/focuses`, `GET /api/timeline[?project=]`.

- **Browse:** drag, zoom, click a stone to read it, double-click to explore its neighbourhood. The type legend doubles as a filter.
- **Pick a project:** when the graph has entities of type `project` (or `repo`, `repository`), a picker at the top of the sidebar narrows the map, *Recently changed* and *Worth checking* to one of them. The map then shows only the project and the entities directly linked to it, in either direction (`part_of`, `owns`, `touches`, …), and the relations among them; nothing further away, and search results outside the project aren't pulled in. An entity linked to several projects, like a person on two teams, appears in each. *Not in a project* shows what no project is linked to. The choice is remembered.
- **My team (default view):** cairn finds you as a `person` entity matching `$CAIRN_ME`, else your git `user.name` or `user.email`. *My team* shows you, the teams you're linked to (type `team`, e.g. `member_of`), the projects you or your teams are linked to, and everything directly linked to those teams and projects. It is the first view until you pick another one.
- **Pull requests:** tracked PRs, grouped by state (in review, open, draft, merged, closed), for the selected project or for everything.
- **Search:** one box, running the same hybrid search agents use. Each result, and each fact that matched, is labelled with how it was found: by name or id, as exact text, by shared words (typos forgiven), or by similar meaning. Matches stay lit on the map.
- **Fix memory:** edit, delete or confirm facts (edits keep the earlier wording as history), add facts with sources, connect or disconnect entities, rename, pin, or forget. Every edit goes through the same code path as the agents' tools.
- **Watch it live:** changes agents make in other sessions appear within two seconds.

It is one page embedded in the binary, with no build step and no network access. The server listens on 127.0.0.1 only and refuses requests addressed to any other host, which blocks DNS rebinding. Writes need a per-run token that only the page itself can read, so other websites can't change your memory. A strict Content-Security-Policy applies, and agent-written text is always rendered as text.

From the plugins, the launcher works too: `<plugin dir>/scripts/cairn ui`.



cairn never pushes context unless asked. The agent learns that memory exists from the server's short MCP instructions, and pulls with `recall`. `CAIRN_BRIEF` controls the `SessionStart` hook:

| `CAIRN_BRIEF` | Injected at session start |
|---|---|
| `off` (default) | nothing |
| `stale` | only when remembered facts went stale since last session (a few lines), because that's when silence would mislead |
| `full` | the token-budgeted brief (`CAIRN_BRIEF_TOKENS`, default 2000) |

The brief is also available on demand as the MCP resource `cairn://brief`.

## Install

**Before you start:**

- **Rust.** The plugin compiles cairn on your machine. Install the toolchain with [rustup](https://rustup.rs) (`curl https://sh.rustup.rs -sSf | sh`) and make sure `cargo` is on your `PATH`.
- **Access to the repository.** It is private: ask to be added, and check that `git clone git@github.com:tchardonnens/cairn.git` works.
- **First session.** The first session starts the build in the background (a few minutes; log in the plugin data directory, `build.log`) and says so. cairn's tools appear in the session after that. Plugin updates rebuild the same way: the old binary keeps working until the new one is ready.

### Claude Code

```bash
/plugin marketplace add tchardonnens/cairn
/plugin install cairn@cairn
```

### Codex

```bash
codex plugin marketplace add tchardonnens/cairn
codex plugin add cairn@cairn
```

Both hosts share the skill, the hooks and the launcher. Claude Code reads `.claude-plugin/`; Codex reads the portable `plugin.json` and `mcp.json` at the root, and `.agents/plugins/marketplace.json`. The first session builds the binary in the background with `cargo` into the plugin's data directory, and each plugin update whose version differs from the installed binary rebuilds it once. To skip that, prebuild it with `cargo install --path .` (a binary on your `PATH` is still replaced by a plugin-local build when its version is behind).

### Any other MCP client

```bash
cargo install --path .
```

```json
{ "mcpServers": { "cairn": { "command": "cairn", "args": ["serve"], "env": { "CAIRN_PROJECT_DIR": "/path/to/project" } } } }
```

## Where the graph lives

`<project root>/.cairn/graph.db`, where the project root is the git root of the first of:

1. the workspace the MCP client reports (`roots/list`), `$CAIRN_PROJECT_DIR`, or `$CLAUDE_PROJECT_DIR`;
2. the server's working directory, unless it is inside an installed plugin;
3. the working directory of the host process. Codex starts plugin servers inside the plugin directory, with no project variable and no roots, but the `codex` process itself runs in your project.

Memory is never stored inside an installed plugin, where the next update would wipe it. When no project can be identified (for example a host app whose process isn't in your project), cairn uses one global graph at `~/.local/share/cairn/global.db`. Set `CAIRN_DB` to choose a file explicitly.

A `.cairn/.gitignore` keeps the graph out of version control; delete it to share the graph through git.

### Settings under Codex

Codex passes plugin servers only a fixed set of environment variables, so `CAIRN_*` variables from your shell don't reach the server. Put settings in `~/.config/cairn/env` instead, which works for every host:

```bash
# ~/.config/cairn/env  (only CAIRN_*, HF_* and proxy variables are read; real env vars win)
CAIRN_EMBED=http
CAIRN_EMBED_URL=https://api.mistral.ai/v1/embeddings
CAIRN_EMBED_MODEL=mistral-embed
CAIRN_EMBED_API_KEY=...
```

## Tools

| Tool | Purpose |
|---|---|
| `recall(query?, mode?, filter?, case_sensitive?, depth=1, limit=6, budget_tokens=1500)` | Hybrid search as above. Returns matching entities with facts (`#id`, source, ⚠ stale), relations and neighbors up to 2 hops, in one budgeted block. |
| `remember(entities[], observations[], relations[])` | Batched, idempotent upsert. Unknown references are auto-created. Re-saving a known fact re-confirms it. |
| `supersede(fact_id, new_text?)` or `supersede(relation)` | Retire a fact (kept as history) and optionally record its replacement. |
| `confirm(fact_ids[])` | Clear the stale flag after re-checking. |
| `forget(entity)` or `forget(fact_id)` | Hard delete, for things that were wrong or should never have been stored. |

## Staleness

When the server starts (and at `SessionStart`), cairn diffs git `HEAD` against the `HEAD` it saw last time. Facts and relations whose `source` points at a changed file, and that were recorded at or before that commit, are flagged ⚠ stale. They stay flagged in recalls until the agent `confirm`s or `supersede`s them. `filter: {"stale": true}` lists them all. Sources like `./src/a.rs:42`, `src/a.rs#L10-20` and absolute paths inside the repo all resolve to `src/a.rs`; URLs and prose never go stale.

## Pull requests

cairn keeps track of the pull requests agents work on, per project. A `PostToolUse` hook (Claude Code and Codex) watches for `gh pr …` commands and GitHub MCP pull-request tools. Each PR touched becomes a `pull_request` entity, `pr:<owner>/<repo>#<n>`, holding:

- **State:** `draft`, `open`, `in review` (reviewers requested or reviewing, with *approved* or *changes requested* once decided), `merged` or `closed`. It is one fact that a change supersedes, so the history of transitions is kept with dates.
- **Project:** a `part_of` link to the project entity named after the repository (an existing `project`/`repo` entity, matched by name or `owner/repo` alias), created if missing.
- **What it changes:** `touches` links to the entities its changed files describe (`file:` entities, and entities with facts citing those files, services first; at most 15).
- **Who and where:** branch, author, and `authored_by` when the person is known.

State comes from `gh pr view` when the GitHub CLI is installed and signed in, and is otherwise inferred from the action. The hook runs asynchronously, so it adds no latency to the agent's turn, and exits immediately for any other command. At session start, PRs still in flight are re-checked in a detached background process (at most every 10 minutes), which catches merges and closes made on GitHub.

The `pr-tracking` skill tells agents what the hook can't infer (services the change affects, why it exists, decisions it implements) and how to answer "what's open on this project?": `recall` with `filter: {"type": "pull_request", "related_to": "project:shop"}`. In the UI, the sidebar lists tracked pull requests grouped by state, scoped to the selected project. From a terminal:

```bash
cairn pr list [--all]          # in flight, or everything, with states
cairn pr record <url|number>   # track a PR the hook didn't see (opened in the browser, by a teammate)
cairn pr sync                  # re-check every open PR now
```

## Agent jobs

cairn turns what it knows into a short list of things that need you: PRs with failing CI, conflicts, review comments or no activity for a week, work blocked on a quiet PR, and old "next:" notes. They show under *Needs attention* in the UI, through the MCP tool `next`, and with `cairn next`.

Some items can be handed to an agent: **Run agent** in the UI (or `cairn run <key>`) queues a job that `cairn ui` (or `cairn jobs work`) runs with `CAIRN_JOB_CMD`, by default `codex exec --skip-git-repo-check --cd {cwd} -`, in your clone of the repository (found under `CAIRN_REPOS`, default `~/Dev:~/src:~/code`). Know what that means before you click:

- **The agent changes your code and pushes.** For a PR item it works in a worktree on the PR branch, commits, and pushes to that branch with `--force-with-lease`. It never merges, closes, approves or comments. Merge, stale and waiting items can't be run, only copied as a prompt.
- **It uses your agent's account and tokens**, with the permissions your agent CLI has.
- **Nothing runs unless you start it**, except the focus refresh when you set `CAIRN_FOCUS_EVERY`. `cairn ui --no-jobs` turns the runner off.

Each finished job leaves a dated fact on the entity, and its log in `<graph dir>/jobs/<n>.log`. `cairn jobs`, `cairn jobs show <n>` and `cairn jobs cancel <n>` manage them; *Copy prompt* gives you the prompt to run yourself instead.

| Setting | Default | |
|---|---|---|
| `CAIRN_JOB_CMD` | `codex exec --skip-git-repo-check --cd {cwd} -` | the agent command; `{cwd}` is the job's directory, the prompt comes on stdin |
| `CAIRN_JOBS_MAX` | 1 | jobs running at once |
| `CAIRN_REPOS` | `~/Dev:~/src:~/code` | where your repository clones live |
| `CAIRN_FOCUS_EVERY` | off | refresh focuses on their own, e.g. `4h` |

## Backups

Graphs back themselves up. While an agent session or `cairn ui` is running, cairn checks every five minutes. Once an hour has passed since the last snapshot, it takes a new one, but only if memory actually changed. No daemon is needed: every write goes through a cairn process, so nothing can change while none is running.

- **Consistent copies.** Snapshots use SQLite's `VACUUM INTO`, which is safe while agents are writing, includes the write-ahead log and compacts the file. Copying a live WAL database with `cp` is not safe.
- **Exact change detection.** Triggers bump a write counter whenever an entity, alias, fact or relation changes, from whichever process. Recalls and background embedding don't count, so an idle hour costs nothing.
- **Retention.** The newest 24 snapshots are kept, plus the newest of each of the last 7 days and of each of the last 4 weeks. They live in `~/.local/share/cairn/backups/<project>-<id>/`, as plain SQLite files you can open directly.
- **Restore.** `cairn backup restore latest` (or a file) copies a snapshot into the live graph in place, after saving the current state as one more snapshot, so a restore can be undone. Restart running sessions afterwards so they reload it.

For history you can read, diff and push off the machine, point `CAIRN_BACKUP_GIT` at a folder. Each backup then writes the graph as JSON lines (`<project>-<id>.jsonl`: entities, facts and relations by id, superseded rows included, embeddings and access counts left out) and commits it when it changed. The repository is created if needed, and pushed when it has a remote, for example a private GitHub repository. `git log -p` then shows exactly what agents learned, and when.

```bash
cairn backup                     # snapshot now
cairn backup list                # newest first
cairn backup restore latest      # or a path from the list
cairn export --out graph.jsonl   # the JSONL export on its own
```

| Setting | Default | |
|---|---|---|
| `CAIRN_BACKUP` | on | `off` disables automatic backups (the commands still work) |
| `CAIRN_BACKUP_DIR` | `~/.local/share/cairn/backups` | point it at a synced folder (iCloud, Dropbox, a NAS) for off-machine copies |
| `CAIRN_BACKUP_EVERY` | `1h` | minimum time between automatic snapshots: `30m`, `6h`, `1d` |
| `CAIRN_BACKUP_GIT` | unset | git repository for the JSONL history |

Under Codex, put these in `~/.config/cairn/env` (see [Settings under Codex](#settings-under-codex)).

## Design notes

- **One rowid space.** Every searchable row is an entity description (`2 × nodes.rowid`) or a fact (`2 × observations.id + 1`). A single function, `index::index_row`, sets or clears a row's text and updates the keyword index, the trigram index, the vocabulary and the embedding queue together, so they can't drift. Deletes are O(log n) everywhere.
- **Bounded costs.** BM25 ranking is capped when a query matches more than 2,000 rows, scoring the newest instead. Selective entity filters precompute their fact set, so candidates are admitted with hash lookups. Query-less filter listings are one indexed, LIMITed query.
- **Cycle-safe traversal.** Cycles and self-loops are valid data. The neighborhood walk visits each entity once, with depth ≤ 2, ≤ 24 neighbors per entity, and `limit × 4` entities total.
- **Concurrent writers.** The server and its embedding worker write through separate connections. Every write transaction takes the lock up front (`BEGIN IMMEDIATE`), so contention waits on the busy timeout instead of failing. Opening a fresh database from two processes at once is race-safe, and covered by a stress test.
- **Schema migrations.** Databases from earlier versions are upgraded in place; existing text is backfilled into the new indexes and queued for embedding.

## CLI

```
cairn serve
cairn recall [query] [--mode M] [--type T] [--namespace NS] [--source P] [--related-to ID] [--since 7d] [--case-sensitive]
cairn ui [--port N] [--open]
cairn backup [list | restore <FILE|latest>] | export [--out FILE]
cairn pr list [--all] | pr record <url|number|branch> [-R owner/repo] | pr sync
cairn next | run <key> | dismiss <key> | jobs [list | show <n> | cancel <n> | work]
cairn reindex | brief [--budget N] | stats | refresh | path | hook <session-start|stop|post-tool-use>
```

## Development

```bash
cargo test                                   # unit, store, search (incl. a synthetic Model2Vec model and a concurrency stress test), git, MCP over stdio, UI over HTTP
cargo run --release --example bench          # latency, 20k entities / 100k facts
claude plugin validate .
codex plugin marketplace add . && codex plugin add cairn@cairn   # local install into Codex
```

## License

MIT
