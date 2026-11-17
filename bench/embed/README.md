# Embedder benchmark

Synthetic project memory (48 entities) and 70 recall queries, grouped by word overlap with the fact they target: `lexical`, `partial` and `none`. Each query is replayed with `examples/replay.rs`, so the numbers come from Cairn's real search.

```bash
cargo build --release --bin cairn --example replay
cd bench/embed
python3 build.py ../../target/release/cairn   # graph.db and sessions in s/
CAIRN_MIN_SIM=0.1 EMBEDDERS="potion8 potion32" ./run.sh
```

`run.sh` reads Model2Vec folders from `target/bench-models/`. `mistral` reads its key from `mistral.key` here (gitignored). `heldout.py` holds 60 more queries written by a separate agent from the entity list alone, without seeing `data.py`'s queries; `build.py` puts them in `s/heldout-*`. Tune on the `data.py` groups and accept a change only if the held-out groups agree. `compare.sh` prints hybrid R@1/R@6 for all six groups (`CAIRN_EMBED_MODEL=... ./compare.sh`), and `REPLAY_SHOW_TOP=1` with `REPLAY_RANK=1` shows what outranks each miss.

`runllama.sh <name> <gguf> <query prefix> <doc prefix>` serves a GGUF model from `target/bench-models/gguf/` through `llama-server` and `proxy.py`, which adds the model's query and document prefixes.

The queries and facts were written by one person, and groups hold 8 to 32 queries, so small gaps are noise. Confirm with a replay of real sessions.
