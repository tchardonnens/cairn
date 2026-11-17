#!/bin/zsh
# usage: run.sh   (extra env, e.g. CAIRN_MIN_SIM, passes through)
R=${0:A:h}/../../target/release/examples/replay
typeset -A CFG
CFG=(
  off      "CAIRN_EMBED=off"
  hash     "CAIRN_EMBED=hash"
  potion8  "CAIRN_EMBED=local CAIRN_EMBED_MODEL=${0:A:h}/../../target/bench-models/potion-base-8M"
  potion32 "CAIRN_EMBED=local CAIRN_EMBED_MODEL=${0:A:h}/../../target/bench-models/potion-retrieval-32M"
  potion32b "CAIRN_EMBED=local CAIRN_EMBED_MODEL=${0:A:h}/../../target/bench-models/potion-base-32M"
  multi128 "CAIRN_EMBED=local CAIRN_EMBED_MODEL=${0:A:h}/../../target/bench-models/potion-multilingual-128M"
  bge      "CAIRN_EMBED=local CAIRN_EMBED_MODEL=BAAI/bge-small-en-v1.5"
  potionhub "CAIRN_EMBED=local"
  llama    "CAIRN_EMBED=http CAIRN_EMBED_URL=http://127.0.0.1:8099/v1/embeddings CAIRN_EMBED_MODEL=$LLAMA_MODEL"
  mistral  "CAIRN_EMBED=http CAIRN_EMBED_URL=https://api.mistral.ai/v1/embeddings CAIRN_EMBED_MODEL=mistral-embed CAIRN_EMBED_API_KEY=$(cat ${0:A:h}/mistral.key 2>/dev/null)"
)
printf "%-9s %-8s %8s %8s %8s %6s | %s\n" embedder group "hyb R@1" "hyb R@6" "hyb R@25" MRR "semantic-only recall"
for e in ${=EMBEDDERS:-off hash potion8 potion32 mistral}; do
  for g in lexical partial none; do
    rank=$(env ${=CFG[$e]} REPLAY_RANK=1 $R graph.db s/$g 2>&1 | grep '^[0-9]* cases')
    sem=$(env ${=CFG[$e]} REPLAY_MODES=semantic $R graph.db s/$g 2>&1 | awk '$1=="semantic"{print $4}')
    printf "%-9s %-8s %8s %8s %8s %6s | %s\n" $e $g \
      $(echo $rank | grep -o 'R@1 [0-9.]*%' | cut -d' ' -f2) \
      $(echo $rank | grep -o 'R@6 [0-9.]*%' | cut -d' ' -f2) \
      $(echo $rank | grep -o 'R@25 [0-9.]*%' | cut -d' ' -f2) \
      $(echo $rank | grep -o 'MRR [0-9.]*' | cut -d' ' -f2) "$sem"
  done
done
