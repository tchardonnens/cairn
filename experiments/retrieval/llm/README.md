# Offline LLM retrieval experiments

This experiment compares two bounded approaches without changing Cairn production code:

1. rerank the first 12 historical candidates from the original query and candidate context;
2. rewrite the query into a richer retrieval intent, then rank that same candidate pool.

The second approach is **not a real retrieval replay**. Historical Cairn indexes are unavailable, so it measures whether the rewrite helps select gold entities already present in the pool. It cannot measure whether expansion finds new candidates.

## Run

Wait for the replay export to finish, then run:

```bash
set -a
source ~/.config/cairn/env
set +a

python3 experiments/retrieval/llm/run_experiment.py \
  --input /tmp/cairn-rerank-300-v2.jsonl \
  --output experiments/retrieval/llm/results/mistral-small-60.jsonl \
  --sample-size 60 \
  --strata 6 \
  --candidates 12 \
  --model mistral-small-latest

python3 experiments/retrieval/llm/analyze_results.py \
  --input /tmp/cairn-rerank-300-v2.jsonl \
  --results experiments/retrieval/llm/results/mistral-small-60.jsonl \
  --report experiments/retrieval/llm/results/report.md \
  --inspection experiments/retrieval/llm/results/inspection.md
```

Selection is deterministic and independent of gold labels: rows are divided into six timestamp ranges, then selected by a stable hash. API calls use Mistral's native chat-completions endpoint, strict JSON schema, and temperature 0. Responses are cached by request hash under `/tmp/cairn-llm-retrieval-cache`; reruns do not spend tokens unless the model, prompt, schema, or candidate context changes.

The API key is read only from `MISTRAL_API_KEY`. Scripts never print or persist it. Retryable HTTP errors and timeouts use bounded exponential backoff.

## Metrics

- Success@N: queries with at least one next-write gold entity in the first N results.
- R@N: next-write gold entities found in the first N results, divided by all next-write gold entities.
- MRR: mean reciprocal rank of the first next-write gold entity.

These labels are a noisy behavioral proxy, not human-judged relevance. Review `results/inspection.md` before treating score changes as retrieval quality.

## Safe conditional top-three promotion

This uses only cached relevance scores—no API call. The LLM winner is restricted to the baseline top three and may move only to rank one. Every other result keeps its relative order, so top-three and top-six sets are invariant.

```bash
python3 experiments/retrieval/llm/evaluate_conditional.py \
  --results experiments/retrieval/llm/results/mistral-small-60.jsonl \
  --audit-labels experiments/retrieval/llm/audit-labels.json \
  --report experiments/retrieval/llm/results/conditional-report.md \
  --output experiments/retrieval/llm/results/conditional-results.json
```

The model returned relevance scores, not explicit confidence. The script therefore reports fixed score and winner-margin gates as confidence proxies without choosing a threshold after seeing results.

## Historical candidate generation

The nested Rust experiment recreates each graph with `Store::as_of`, verifies the regenerated baseline against the cached replay, and compares it with hybrid search over the original query followed by its cached expanded intent.

```bash
set -a
source ~/.config/cairn/env
set +a

cargo run --manifest-path experiments/retrieval/llm/historical_search/Cargo.toml -- \
  /tmp/graph.db \
  /tmp/cairn-rerank-300-v2.jsonl \
  experiments/retrieval/llm/results/mistral-small-60.jsonl \
  experiments/retrieval/llm/results/historical-expansion-60.jsonl

python3 experiments/retrieval/llm/analyze_generation.py \
  --results experiments/retrieval/llm/results/historical-expansion-60.jsonl \
  --audit-labels experiments/retrieval/llm/audit-labels.json \
  --report experiments/retrieval/llm/results/historical-expansion-report.md
```

This uses the configured Cairn embedder but makes no chat API calls. A valid run must report 60/60 exact baseline matches; otherwise the historical environment does not reproduce the cached benchmark.
