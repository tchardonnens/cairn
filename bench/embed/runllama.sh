#!/bin/zsh
# usage: runllama.sh <name> <gguf> <query prefix> <doc prefix>
cd ${0:A:h}
G=../../target/bench-models/gguf/$2
llama-server -m $G --embedding --host 127.0.0.1 --port 8098 -c 8192 -b 4096 -ub 4096 -np 1 --log-disable >/dev/null 2>&1 &
LS=$!
for i in {1..120}; do curl -sf http://127.0.0.1:8098/health >/dev/null && break; sleep 0.5; done
rm -f lat_$1.log
PREFIX_Q="$3" PREFIX_D="$4" LAT_LOG=lat_$1.log python3 -I proxy.py & PX=$!
sleep 1
LLAMA_MODEL=$1 CAIRN_MIN_SIM=${CAIRN_MIN_SIM:-0.1} EMBEDDERS=llama ./run.sh | sed "s/^llama    /${(r:9:)1}/" | grep -v '^embedder'
kill $PX $LS; wait 2>/dev/null
python3 -c "import statistics as s;v=sorted(float(x) for x in open('lat_$1.log'));print(f'  query embed latency p50 {s.median(v):.1f} ms  p95 {v[int(len(v)*.95)]:.1f} ms  (n={len(v)})')"
