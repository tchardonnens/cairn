# Guarded top-three calibration

The unguarded frozen fusion improved replay and independent-judge metrics but failed the existing behavior `throttling nightly`: a stray keyword result displaced the stronger semantic result.

Production therefore adds a semantic-rank guard: if the proposed winner ranks worse in semantic-only retrieval than the baseline winner, keep the baseline winner. Only the existing top three are reordered.

## Quality

Full 153-query historical replay:

| Metric | Baseline | Guarded calibration | Change |
|---|---:|---:|---:|
| Success@1 | 66.0% | 67.3% | +1.3 pp |
| Success@3 | 82.4% | 82.4% | unchanged |
| Success@6 | 87.6% | 87.6% | unchanged |
| Entity R@1 | 37.1% | 37.9% | +0.7 pp |
| Entity R@6 | 61.8% | 61.8% | unchanged |
| Entity R@25 | 71.0% | 71.0% | unchanged |
| MRR | 0.745 | 0.756 | +0.011 |

On untouched future folds, Success@1 improved by 3.2 and 6.7 points and MRR by 0.027 and 0.039. On the independent 60-query medium-model judge, top-one relevance improved 8.07 → 8.37, judge-success@1 80.0% → 83.3%, and nDCG@3 0.919 → 0.930, with three pairwise wins and no losses.

## Latency

Five alternating release-benchmark runs on the same machine:

| Hybrid depth=0 | Baseline | Guarded calibration | Change |
|---|---:|---:|---:|
| p50 median | 6.45 ms | 7.45 ms | +1.00 ms (+15.5%) |
| p95 median | 7.57 ms | 8.50 ms | +0.93 ms (+12.3%) |
| p50 range | 6.37–6.61 ms | 7.37–7.70 ms | |
| p95 range | 7.56–7.92 ms | 8.37–9.01 ms | |

The extra work is entity mapping and batched recency lookup for the already-fetched keyword and semantic candidate lists, plus three fact-count lookups. No extra FTS or vector search is run.
