---
name: project-memory
description: How to use cairn, this project's persistent knowledge graph. Use when starting work that earlier sessions may have covered, before exploring code or docs to rebuild context, and when you learn something durable worth keeping for future sessions.
---

# Working with project memory (cairn)

The session brief at the top of your context is a summary of what earlier sessions learned. Treat it as a warm cache: trust it for orientation, verify anything marked ⚠ before relying on it.

## Reading: one call, not ten

- Before exploring the codebase for something, `recall` it. One broad query beats several narrow ones: `recall("billing retries and webhooks")` returns matching entities, their facts, relations and neighbors in a single block.
- Use an exact id (`svc:auth`) for a direct lookup; free text for a topic search.
- Raise `depth` (max 2) for "how does X connect to everything", lower `budget_tokens` when you only need a pointer.
- An empty result means nothing is cached yet: explore normally, then save what you found.

## Writing: batch, cite, keep it durable

Save with **one** `remember` call per batch of findings, typically at the end of a task or when you finish investigating an area. Do not save after every step.

Save things a future session would otherwise have to rediscover:
- architecture and where things live ("auth tokens are minted in `src/auth/mint.rs`")
- decisions and their reasons, conventions, gotchas, non-obvious constraints
- how components relate (`depends_on`, `calls`, `owns`, `part_of`, `replaces`, `decided_by`)

Skip: transient task state, things obvious from a file name, anything you are unsure of.

Conventions:
- **Entity ids** are lowercase and namespaced: `svc:auth`, `mod:billing/retry`, `file:src/db.rs`, `concept:idempotency`, `decision:sqlite-over-neo4j`, `person:ina`, `convention:errors`. Reuse ids from the brief or a recall instead of inventing near-duplicates; names and aliases also resolve.
- **Facts** are short, standalone sentences that still make sense out of context.
- **Always pass `source`** for facts derived from code or docs: `src/auth/mint.rs`, `src/auth/mint.rs:42`, or a URL. When that file changes in a later commit, the fact is flagged ⚠ stale automatically.
- Give new entities a `type` and one-line `summary`. Use `pinned: true` sparingly, for the handful of things every session must see.

## Keeping it correct

- A fact changed? `supersede` it by `#id` with `new_text`. Don't add a contradicting fact next to it.
- A ⚠ stale fact you re-checked and found still true: `confirm` its id. Found false: `supersede` it.
- Saved something wrong or that should never have been stored: `forget` it.
