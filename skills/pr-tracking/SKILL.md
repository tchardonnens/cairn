---
name: pr-tracking
description: Keeps cairn's record of this project's pull requests complete. Use whenever you create, push to, review, edit, merge, close or reopen a pull request (gh pr, GitHub MCP tools, or the web), and when asked which PRs are open, in review or merged for a project or service.
---

# Tracking pull requests in project memory (cairn)

cairn keeps every pull request you work on as an entity in the knowledge graph, so any later session can answer "what's in flight on this project?" with one `recall` instead of a round of `gh` calls.

## What happens on its own

A hook records each PR you act on. It fires after any `gh pr …` command (create, edit, review, merge, close, reopen, ready, view, comment, checkout) and after GitHub MCP pull-request tools. For each PR it:

- creates or updates `pr:<owner>/<repo>#<number>` (type `pull_request`), named `#<number> <title>`, with the URL as an alias;
- records its state as one fact, `State: draft | open | in review | merged | closed`. *In review* means reviewers were requested or have reviewed, with `(approved)` or `(changes requested)` once they decide. A change supersedes the old fact, so earlier states remain as dated history;
- links it `part_of` the project: an existing `project`/`repo` entity named after the repository (or with `owner/repo` as an alias), otherwise a new `project:<repo>`;
- links it `touches` the entities its changed files describe: `file:<path>` entities and entities whose facts cite those files, services first;
- adds `Branch <head> into <base>` and `Opened by @<login>`, and `authored_by` when that person is already in the graph.

At session start, PRs still draft, open or in review are re-checked in the background, so merges and closes done on GitHub show up. State comes from `gh pr view` when the GitHub CLI is installed and signed in, otherwise from the action itself (`gh pr merge` means merged).

You don't need to save any of that yourself, and don't write `State:` facts by hand.

## What only you can add

Once per PR, usually right after creating it or when you understand it, add what the hook can't infer, in **one** `remember` call:

- **Services and components it changes** that weren't linked automatically (the hook only sees files that memory already knows about): `{"from": "pr:acme/shop#42", "rel": "touches", "to": "svc:checkout"}`.
- **Why it exists**, as one standalone fact: "Retries card declines once, because issuer soft-declines spike at midnight".
- **Decisions and work items** it implements or depends on: `implements` → `decision:…`, `fixes` → an issue entity, `depends_on` → another `pr:…`.

Reuse ids from a `recall` rather than inventing near-duplicates.

## When the hook didn't see it

The hook can't see a PR opened in the browser, by a teammate, or in a host without hooks. Record it in one step, and it then gets synced like the others:

```bash
"${CLAUDE_PLUGIN_ROOT}/scripts/cairn" pr record https://github.com/acme/shop/pull/42
"${CLAUDE_PLUGIN_ROOT}/scripts/cairn" pr record 42            # this repository
"${CLAUDE_PLUGIN_ROOT}/scripts/cairn" pr sync                 # re-check every open PR now
```

If `CLAUDE_PLUGIN_ROOT` isn't set, the launcher is `scripts/cairn` two directories above this file.

## Answering questions about PRs

| Question | Call |
|---|---|
| What's open on this project? | `recall` with `filter: {"type": "pull_request", "related_to": "project:shop"}` |
| What touched the checkout service? | `recall` with `filter: {"type": "pull_request", "related_to": "svc:checkout"}` |
| Everything about one PR | `recall("pr:acme/shop#42")`, or its URL, or `acme/shop#42` |
| Quick list by state | `cairn pr list` (open ones) or `cairn pr list --all` |

The summary of each PR entity starts with its state (`in review · Retry card declines`), so a plain recall shows states at a glance. Before acting on a remembered state for anything that matters, such as rebasing on it or telling someone it merged, confirm with `gh pr view`. Memory reflects the last check.
