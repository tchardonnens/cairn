# Advanced retrieval experiment results

Dataset: `/tmp/cairn-rerank-300-v2.jsonl`; 153 chronological free-text recalls; replay schema v2.

These are **offline reranking simulations over the existing top 25**. They cannot recover a missing candidate. The late-interaction method is a lexical MaxSim proxy, not ColBERT and not a neural late-interaction model.

## Baseline

| Success@1 | Success@6 | R@1 | R@6 | R@25 | MRR |
|---:|---:|---:|---:|---:|---:|
| 66.0% | 87.6% | 37.1% | 61.8% | 71.0% | 0.745 |

## Expanding time-ordered holdouts

Parameters are selected on all earlier data, then evaluated on the next chronological block. A method is accepted only if every fold improves the composite (Success@1 + R@6 + MRR) without regressing Success@1, R@6, or MRR.

### Temporal: **REJECT**

| Fold | Train/Test | Chosen config | ΔSuccess@1 | ΔR@6 | ΔMRR | ΔComposite |
|---:|---:|---|---:|---:|---:|---:|
| 1 | 61/31 | `{"half_life_days": 7, "weight": 0.0}` | +0.0 pp | +0.0 pp | +0.000 | +0.000 |
| 2 | 92/30 | `{"half_life_days": 7, "weight": 0.0}` | +0.0 pp | +0.0 pp | +0.000 | +0.000 |
| 3 | 122/31 | `{"half_life_days": 7, "weight": 0.8}` | +0.0 pp | +0.0 pp | +0.000 | +0.000 |

Out-of-sample pooled: Success@1 68.5% → 68.5%; R@6 63.0% → 63.0%; MRR 0.752 → 0.752. First-relevant-rank wins/losses: 0/0.

### Hierarchy: **REJECT**

| Fold | Train/Test | Chosen config | ΔSuccess@1 | ΔR@6 | ΔMRR | ΔComposite |
|---:|---:|---|---:|---:|---:|---:|
| 1 | 61/31 | `{"weight": 0.2}` | +0.0 pp | +0.0 pp | -0.002 | -0.002 |
| 2 | 92/30 | `{"weight": 0.2}` | +0.0 pp | +2.6 pp | +0.000 | +0.026 |
| 3 | 122/31 | `{"weight": 0.8}` | +6.5 pp | +2.1 pp | +0.035 | +0.121 |

Out-of-sample pooled: Success@1 68.5% → 70.7%; R@6 63.0% → 64.4%; MRR 0.752 → 0.763. First-relevant-rank wins/losses: 3/4.

### Late Interaction Proxy: **REJECT**

| Fold | Train/Test | Chosen config | ΔSuccess@1 | ΔR@6 | ΔMRR | ΔComposite |
|---:|---:|---|---:|---:|---:|---:|
| 1 | 61/31 | `{"weight": 0.05}` | +0.0 pp | +0.0 pp | +0.000 | +0.000 |
| 2 | 92/30 | `{"weight": 0.4}` | +3.3 pp | +5.1 pp | +0.021 | +0.105 |
| 3 | 122/31 | `{"weight": 0.4}` | +0.0 pp | +0.0 pp | -0.003 | -0.003 |

Out-of-sample pooled: Success@1 68.5% → 69.6%; R@6 63.0% → 64.4%; MRR 0.752 → 0.758. First-relevant-rank wins/losses: 4/3.

## Interpretation

- `temporal` routes only explicit current/history language and scores candidate timestamps; neutral queries retain baseline order.
- `hierarchy` synthesizes a deterministic 24-token entity key from name, summary, facts, and sources, then uses the best entity/fact/key lexical match. It proxies consolidation-derived indexing but does not test candidate generation.
- `late_interaction_proxy` uses IDF-weighted per-query-token maximum lexical similarity (exact, crude stemming, prefix, character trigrams). It tests the MaxSim shape cheaply; it is not evidence that a real ColBERT model would behave the same.
- Gold labels are still subsequent writes, not human relevance judgments; small fold movements may be label noise.
