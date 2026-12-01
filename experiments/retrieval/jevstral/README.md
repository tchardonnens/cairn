# JevStral top-three reranking experiment

This experiment tests the internal JevStral decision endpoint as an optional Cairn reranker. It sends one request per query with:

- one `choice` question selecting candidate A, B, C, or `none`;
- three independent `noul` relevance questions;
- the original query and as-of candidate evidence.

Only the existing top three can be reordered, so every metric at rank three and beyond is invariant.

```bash
python3 experiments/retrieval/jevstral/run.py
```

Responses are cached at `/tmp/cairn-jevstral-60.jsonl`. No authentication token is required on Tailscale.

See `results/report.md` for the measured result and limitations.
