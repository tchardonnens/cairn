# cairn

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
| `supersede(fact_id, new_text?)` | Retire a fact that changed, with its replacement; without `new_text` when it simply stopped being true. |
| `forget(entity \| fact_id)` | Delete something that was wrong. |
| `next()` | What needs attention (see [Agent jobs](#agent-jobs)). |

Two skills tell agents when to use these: `project-memory`, and `pr-tracking`, which records the pull requests they open or review. A hook also tracks PRs automatically from `gh pr …` commands and GitHub tools.

## Agent jobs

cairn lists what needs you: PRs with failing CI, conflicts, review comments or no activity for a week, work blocked on a quiet PR, and old "next:" notes. `cairn next` lists them, and agents get the same list from the `next()` tool.

`cairn run <key>` queues an item for your coding agent (`CAIRN_JOB_CMD`, by default `codex exec`), and `cairn jobs work` runs the queue in your clone of the repository. Know what that means before you run it:

- **The agent changes code and pushes.** For a PR, it commits in a worktree and pushes to the PR branch with `--force-with-lease`. It never merges, closes, approves or comments.
- **It runs with your agent's account, tokens and permissions.**
- **Nothing runs unless you start it.**

Logs are in `<graph dir>/jobs/<n>.log`; `cairn jobs show <n>` prints a job's prompt and log.

## Where memory lives

Each project has its own graph in `<git root>/.cairn/graph.db`. It's gitignored; delete `.cairn/.gitignore` to share it through git. When cairn can't tell which project it's in, it uses `~/.local/share/cairn/global.db`. Set `CAIRN_DB` to choose the file yourself.

cairn takes hourly snapshots when memory changed, in `~/.local/share/cairn/backups/`. To restore one, run `cairn backup restore latest`.

## Settings

Put settings in `~/.config/cairn/env`. This works with every host, including Codex, which doesn't pass your shell's environment to plugins. Real environment variables take priority.

| Setting | Default | |
|---|---|---|
| `CAIRN_EMBED` | `local` | `local` (in-process model, downloaded once), `http` (any OpenAI-compatible endpoint: set `CAIRN_EMBED_URL`, `CAIRN_EMBED_MODEL`, `CAIRN_EMBED_API_KEY`), `hash` or `off` |
| `CAIRN_EMBED_MODEL` | `BAAI/bge-small-en-v1.5` | for `local`, a Hugging Face repo or a folder (for `http`, the model name). The default is a 133 MB download and takes about 6 ms per query on an Apple M1. `minishlab/potion-retrieval-32M` is under a millisecond but misses more paraphrased queries |
| `CAIRN_DB` | per project | use one graph file for everything |
| `CAIRN_BRIEF` | `off` | at session start, inject `stale` facts only, or the `full` brief |
| `CAIRN_JOB_CMD` | `codex exec --skip-git-repo-check --cd {cwd} -` | agent command for jobs |
| `CAIRN_REPOS` | `~/Dev:~/src:~/code` | where your repository clones live |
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
- **Agent jobs run as you.** See [Agent jobs](#agent-jobs). Memory and GitHub text in their prompts is quoted (`> `) and marked as untrusted data, but anyone who can write to the graph can still try to steer a job. Read the prompt (`cairn jobs show <n>`) before you run `cairn jobs work`.

## CLI

```
cairn recall [query] [--type T] [--related-to ID] [--since 7d] …
cairn next | run <key> | dismiss <key> | jobs [list | show <n> | cancel <n> | work]
cairn pr list [--all] | pr record <url> | pr sync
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
