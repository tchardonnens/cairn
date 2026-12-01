# Neural MaxSim retrieval experiment

This experiment gets closer to neural late interaction without installing PyTorch. It uses Mistral's `mistral-embed` API to embed separate query units and candidate chunks, then scores each baseline top-three candidate with IDF-weighted query-to-candidate MaxSim.

**This is not ColBERT.** `mistral-embed` is sentence-trained. It does not expose contextual token vectors or train query/document encoders for late interaction. This experiment tests whether the neural MaxSim *shape* adds useful ordering signal when applied to sentence embeddings.

No production code is imported or changed.

## Representation

For each of the frozen deterministic 60 queries:

- Query side: non-stopword terms plus adjacent two-term phrases.
- Candidate side: stable ID + historical name, historical summary, and individual historical fact sentences.
- Future-updated metadata and future-dated facts are excluded.
- Each query unit takes its maximum cosine similarity over the candidate's chunks.
- Query units are weighted by IDF computed only from that query's three candidates.

The pure neural score is diagnostic. The tested proposal min-max normalizes production and MaxSim scores within the baseline top three and blends them:

```text
score = (1 - alpha) * production_score + alpha * neural_maxsim
```

`alpha=0.20` was selected only on the earliest 24 chronological queries from a fixed grid. The remaining 36 queries are three untouched 12-query folds. Tied training configurations choose the smallest alpha.

## Run

```bash
set -a
source ~/.config/cairn/env
set +a

python3 -m unittest experiments/retrieval/neural-maxsim/test_run.py
python3 experiments/retrieval/neural-maxsim/run.py
```

The embedding API key is read only from `MISTRAL_API_KEY` and is never printed or persisted. All 1,585 vectors are cached by `sha256(model + text)` in `/tmp/cairn-neural-maxsim-cache/embeddings.json`. The initial fill used 25 batched API calls; subsequent runs use zero. Vectors are not checked into Git. See `results/cache-manifest.json`.

## Results

| Variant | Success@1 | R@1 | MRR | Medium-judge top1 | Judge-success@1 | Judge nDCG@3 |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 70.0% | 35.0% | 0.781 | 8.07 | 80.0% | 0.919 |
| Pure neural MaxSim | 66.7% | 33.3% | 0.756 | 8.42 | 85.0% | 0.930 |
| **Baseline + neural MaxSim, α=0.20** | **73.3%** | **36.7%** | **0.798** | **8.37** | **83.3%** | **0.930** |

Success@3/6, R@3/6/25, and the entire ranking from position four onward are invariant because only the original top three are reordered.

### Untouched chronological folds

| Fold | ΔSuccess@1 | ΔR@1 | ΔMRR | ΔJudge top1 | ΔJudge-success@1 | ΔJudge nDCG@3 | Regression |
|---:|---:|---:|---:|---:|---:|---:|---|
| 1, rows 24–35 | 0 | 0 | 0 | 0.00 | 0 | +0.007 | no |
| 2, rows 36–47 | 0 | 0 | 0 | +0.50 | +8.3 pp | +0.010 | no |
| 3, rows 48–59 | 0 | 0 | 0 | 0.00 | 0 | 0 | no |

The blend changed top one on four queries. Three changes were in the calibration period. The only untouched-fold change was:

- `PR 77846 oauth basic api client_secret_basic token_endpoint_auth_method`: `pr:mistralai/dashboard#77845` (medium-judge 4) → `focus:oauth-client-secret-basic` (10).

## Verdict

**Accept as an offline result.** The blend passes the top-three/rank-four-plus invariant and has no regression on any untouched fold in Success@1, R@1, MRR, medium-judge top1 relevance, judge-success@1, or judge nDCG@3. One untouched fold improves the independent judge and the other two are unchanged.

Do not treat this as approval to ship a network embedding stage. The next production question is cost and latency: this prototype embeds hundreds of query units/chunks offline, whereas Cairn currently answers locally in milliseconds. A production design would need precomputed candidate chunks, bounded query units, and a measured latency budget.
