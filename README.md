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
| `supersede(fact_id, new_text?)` | Retire a fact that changed, optionally with its replacement. |
| `confirm(fact_ids[])` | Clear the stale flag after re-checking. |
| `forget(entity \| fact_id)` | Delete something that was wrong. |
| `next()` | What needs attention (see [Agent jobs](#agent-jobs)). |

Two skills tell agents when to use these: `project-memory`, and `pr-tracking`, which records the pull requests they open or review. A hook also tracks PRs automatically from `gh pr …` commands and GitHub tools.

## The UI

```bash
cairn ui --open     # http://cairn.localhost:7878, from inside the project
```

The UI is a local, read-only page for memory. Only agents change the graph, through the MCP tools:

- **Today:** one card per *focus* (an entity of type `focus`), showing its `Status:`, `Next:` and `Blocked:` facts and the work filed under it.
- **Map:** the graph, filtered to your team, a project, or a search.
- **Latent:** entities placed by the meaning of their text (embeddings projected to 2D), so related work clusters even when it isn't linked.
- **Issues and pull requests:** tracked work, grouped by state.

It listens on 127.0.0.1 only. Its only buttons start, cancel or dismiss agent work. To fix a fact, ask an agent.

## Agent jobs

cairn lists what needs you: PRs with failing CI, conflicts, review comments or no activity for a week, work blocked on a quiet PR, and old "next:" notes. They show under *Needs attention* in the UI and in `cairn next`.

**Run agent** hands an item to your coding agent (`CAIRN_JOB_CMD`, by default `codex exec`), in your clone of the repository. Know what that means before you click:

- **The agent changes code and pushes.** For a PR, it commits in a worktree and pushes to the PR branch with `--force-with-lease`. It never merges, closes, approves or comments.
- **It runs with your agent's account, tokens and permissions.**
- **Nothing runs unless you start it.** The exception is the focus refresh, which runs on a timer only if you set `CAIRN_FOCUS_EVERY`. It can use a lot of tokens: one run on a large graph took about 1.7M.

Logs are in `<graph dir>/jobs/<n>.log`. Use *Copy prompt* to run an item yourself instead, and `cairn ui --no-jobs` to turn the runner off.

## Where memory lives

Each project has its own graph in `<git root>/.cairn/graph.db`. It's gitignored; delete `.cairn/.gitignore` to share it through git. When cairn can't tell which project it's in, it uses `~/.local/share/cairn/global.db`. Set `CAIRN_DB` to choose the file yourself.

cairn takes hourly snapshots when memory changed, in `~/.local/share/cairn/backups/`. To restore one, run `cairn backup restore latest`.

## Settings

Put settings in `~/.config/cairn/env`. This works with every host, including Codex, which doesn't pass your shell's environment to plugins. Real environment variables take priority.

| Setting | Default | |
|---|---|---|
| `CAIRN_EMBED` | `local` | `local` (Model2Vec, downloaded once), `http` (any OpenAI-compatible endpoint: set `CAIRN_EMBED_URL`, `CAIRN_EMBED_MODEL`, `CAIRN_EMBED_API_KEY`), `hash` or `off` |
| `CAIRN_DB` | per project | use one graph file for everything |
| `CAIRN_BRIEF` | `off` | at session start, inject `stale` facts only, or the `full` brief |
| `CAIRN_ME` | git user | your `person` entity, for the *My team* view |
| `CAIRN_JOB_CMD` | `codex exec --skip-git-repo-check --cd {cwd} -` | agent command for jobs |
| `CAIRN_REPOS` | `~/Dev:~/src:~/code` | where your repository clones live |
| `CAIRN_FOCUS_EVERY` | off | refresh focuses on a timer, e.g. `4h` |
| `CAIRN_BACKUP_DIR`, `CAIRN_BACKUP_GIT` | | backup folder, and a git repository for a readable JSONL history |

## Hosted (several devices, several people)

`cairn serve --http 0.0.0.0:8080` serves MCP over HTTP at `/mcp`, for agents that can't run a local binary (Claude on the web or phone, Gemini CLI on another machine). Each tenant gets its own SQLite file in `$CAIRN_DATA/tenants/<tenant>/graph.db`. `CAIRN_TOKENS_FILE` lists `tenant:token` lines, one token per device or app; a request's bearer token picks the tenant. Put TLS in front of it: the server sees memory in plaintext. See [deploy/README.md](deploy/README.md) for the Docker image, Kubernetes and Traefik manifests, and client setup.

## Security notes

Some settings send memory off your machine, by design:

- **`CAIRN_BACKUP_GIT` pushes.** Each backup commits the whole graph as JSONL and runs `git push` if the repository has a remote. Use a private remote, or none.
- **`CAIRN_EMBED=http` sends your text.** Every entity and fact goes to `CAIRN_EMBED_URL`, with `CAIRN_EMBED_API_KEY` as a bearer token. The default, `local`, sends nothing.
- **The UI trusts local processes.** It listens on 127.0.0.1 and rejects other `Host` headers. Its per-run token only stops web pages from starting or cancelling jobs: any program on your machine can read the read API, including job logs. That's the same access as reading `graph.db` directly.
- **Agent jobs run as you.** See [Agent jobs](#agent-jobs). Memory and GitHub text in their prompts is quoted (`> `) and marked as untrusted data, but anyone who can write to the graph can still try to steer a job. Read the prompt before you click **Run agent**.

## CLI

```
cairn recall [query] [--type T] [--related-to ID] [--since 7d] …
cairn ui [--open] [--no-jobs]
cairn serve --http ADDR
cairn next | run <key> | dismiss <key> | jobs [list | show <n> | cancel <n>]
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
