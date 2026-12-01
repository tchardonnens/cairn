# Conditional top-three promotion

The LLM may select only from the baseline top three. The selected candidate moves to rank one; every other result keeps its relative order. Assertions verify the top-three and top-six sets are unchanged.

The structured output has relevance scores, not an explicit confidence field. Fixed score and score-margin gates below are confidence proxies; thresholds were declared before reading these results.

## All 60 time-stratified queries

| Variant | Promotions | Success@1 | Success@3 | Success@6 | R@1 | R@3 | R@6 | R@25 | MRR |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 0 | 70.0% | 85.0% | 91.7% | 35.0% | 48.3% | 59.2% | 69.2% | 0.781 |
| Rerank: no gate | 9 | 78.3% | 85.0% | 91.7% | 39.2% | 48.3% | 59.2% | 69.2% | 0.823 |
| Rerank: winner score ≥80 | 9 | 78.3% | 85.0% | 91.7% | 39.2% | 48.3% | 59.2% | 69.2% | 0.823 |
| Rerank: winner margin ≥10 | 2 | 70.0% | 85.0% | 91.7% | 35.0% | 48.3% | 59.2% | 69.2% | 0.781 |
| Rerank: score ≥80 and margin ≥10 | 2 | 70.0% | 85.0% | 91.7% | 35.0% | 48.3% | 59.2% | 69.2% | 0.781 |
| Expansion: no gate | 9 | 78.3% | 85.0% | 91.7% | 39.2% | 48.3% | 59.2% | 69.2% | 0.823 |
| Expansion: winner score ≥80 | 9 | 78.3% | 85.0% | 91.7% | 39.2% | 48.3% | 59.2% | 69.2% | 0.823 |
| Expansion: winner margin ≥10 | 5 | 71.7% | 85.0% | 91.7% | 35.8% | 48.3% | 59.2% | 69.2% | 0.787 |
| Expansion: score ≥80 and margin ≥10 | 5 | 71.7% | 85.0% | 91.7% | 35.8% | 48.3% | 59.2% | 69.2% | 0.787 |

## Eight clean, non-noisy changed cases from the manual audit

| Variant | Promotions | Success@1 | Success@3 | Success@6 | R@1 | R@3 | R@6 | R@25 | MRR |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 0 | 12.5% | 87.5% | 100.0% | 7.7% | 69.2% | 92.3% | 100.0% | 0.510 |
| Rerank: no gate | 7 | 75.0% | 87.5% | 100.0% | 46.2% | 69.2% | 92.3% | 100.0% | 0.844 |
| Rerank: winner score ≥80 | 7 | 75.0% | 87.5% | 100.0% | 46.2% | 69.2% | 92.3% | 100.0% | 0.844 |
| Rerank: winner margin ≥10 | 2 | 12.5% | 87.5% | 100.0% | 7.7% | 69.2% | 92.3% | 100.0% | 0.510 |
| Rerank: score ≥80 and margin ≥10 | 2 | 12.5% | 87.5% | 100.0% | 7.7% | 69.2% | 92.3% | 100.0% | 0.510 |
| Expansion: no gate | 7 | 75.0% | 87.5% | 100.0% | 46.2% | 69.2% | 92.3% | 100.0% | 0.844 |
| Expansion: winner score ≥80 | 7 | 75.0% | 87.5% | 100.0% | 46.2% | 69.2% | 92.3% | 100.0% | 0.844 |
| Expansion: winner margin ≥10 | 3 | 25.0% | 87.5% | 100.0% | 15.4% | 69.2% | 92.3% | 100.0% | 0.573 |
| Expansion: score ≥80 and margin ≥10 | 3 | 25.0% | 87.5% | 100.0% | 15.4% | 69.2% | 92.3% | 100.0% | 0.573 |

## Paired Success@1 changes on all 60

| Variant | Wins | Losses |
|---|---:|---:|
| Rerank: no gate | 6 | 1 |
| Rerank: winner score ≥80 | 6 | 1 |
| Rerank: winner margin ≥10 | 1 | 1 |
| Rerank: score ≥80 and margin ≥10 | 1 | 1 |
| Expansion: no gate | 6 | 1 |
| Expansion: winner score ≥80 | 6 | 1 |
| Expansion: winner margin ≥10 | 2 | 1 |
| Expansion: score ≥80 and margin ≥10 | 2 | 1 |

Success@3/6 and R@3/6/25 are invariant by construction because their result sets do not change. MRR can change when the promoted candidate changes the first relevant rank.

On the clean audited subset, ungated reranking had 6 paired Success@1 wins and 1 loss. This subset is intentionally post-selected from changed cases, so it diagnoses label noise rather than estimating generalization.

The score ≥80 gate is identical to no gate because every proposed promotion scored at least 80. The ≥10 margin gate removes nearly all gain. These are relevance-score proxies, not calibrated confidence estimates.

Ungated top-three promotion keeps the full-reranker Success@1 gain while restoring all top-three/top-six metrics and slightly improving MRR (0.823 vs 0.819 for full reranking). Rerank and expansion scores choose the same top-three winner on this sample.
