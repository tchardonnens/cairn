# Retrieval reranking experiments

This directory evaluates reranking without changing Cairn's production retrieval code. The scripts use only Python's standard library.

## Decision: reject the frozen fusion

The frozen fusion is **rejected**, despite improving the historical temporal replay. A production integration failed the existing behavioral test `one_word_keyword_matches_do_not_crowd_out_semantic_hits`:

```text
query: throttling nightly
baseline first: svc:auth      (correct semantic match)
fusion first:   svc:billing   (stray one-word keyword match)
```

The added keyword reciprocal-rank bonus can outweigh a stronger semantic result when only one query word matches. This is a decisive correctness counterexample: aggregate next-write proxy gains do not justify shipping a ranker that violates an established retrieval invariant. The production integration was reverted.

The offline harness now reproduces this failure as `test_frozen_fusion_reproduces_keyword_over_semantic_regression`. `results.json` records `decision: reject`, the failed production guardrail, and `robust: false`. All eight configs that passed the early calibration/validation criteria fail this guardrail. Both previously selected configs fail it too.

## Data and commands

The input is the schema-v2 hard-negative export produced by `examples/replay.rs`:

```bash
REPLAY_SAMPLE=300 \
REPLAY_CATEGORY=free_text \
REPLAY_RANK=1 \
REPLAY_NEGATIVES=/tmp/cairn-rerank-300-v2.jsonl \
./target/release/examples/replay /tmp/graph.db "$SESSIONS_DIR"
```

Results use 153 chronological free-text queries. Input SHA-256: `ad6256961c5054f2b26c49a39e509d99b97cb254c6423dfb1a2e11b0b13a199f`.

```bash
python3 experiments/retrieval/rerank.py --self-test
PYTHONPATH=experiments/retrieval \
  python3 -m unittest discover -s experiments/retrieval -p 'test_*.py' -v
python3 experiments/retrieval/rerank.py \
  --input /tmp/cairn-rerank-300-v2.jsonl \
  --json-out experiments/retrieval/results.json
```

The run takes about seven seconds on an Apple laptop. The next-write gold labels are weak behavioral supervision, not human relevance judgments.

## Frozen selection methodology and historical result

The production robustness check has one selection period and two untouched future tests:

| Period | Use | Rows |
|---|---|---:|
| 0–40% | Calibration | 62 |
| 40–60% | Validation and final config selection | 30 |
| 60–80% | Untouched future test | 31 |
| 80–100% | Untouched future test | 30 |

Timestamp groups never cross boundaries. The first 60% is the only data used to choose the config. The future tests do not enable, disable, or retune it.

The grid combines normalized baseline score, per-channel reciprocal ranks, and `log1p(fact_count)` size normalization. A config is eligible only when Success@1, entity R@1, and MRR do not regress on either calibration or validation, and validation improves. Eight of 1,020 configs qualified. Ties prefer the best worst-period gain and then the simpler config.

The frozen config is:

```text
2.0 × normalized baseline score
+ 0.5 × keyword reciprocal rank
- 0.05 × log1p(fact_count)
```

Extra exact and semantic weights are zero. This does not discard those channels: the existing baseline score already contains their contribution. Only the baseline top three are reordered, so Success@3/6 and entity R@6/25 are preserved by construction.

### Selection-period evidence

| Period | Metric | Baseline | Frozen | Change |
|---|---|---:|---:|---:|
| Calibration 0–40% | Success@1 | 62.9% | 62.9% | 0.0 pp |
| | Entity R@1 | 30.5% | 30.5% | 0.0 pp |
| | MRR | 0.739 | 0.741 | +0.003 |
| Validation 40–60% | Success@1 | 60.0% | 63.3% | +3.3 pp |
| | Entity R@1 | 31.0% | 32.8% | +1.7 pp |
| | MRR | 0.663 | 0.680 | +0.017 |

### Untouched future results

| Future test | Metric | Baseline | Frozen | Change |
|---|---|---:|---:|---:|
| 60–80% | Success@1 | 67.7% | **74.2%** | **+6.5 pp** |
| | Entity R@1 | 51.2% | **56.1%** | **+4.9 pp** |
| | MRR | 0.761 | **0.804** | **+0.043** |
| 80–100% | Success@1 | 76.7% | **83.3%** | **+6.7 pp** |
| | Entity R@1 | 51.1% | **55.6%** | **+4.4 pp** |
| | MRR | 0.822 | **0.861** | **+0.039** |

Success@3/6 and entity R@6/25 are unchanged in both future tests. These remain useful historical measurements, but they are overridden by the concrete production counterexample above. This config is not suitable for production.

## Config-instability check

The two configs previously selected by separate expanding folds were applied unchanged to every chronological test block. This is diagnostic only: some blocks overlap the periods that selected those configs.

| Config | Weights `(baseline, exact, keyword, semantic, size)` | 40–60 ΔSuccess@1 / ΔMRR | 60–80 | 80–100 |
|---|---|---:|---:|---:|
| Middle-selected | `(0.5, 0, 1.0, 0, 0.1)` | +6.7 pp / +0.033 | +6.5 pp / +0.043 | +6.7 pp / +0.039 |
| Latest-selected | `(2.0, 0.5, 0.5, 0, 0.05)` | +3.3 pp / +0.017 | +9.7 pp / +0.059 | +6.7 pp / +0.039 |

The exact coefficients are unstable, but all three configs share the same shape: preserve the baseline, add keyword evidence, penalize very large entities, and do not add another semantic-rank term. That shared keyword bonus is also their shared failure mode: all three promote `svc:billing` over `svc:auth` in the production counterexample. The stability table therefore does not rescue the approach.

## Label-noise cross-check

The frozen config changed the first-gold rank for seven queries in the untouched future tests: six wins and one loss. Only two appear in the LLM experiment's manual label review:

| Query | Frozen change | Manual review |
|---|---:|---|
| `connectors-gateway shared pool PR prod rollout` | 2 → 1 | Clean |
| `connectors credentials sharing Guillaume` | 2 → 1 | Mixed, real LLM failure |

No frozen change matched a query labeled noisy or ambiguous. The sole frozen loss, `connectors integrations gateway performance slim query serialize` (1 → 2), was not in the reviewed subset. Five other wins were also unreviewed, so this is only a partial cross-check—not a clean-subset score.

## Exploratory methods, not production selection

The earlier report fitted or gated a new method independently for each fold. That is useful diagnostic evidence but **is not a production-ready method**, because the deployed config would change with each period.

- The validation-gated calibrated fusion tied baseline on the earliest fold and improved later folds.
- The pairwise logistic reranker used baseline rank/score, channel presence, lexical overlap, entity type, fact count, and recency. It regressed the first future fold by 6.7 pp Success@1 and 0.033 MRR, so it remains rejected.
- The top-three constraint preserves all reported metrics at rank three and beyond.

Exact per-fold metrics, selected weights, frozen changed-query records, and both prior-config stability matrices are in `results.json`.

## Limitations

- The next-write labels can reward predicting subsequent edits rather than returning the best memory.
- The frozen selection still considers a 1,020-config grid against only 30 validation queries.
- This improves ordering only; it cannot recover a relevant entity missing from the top 25.
- Human-graded query-to-fact labels remain necessary, but they are not sufficient: production retrieval invariants must also be mandatory guardrails during selection.
- A future fusion attempt must distinguish corroborated lexical evidence from a stray one-word match rather than applying an unconditional keyword-rank bonus.
