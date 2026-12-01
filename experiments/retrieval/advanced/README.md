# Advanced retrieval experiments

This directory tests the three remaining structural retrieval ideas without changing Cairn production code:

1. **Temporal/history routing** from query wording and candidate timestamps.
2. **Hierarchical/consolidation-derived keys** made from entity metadata, facts, and sources.
3. **Lexical late interaction** using per-query-token maximum similarity.

All three are **offline rerankers over Cairn's existing top 25 candidates**. They cannot improve R@25 or retrieve an entity the production candidate generator missed. The late-interaction experiment is a cheap lexical MaxSim proxy; it is **not ColBERT**, has no learned token vectors, and is not evidence that a real ColBERT model would produce the same result.

## Reproduce

Generate replay schema v2 with candidate contexts, then run:

```bash
python3 -m unittest experiments/retrieval/advanced/test_evaluate.py
python3 experiments/retrieval/advanced/evaluate.py \
  --input /tmp/cairn-rerank-300-v2.jsonl
```

`evaluate.py` writes `results.json` and `RESULTS.md`. It uses only the Python standard library. The checked-in result was produced from 153 free-text cases sampled in chronological order from 300 replayed recalls on December 1, 2026. Input SHA-256: `ad6256961c5054f2b26c49a39e509d99b97cb254c6423dfb1a2e11b0b13a199f`.

## Evaluation design

The cases are sorted by timestamp. Each outer fold trains on all earlier cases and tests on the next untouched chronological block:

| Fold | Training cases | Test cases |
|---:|---:|---:|
| 1 | 61 | 31 (2026-11-10 → 2026-11-17) |
| 2 | 92 | 30 (2026-11-17 → 2026-11-26) |
| 3 | 122 | 31 (2026-11-26 → 2026-12-01) |

Each method min-max normalizes the exported production score, then tunes only a small additive reranking-weight grid on the preceding training period. The temporal method also tunes a 7/30/90/365-day half-life. The acceptance rule is deliberately strict: every fold must improve `Success@1 + R@6 + MRR`, with no fold regression in Success@1, R@6, or MRR.

The gold labels are entities written before the next recall. They are a behavioral proxy, not human relevance judgments.

The exporter contained 97 candidates whose mutable entity metadata had an `updated_at` later than the replay query (and zero future-dated facts). The harness excludes name/type/summary and future timestamps for those candidates, while retaining their historical facts and stable entity IDs.

## Results

Full-dataset production baseline:

| Success@1 | Success@3 | Success@6 | R@1 | R@3 | R@6 | R@12 | R@25 | MRR |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 66.0% | 82.4% | 87.6% | 37.1% | 51.8% | 61.8% | 66.5% | 71.0% | 0.745 |

Pooled out-of-sample results across the three test blocks:

| Method | Verdict | Success@1 | Success@3 | Success@6 | R@1 | R@3 | R@6 | R@12 | R@25 | MRR |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | — | 68.5% | 82.6% | 84.8% | 43.2% | 54.1% | 63.0% | 69.2% | 71.9% | 0.752 |
| Temporal routing | **Reject** | 68.5% | 82.6% | 84.8% | 43.2% | 54.1% | 63.0% | 69.2% | 71.9% | 0.752 |
| Hierarchical keys | **Reject** | 70.7% | 81.5% | 84.8% | 44.5% | 54.1% | 64.4% | 69.2% | 71.9% | 0.763 |
| Lexical MaxSim proxy | **Reject** | 69.6% | 80.4% | 85.9% | 43.8% | 54.1% | 64.4% | 69.2% | 71.9% | 0.758 |

The pooled hierarchy result looks positive, but it failed the first chronological fold: MRR fell 0.002 and the composite fell 0.002. It improved the later two folds. That is drift, not a result safe enough to ship.

The lexical MaxSim proxy was flat on the first fold, improved the second, and failed the newest fold: MRR fell 0.003. It had four first-relevant-rank wins and three losses, while pooled Success@3 regressed.

Temporal routing had effectively no test signal. Only 4 of 153 queries had explicit temporal wording (3 current, 1 historical), and the selected weights caused no rank changes. This dataset cannot establish whether temporal routing works.

## Win/loss inspection

Hierarchical keys helped specific, lexical queries:

- `connectors-gateway e2e tests upstream MCP session reuse`: relevant PR moved rank 3 → 1.
- `connectors-gateway shared pool PR prod rollout`: a relevant PR moved 2 → 1.
- `connectors credentials sharing Guillaume`: a relevant project moved 2 → 1.

They also hurt looser or cross-topic queries:

- `Dylan RFC temporal worker migration`: relevant project moved 9 → 11.
- `sentry connector invalid client id OAuth`: relevant service moved 4 → 5.
- `connectors integrations gateway performance slim query serialize`: relevant project moved 1 → 2.

The MaxSim proxy showed the same tension. It improved four precise lexical queries, but moved the relevant entity down on three others, including `connectors integrations gateway performance slim query serialize` from rank 1 → 2.

See `results.json` for the chosen configuration, every fold's complete metrics, and the largest wins/losses.

## Verdict

**Reject all three for production.**

- Temporal routing needs a purpose-built temporal set; this replay contains almost no temporal intent.
- Hierarchical keys are the only promising direction, but the benefit does not hold across time folds.
- The lexical MaxSim proxy does not justify adding a late-interaction stage. A real ColBERT experiment would be materially different and would need a model dependency plus a better relevance set.

The next experiment should first add human-judged queries, especially temporal and identifier lookups. Re-running more weight combinations against the same next-write labels would be overfitting.
