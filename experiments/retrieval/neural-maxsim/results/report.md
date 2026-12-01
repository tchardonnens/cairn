# Neural MaxSim experiment

This is **not ColBERT**. `mistral-embed` is sentence-trained and does not expose contextual token vectors. The experiment embeds query terms/adjacent short phrases and candidate name/summary/fact-sentence chunks, then applies IDF-weighted query-to-candidate MaxSim. It tests the neural late-interaction shape without PyTorch.

A blend weight of `0.20` was selected only on the earliest 24 chronological queries. Three later 12-query folds were untouched. Verdict: **ACCEPT**.

## All 60 queries

| Variant | Success@1 | Success@3 | Success@6 | R@1 | R@3 | R@6 | R@25 | MRR | Judge top1 | Judge-success@1 | Judge nDCG@3 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 70.0% | 85.0% | 91.7% | 35.0% | 48.3% | 59.2% | 69.2% | 0.781 | 8.07 | 80.0% | 0.919 |
| Pure neural MaxSim | 66.7% | 85.0% | 91.7% | 33.3% | 48.3% | 59.2% | 69.2% | 0.756 | 8.42 | 85.0% | 0.930 |
| Baseline + neural MaxSim (α=0.20) | 73.3% | 85.0% | 91.7% | 36.7% | 48.3% | 59.2% | 69.2% | 0.798 | 8.37 | 83.3% | 0.930 |

## Untouched chronological folds for the calibrated blend

| Fold | ΔSuccess@1 | ΔR@1 | ΔMRR | ΔJudge top1 | ΔJudge-success@1 | ΔJudge nDCG@3 | Regression? |
|---:|---:|---:|---:|---:|---:|---:|---|
| 1 | +0.0 pp | +0.0 pp | +0.000 | +0.00 | +0.0 pp | +0.007 | no |
| 2 | +0.0 pp | +0.0 pp | +0.000 | +0.50 | +8.3 pp | +0.010 | no |
| 3 | +0.0 pp | +0.0 pp | +0.000 | +0.00 | +0.0 pp | +0.000 | no |

Production invariant (same top-three set and unchanged ranks 4+): **pass**.

The proposal is rejected if any untouched fold regresses Success@1, R@1, MRR, independent-judge top1 relevance, judge-success@1, or judge nDCG@3, even when pooled metrics improve.
