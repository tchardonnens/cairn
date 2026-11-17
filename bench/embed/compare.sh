#!/bin/zsh
# Hybrid R@1/R@6 per query group, dev and held-out, for the embedder set in the environment.
cd ${0:A:h}
R=../../target/release/examples/replay
G=(lexical partial none heldout-lexical heldout-partial heldout-none)
for g in $G; printf " %16s" ${g/heldout-/H-}; echo
for g in $G; do
  out=$(REPLAY_RANK=1 $R graph.db s/$g 2>&1 | grep '^[0-9]* cases')
  printf " %7s/%-8s" $(echo $out | grep -o 'R@1 [0-9.]*' | cut -d' ' -f2) $(echo $out | grep -o 'R@6 [0-9.]*' | cut -d' ' -f2)
done; echo
