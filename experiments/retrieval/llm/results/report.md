# LLM retrieval experiment

- Model: `mistral-small-latest`
- Queries: 60, selected deterministically across time strata
- Reranked candidates per query: 12; remaining candidates keep baseline order
- API tokens: 285,123 prompt / 32,876 completion

| Metric | Baseline | LLM rerank | Query expansion* | Rerank Δ | Expansion Δ |
|---|---:|---:|---:|---:|---:|
| SUCCESS@1 | 70.0% | 78.3% | 76.7% | +8.3 pp | +6.7 pp |
| SUCCESS@3 | 85.0% | 83.3% | 85.0% | -1.7 pp | +0.0 pp |
| SUCCESS@6 | 91.7% | 86.7% | 86.7% | -5.0 pp | -5.0 pp |
| R@1 | 35.0% | 39.2% | 38.3% | +4.2 pp | +3.3 pp |
| R@6 | 59.2% | 55.8% | 55.8% | -3.3 pp | -3.3 pp |
| R@25 | 69.2% | 69.2% | 69.2% | +0.0 pp | +0.0 pp |
| MRR | 0.781 | 0.819 | 0.816 | +0.038 | +0.035 |

\* Query expansion was not sent back through historical Cairn retrieval. The model rewrote the intent, then ranked only the same existing candidate pool. It measures pool selection, not candidate-generation recall.

Paired Success@1 changes: reranker 6 wins / 1 losses; query expansion 5 wins / 1 losses.

Pool coverage: 95.0%. R@25 cannot materially change because only the first 12 candidates were reordered.

## Label-noise audit

All 14 queries whose first-gold rank changed were inspected. Six were noisy or materially ambiguous under the next-write proxy. Two of five measured losses were label noise; two were clear model failures and one was a small real loss. Six of nine wins were clean. See `label-noise-review.md`.

The reranker improves first-result precision on this sample, but it does not improve breadth: Success@6 and R@6 regress. It should not ship as a wholesale replacement. A conditional top-1 promotion or a human-graded fact-level benchmark would be the next test.

## Safe conditional follow-up

Restricting the LLM to promoting one baseline top-three candidate preserves every top-three/top-six set. On all 60 queries it keeps the Success@1 improvement (70.0% → 78.3%), restores Success@3/6 and R@3/6 to baseline, and raises MRR from 0.781 to 0.823. See `conditional-report.md`.

## Historical candidate-generation follow-up

Running the cached expansions through the actual historical `Store::as_of` indexes increased entity R@25 from 69.2% to 73.3%, but candidate coverage fell from 95.0% to 93.3% and MRR fell from 0.781 to 0.704. See `historical-expansion-report.md`. Concatenating verbose expansions is therefore not safe as the default retrieval query.
