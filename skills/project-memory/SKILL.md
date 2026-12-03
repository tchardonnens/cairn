---
name: project-memory
description: How to use cairn, this project's persistent knowledge graph. Use when starting work that earlier sessions may have covered, before exploring code or docs to rebuild context, and when you learn something durable worth keeping for future sessions.
---

# Working with project memory (cairn)

Memory is pulled, not pushed: nothing from it is in your context until you `recall`. Treat results as a warm cache: trust them for orientation, verify anything marked ⚠ stale before relying on it.

## Reading: one call, not ten

Before exploring the codebase for something, `recall` it. One broad query beats several narrow ones: `recall("billing retries and webhooks")` returns matching entities, their facts, relations and neighbors in a single block.

The default `hybrid` mode is right almost always: it fuses exact, keyword and meaning-based matches, and tolerates typos. Reach for something else only when the question calls for it:

| You want | Call |
|---|---|
| A known entity | `recall("svc:auth")`: id, alias or name; a direct lookup |
| A literal string (constant, error message, path fragment) | `mode: "exact"`, or put it in "quotes" inside a hybrid query |
| Concepts phrased differently from how they were saved | the default already includes meaning; `mode: "semantic"` to force it |
| Everything about one area | `filter: {"source": "src/auth/"}`, `{"namespace": "svc"}`, `{"related_to": "svc:auth"}` |
| What changed recently, or what's stale | `filter: {"since": "7d"}`, `filter: {"stale": true}` (no query needed) |

- Raise `depth` (max 2) for "how does X connect to everything", lower `budget_tokens` when you only need a pointer.
- A `> corrected …` or `> semantic …` line at the top explains how the query was interpreted.
- An empty result means nothing is cached yet: explore normally, then save what you found.
- Facts are a cache over past sessions. When `recall` misses a detail (the exact command, error, or why a choice was made), search the raw transcripts with `history("keywords")`, then `history(around: <#id>)` to read the context. Save what you find with `remember`.

## Writing: batch, cite, keep it durable

Save with **one** `remember` call per batch of findings, typically at the end of a task or when you finish investigating an area. Do not save after every step.

Save things a future session would otherwise have to rediscover:
- architecture and where things live ("auth tokens are minted in `src/auth/mint.rs`")
- decisions and their reasons, conventions, gotchas, non-obvious constraints
- how components relate (`depends_on`, `calls`, `owns`, `part_of`, `replaces`, `decided_by`)

Skip: transient task state, things obvious from a file name, anything you are unsure of.

Conventions:
- **Entity ids** are lowercase and namespaced: `svc:auth`, `mod:billing/retry`, `file:src/db.rs`, `concept:idempotency`, `decision:sqlite-over-neo4j`, `person:ina`, `convention:errors`. Reuse ids from a recall instead of inventing near-duplicates; names and aliases also resolve.
- **Facts** are short, standalone sentences that still make sense out of context. Don't start them with today's date: recall shows the day each fact was recorded.
- **New entities** referenced from a fact or relation need a namespaced id (`incident:…`, `task:…`); the prefix sets the type. Pull requests are `pr:<owner>/<repo>#<n>`; any other spelling (URL, `repo#n`) maps to it.
- **Always pass `source`** for facts derived from code or docs: `src/auth/mint.rs`, `src/auth/mint.rs:42`, or a URL. When that file changes in a later commit, the fact is flagged ⚠ stale automatically.
- Give new entities a `type` and one-line `summary`. Use `pinned: true` sparingly, for the handful of things that should always rank first.

## Focuses

A focus (`focus:<slug>`, type `focus`) is one thread of work the user is driving now. When your work belongs to one, link its task, PR or issue with `part_of` -> the focus, and if its state changed, `supersede` the focus's `Status:`, `Next:` or `Blocked: <what> (<owner>)` facts, all in one call with `items`. Keep one `Status:` and one `Next:` per focus. Details go on the work entities, not on the focus. `recall` with `filter: {"type": "focus"}` lists them.

## Keeping it correct

- A fact changed? `supersede` it by `#id` with `new_text`. Don't add a contradicting fact next to it.
- A fact that stopped being true without a replacement (a resolved blocker, a done step): `supersede` it without `new_text`.
- A ⚠ stale fact you re-checked and found still true: re-save it with `remember` (same text) to clear the flag. Found false: `supersede` it.
- Saved something wrong or that should never have been stored: `forget` it.
