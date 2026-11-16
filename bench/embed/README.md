# Embedder benchmark

Synthetic project memory (48 entities) and 70 recall queries, grouped by word overlap with the fact they target: `lexical`, `partial` and `none`. Each query is replayed with `examples/replay.rs`, so the numbers come from Cairn's real search.

```bash
cargo build --release --bin cairn --example replay
cd bench/embed
python3 build.py ../../target/release/cairn   # graph.db and sessions in s/
CAIRN_MIN_SIM=0.1 EMBEDDERS="potion8 potion32" ./run.sh
```

`run.sh` reads Model2Vec folders from `target/bench-models/`. `mistral` reads its key from `mistral.key` here (gitignored). `runllama.sh <name> <gguf> <query prefix> <doc prefix>` serves a GGUF model from `target/bench-models/gguf/` through `llama-server` and `proxy.py`, which adds the model's query and document prefixes.

The queries and facts were written by one person, and groups hold 8 to 32 queries, so small gaps are noise. Confirm with a replay of real sessions.
