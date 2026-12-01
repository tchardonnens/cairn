#!/usr/bin/env python3
"""Evaluate JevStral as a safe top-three Cairn reranker."""
from __future__ import annotations
import argparse, json, math, time, urllib.request
from pathlib import Path

ENDPOINT="http://rno2a-systemone-decision.cheetah-koi.ts.net/v1/decisions"
LABELS=("a","b","c")

def read_jsonl(p): return [json.loads(x) for x in Path(p).read_text().splitlines() if x.strip()]
def candidate_text(c):
    x=c.get("context") or {}; parts=[f"{c['id']} — {x.get('name') or ''}", x.get('summary') or '']
    parts += [f.get('text') or '' for f in (x.get('facts') or [])]
    return "\n".join(p for p in parts if p)[:2400]
def request_payload(row):
    candidates=row["candidates"][:3]
    state="User query:\n"+row["query"]+"\n\nCandidates:\n"+"\n\n".join(f"Candidate {l.upper()}:\n{candidate_text(c)}" for l,c in zip(LABELS,candidates))
    criteria={l:candidate_text(c) for l,c in zip(LABELS,candidates)}|{"none":"None directly provides useful evidence for the query."}
    qs={"best":{"type":"choice","instructions":"Which candidate most directly helps answer the user query? Prefer concrete evidence for the main intent. Do not select a candidate merely for sharing a stray word. Choose none when no candidate directly helps.","criteria":criteria}}
    for l in LABELS:
        qs[l]={"type":"noul","instructions":f"Does Candidate {l.upper()} directly provide useful evidence for answering the user query? Shared topic words without answering evidence are No."}
    return {"model":"systemone","state":state,"questions":qs}
def call(payload):
    req=urllib.request.Request(ENDPOINT,data=json.dumps(payload).encode(),headers={"content-type":"application/json"})
    for attempt in range(5):
        try:
            with urllib.request.urlopen(req,timeout=30) as r: return json.load(r)
        except Exception:
            if attempt==4: raise
            time.sleep(0.5*2**attempt)
def metrics(rows,key):
    succ={k:0 for k in (1,3,6)}; found={k:0 for k in (1,6,25)}; rr=0; total=sum(len(set(r['gold'])) for r in rows)
    for r in rows:
        ids=r[key]; gold=set(r['gold'])
        for k in succ: succ[k]+=bool(gold&set(ids[:k]))
        for k in found: found[k]+=len(gold&set(ids[:k]))
        first=next((i for i,x in enumerate(ids,1) if x in gold),None); rr+=0 if first is None else 1/first
    n=len(rows); return {**{f"success@{k}":succ[k]/n for k in succ},**{f"r@{k}":found[k]/total for k in found},"mrr":rr/n}
def promote(base, chosen):
    if chosen not in base[:3]: return list(base)
    return [chosen]+[x for x in base if x!=chosen]
def dcg(xs): return sum(x/math.log2(i+1) for i,x in enumerate(xs,1))
def judge_metrics(rows,key,judges):
    top=[]; nd=[]
    for r in rows:
        scores=judges[r['sample_index']]; ids=r[key][:3]; top.append(scores[ids[0]])
        ideal=dcg(sorted(scores.values(),reverse=True)); nd.append(dcg([scores[x] for x in ids])/ideal if ideal else 0)
    return {"mean_top1":sum(top)/len(top),"success@1":sum(x>=7 for x in top)/len(top),"ndcg@3":sum(nd)/len(nd)}
def main():
    ap=argparse.ArgumentParser(); ap.add_argument('--source',default='/tmp/cairn-rerank-300-v2.jsonl'); ap.add_argument('--subset',default='experiments/retrieval/llm/results/mistral-small-60.jsonl'); ap.add_argument('--judgments',default='experiments/retrieval/judge/results/judgments.jsonl'); ap.add_argument('--cache',default='/tmp/cairn-jevstral-60.jsonl'); ap.add_argument('--out',default='experiments/retrieval/jevstral/results/summary.json'); a=ap.parse_args()
    source={(r['timestamp'],str(r['session']),r['query']):r for r in read_jsonl(a.source)}; subset=read_jsonl(a.subset); cached={r['sample_index']:r for r in read_jsonl(a.cache)} if Path(a.cache).exists() else {}
    out=[]
    for i,s in enumerate(subset):
        row=source[(s['timestamp'],str(s['session']),s['query'])]
        if i not in cached:
            cached[i]={"sample_index":i,"response":call(request_payload(row))}
            Path(a.cache).write_text("".join(json.dumps(cached[j],sort_keys=True)+"\n" for j in sorted(cached)))
        ans=cached[i]['response']['answers']; base=[c['id'] for c in row['candidates']]
        choice=ans['best']['choice']; chosen=None if choice=='none' else base[LABELS.index(choice)]
        noul=sorted(zip(base[:3],(ans[l]['noul'] for l in LABELS)),key=lambda x:-x[1])[0][0]
        out.append({"sample_index":i,"query":row['query'],"gold":row['gold'],"baseline":base,"choice":promote(base,chosen),"choice_confidence":ans['best']['confidence'],"noul":promote(base,noul)})
    judges={r['sample_index']:{k:v['score'] for k,v in r['judgments'].items()} for r in read_jsonl(a.judgments)}
    report={"rows":len(out),"baseline":metrics(out,'baseline'),"choice":metrics(out,'choice'),"noul":metrics(out,'noul'),"judge":{"baseline":judge_metrics(out,'baseline',judges),"choice":judge_metrics(out,'choice',judges),"noul":judge_metrics(out,'noul',judges)}}
    Path(a.out).write_text(json.dumps(report,indent=2,sort_keys=True)+"\n"); print(json.dumps(report,indent=2,sort_keys=True))
if __name__=='__main__': main()
