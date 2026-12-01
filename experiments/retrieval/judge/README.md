# Independent relevance judge

This experiment replaces Cairn's noisy next-write proxy with an independent LLM judgment of the **same frozen deterministic 60-query subset** used by the small-model reranker experiment.

The judge is `mistral-medium-latest`, deliberately different from the `mistral-small-latest` reranker. It scores one dimension only:

> How directly would this candidate's supplied ID, name, summary, and facts help answer the query?

Each baseline top-three candidate receives an independent 0–10 score. Multiple candidates may score 7–10. The judge never sees baseline rank, fusion scores, small-model scores, or next-write labels. Candidate order is deterministically shuffled before each request.

## Run

```bash
set -a
source ~/.config/cairn/env
set +a

python3 -m unittest experiments/retrieval/judge/test_judge.py
python3 experiments/retrieval/judge/run_judge.py
python3 experiments/retrieval/judge/analyze.py
```

Responses are cached by the complete request hash under `/tmp/cairn-relevance-judge-cache`. The API key is read only from `MISTRAL_API_KEY`; it is never printed or persisted. Retrying the checked-in run makes no API calls when that cache is present.

Frozen inputs:

- replay export: SHA-256 `ad6256961c5054f2b26c49a39e509d99b97cb254c6423dfb1a2e11b0b13a199f`
- deterministic 60-query subset: SHA-256 `f95401ece90c4d53622206d48a0b340ed423007fc0a028ffe066e4f711df4512`
- final rubric: `rubric.md`

Sixteen top-three candidates had mutable entity metadata updated after their replay query. Their name/type/summary were withheld from the judge; historical facts and stable entity IDs remained. No future-dated facts were supplied.

## Rubric challenge

`controls.json` attacks the judge on the requested failure modes:

- broad project context versus specific answering evidence;
- exact identifier lookup;
- stale status and irrelevant topical matches;
- multi-answer queries where more than one candidate should score highly;
- historical queries where an old dated fact is the correct evidence.

| Round | Misses | Change |
|---:|---:|---|
| 1 | 4/15 | Broad topical context was scored more strictly than the initial expected bands. Clarified that context with no usable answer may score 0–2. |
| 2 | 0/15 | Full 60-query inspection found some 7s inferred from filenames or generic adjacent context. |
| 3 | 0/15 | Forbade filename inference and required concrete evidence for at least one substantive component of compound queries. |

The round files remain under `results/` for auditability. The final full run used round 3.

## Compared rankings

All three methods reorder only the same baseline top-three set:

1. **Baseline** production order.
2. **Frozen calibrated fusion** using the retained config from `experiments/retrieval/results.json`: baseline `2.0`, keyword reciprocal rank `0.5`, fact-count penalty `0.05`, exact/semantic `0`.
3. **Safe small-LLM top-three promotion** from `conditional_rerank_scores_always`: the small reranker's preferred baseline top-three candidate may move to rank one, with every other result preserving relative order.

Metrics:

- **Mean top-1 relevance:** average independent judge score of the first result.
- **Judge-success@1:** queries whose first result scores at least 7.
- **nDCG@3:** raw 0–10 judge gain with logarithmic rank discount. Since every method has the same three candidates, this measures ordering only.

## Results

| Ranking | Mean top-1 relevance | Judge-success@1 | nDCG@3 |
|---|---:|---:|---:|
| Baseline | 8.07 | 80.0% | 0.919 |
| **Frozen calibrated fusion** | **8.82** | **88.3%** | **0.946** |
| Safe small-LLM top-three promotion | 8.63 | 86.7% | 0.932 |

The calibrated fusion changed top one on 10 queries: **7 independent-judge wins and 0 losses**. Safe LLM promotion changed 9: **6 wins and 2 losses**.

The judge self-flagged 0/180 verdicts, but 11 scores landed on the 6/7 threshold boundary. There were 47 disagreements with the next-write proxy, confirming that proxy is not reliable ground truth. `results/report.md` contains five high/low agreement examples and flags a doubtful proxy disagreement. `results/comparison.json` contains every score, rationale, ranking, and review flag.

## Verdict

The independent judge supports the **frozen calibrated fusion**, not the small-model promotion. This is stronger evidence than the next-write replay because the medium judge was blind to all three rankings and evaluated their supplied evidence directly.

It is still one model judging 60 queries. Before production, manually review the 11 threshold-adjacent verdicts and a sample of the 47 proxy disagreements, or repeat with a human-labeled set.
