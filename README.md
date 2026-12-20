# cairn

> [!WARNING]
> **Disclaimer:** in practice, a memory graph like this one does not significantly help the model. Agents perform about as well without it, so treat cairn as an experiment rather than a proven improvement.

Persistent knowledge graph memory for AI agents.

Agents waste a dozen tool calls per session rebuilding context they already worked out last time. cairn stores that knowledge as a graph (entities, facts, relations) in a local SQLite file and serves it over MCP. One `recall` searches it by exact text, keywords and meaning, and returns the matches with their facts and neighbours in a single block, in a few milliseconds.

- **Local.** One Rust binary, one SQLite file per project. Nothing leaves your machine.
- **Pull, not push.** Nothing is added to the agent's context unless it asks.
- **Facts cite sources.** When a cited file changes in git, the fact is flagged ⚠ stale.
- **History, not overwrite.** `supersede` retires a fact and keeps it as history.

## Install

**Before you start:**

- **Rust.** The plugin compiles cairn on your machine. Install it with [rustup](https://rustup.rs) (`curl https://sh.rustup.rs -sSf | sh`) and make sure `cargo` is on your `PATH`.
- **Repository access.** The repository is private. Ask to be added, then check that `git clone git@github.com:tchardonnens/cairn.git` works.

**Claude Code:**

```bash
/plugin marketplace add tchardonnens/cairn
/plugin install cairn@cairn
```

**Codex:**

```bash
codex plugin marketplace add tchardonnens/cairn
codex plugin add cairn@cairn
```

The first session builds the binary in the background (a few minutes, logged to `build.log` in the plugin data directory). cairn's tools appear from the next session. Plugin updates rebuild the same way, and the old binary keeps working until the new one is ready.

To prebuild it, or for any other MCP client, run `cargo install --path .` and register the `cairn serve` command:

```json
{ "mcpServers": { "cairn": { "command": "cairn", "args": ["serve"], "env": { "CAIRN_PROJECT_DIR": "/path/to/project" } } } }
```

## What agents get

| Tool | Purpose |
|---|---|
| `recall(query?, mode?, filter?)` | Search by id, exact text, keywords (typos forgiven) and meaning. Filters: `type`, `namespace`, `source`, `related_to`, `since`, `stale`, `pinned`. |
| `remember(entities[], observations[], relations[])` | Batched, idempotent save. Facts can cite a file or URL. |
| `supersede(fact_id, new_text?)` | Retire a fact that changed, with its replacement; without `new_text` when it simply stopped being true. `items: [...]` changes several in one call. |
| `forget(entity \| fact_id)` | Delete something that was wrong. |
| `history(query?, around?, since?, all_projects?)` | Keyword search over raw past Codex and Claude Code transcripts, for detail no fact kept. `around: <#id>` reads the events around a hit. |

Two skills tell agents when to use these: `project-memory`, and `pr-tracking`, which records the pull requests they open or review. A hook also tracks PRs automatically from `gh pr …` commands and GitHub tools.

## Where memory lives

Each project has its own graph in `<git root>/.cairn/graph.db`. It's gitignored; delete `.cairn/.gitignore` to share it through git. When cairn can't tell which project it's in, it uses `~/.local/share/cairn/global.db`. Set `CAIRN_DB` to choose the file yourself.

cairn takes hourly snapshots when memory changed, in `~/.local/share/cairn/backups/`. To restore one, run `cairn backup restore latest`.

`history` indexes `~/.codex/sessions` and `~/.claude/projects` into one machine-wide `~/.local/share/cairn/history.db` (`CAIRN_HISTORY_DB` to move it). Each call reads only what was appended since the last one; the first call indexes everything (about 20 s and 300 MB for 2.6 GB of logs). Tool outputs are cut to 4,000 characters per event. Results rank user and agent messages above tool output and recent events above old ones, collapse identical texts, and, from MCP, cover the current repository including its other clones and worktrees.

## Settings

Put settings in `~/.config/cairn/env`. This works with every host, including Codex, which doesn't pass your shell's environment to plugins. Real environment variables take priority.

| Setting | Default | |
|---|---|---|
| `CAIRN_EMBED` | `local` | `local` (in-process model, downloaded once), `http` (any OpenAI-compatible endpoint: set `CAIRN_EMBED_URL`, `CAIRN_EMBED_MODEL`, `CAIRN_EMBED_API_KEY`), `hash` or `off` |
| `CAIRN_EMBED_MODEL` | `BAAI/bge-small-en-v1.5` | for `local`, a Hugging Face repo or a folder (for `http`, the model name). The default is a 133 MB download and takes about 6 ms per query on an Apple M1. `minishlab/potion-retrieval-32M` is under a millisecond but misses more paraphrased queries |
| `CAIRN_DECISION_URL` | | optional Jev-style endpoint; a base URL or `/v1/decisions` URL works. It may promote one of the existing top three results at `CAIRN_DECISION_MIN_CONFIDENCE` (default `0.5`); timeout/errors fall back locally after `CAIRN_DECISION_TIMEOUT_MS` (default `750`). |
| `CAIRN_DB` | per project | use one graph file for everything |
| `CAIRN_BRIEF` | `off` | at session start, inject `stale` facts only, or the `full` brief |
| `CAIRN_BACKUP_DIR`, `CAIRN_BACKUP_GIT` | | backup folder, and a git repository for a readable JSONL history |
| `CAIRN_MENUBAR` | `1` | macOS: `0` hides the menu bar icon (click it for sessions, graph size and growth, export to zip or JSON lines, back up now) |
| `CAIRN_DAEMON` | `1` | `0` runs each session's server in its own process instead of sharing one background daemon |

### Best search quality: Mistral embeddings

The default local model, `bge-small-en-v1.5`, works offline and finds most searches whose words differ from the stored text ("too many requests from one client" for a fact about HTTP 429). `mistral-embed` finds more of them still. To use it, add this to `~/.config/cairn/env`:

```bash
CAIRN_EMBED=http
CAIRN_EMBED_URL=https://api.mistral.ai/v1/embeddings
CAIRN_EMBED_MODEL=mistral-embed
CAIRN_EMBED_API_KEY=...   # from console.mistral.ai
```

The tradeoffs: every entity and fact is sent to Mistral (see [Security notes](#security-notes)), and each `recall` waits for one network round trip. Changing the model re-embeds the graph automatically.

## Security notes

Some settings send memory off your machine, by design:

- **`CAIRN_BACKUP_GIT` pushes.** Each backup commits the whole graph as JSONL and runs `git push` if the repository has a remote. Use a private remote, or none.
- **`CAIRN_EMBED=http` sends your text.** Every entity and fact goes to `CAIRN_EMBED_URL`, with `CAIRN_EMBED_API_KEY` as a bearer token. The default, `local`, sends nothing.
- **`CAIRN_DECISION_URL` sends each free-text query and the top three candidates.** Candidate context includes names, summaries and up to four facts, but not source URLs. Leave it unset for fully local recall.
- **`history.db` holds copies of your transcripts,** including tool outputs that may contain secrets. It stays local and is not backed up or exported.

## CLI

```
cairn recall [query] [--type T] [--related-to ID] [--since 7d] …
cairn history [query] [--around ID] [--since 7d] [--limit N]
cairn pr list [--all] | pr record <url>
cairn backup [list | restore latest] | export [--out FILE]
cairn reindex | stats | path | version
```

`cairn help` lists every command and setting. For search internals, latency numbers, embeddings, staleness, backups and design notes, see [docs/internals.md](docs/internals.md).

## Development

```bash
cargo test
cargo run --release --example bench
claude plugin validate .
```

## License

MIT
