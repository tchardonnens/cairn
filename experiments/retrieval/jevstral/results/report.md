# JevStral retrieval result

Dataset: the same deterministic 60-query, time-stratified subset used by the Mistral Small and independent Medium judge experiments.

| Ranking | Success@1 | Entity R@1 | MRR | Medium-judge top1 | Judge-success@1 | nDCG@3 |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 70.0% | 35.0% | 0.781 | 8.07 | 80.0% | 0.919 |
| JevStral choice | 73.3% | 36.7% | 0.801 | 8.98 | 90.0% | 0.945 |
| JevStral `noul` ranking | 75.0% | 37.5% | 0.809 | 9.03 | 90.0% | 0.951 |

Choice ranking changed 16 top results: six weak-label wins, four losses; the independent judge counted ten wins and two losses. A confidence threshold of 0.5 reduced this to 12 promotions and one judge loss while improving weak-label Success@1 to 75.0%, R@1 to 37.5%, and MRR to 0.806.

The `noul` variant is rejected because the production invariant `throttling nightly` rates the stray-word billing candidate above the semantic authentication candidate. The `choice` request selected `none`, preserving the baseline on that invariant.

## Latency

Twenty sequential requests over one persistent HTTP connection from the development machine:

- median: **356 ms**
- p95: **421 ms**
- range: **230–616 ms**

The endpoint's model-inference latency may be much lower, but end-to-end latency is what Cairn users would pay. This is roughly 48× Cairn's 7.45 ms local hybrid p50, so JevStral should not be the default synchronous recall path.

## Verdict

JevStral clearly improves top-one relevance, more than the local guarded calibration, while preserving the top-three set. Keep it as an optional dogfood/evaluation reranker, not the local default, until there is a production endpoint with an SLA and materially lower end-to-end latency.
