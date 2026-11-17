import json, subprocess, os, datetime, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from data import ENTS, QUERIES
stop=set("a an the of to on in for and or is are be with by at from as do does how what which who why when where we our not one each per long it its about them this that".split())
stem=lambda w: w.lower().rstrip('s')[:5]
def words(t): return {stem(w) for w in re.findall(r"[A-Za-z0-9]+",t) if w.lower() not in stop and len(w)>2}
E={e[0]:words(e[1]+" "+" ".join(e[3])+" "+e[0]) for e in ENTS}
ents=[{"id":i,"name":n,"type":t} for i,n,t,_ in ENTS]
obs=[{"entity":i,"text":f} for i,_,_,fs in ENTS for f in fs]
msgs=[{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}},
      {"jsonrpc":"2.0","method":"notifications/initialized"},
      {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"remember","arguments":{"entities":ents,"observations":obs}}}]
env=dict(os.environ,CAIRN_DB=os.path.abspath("graph.db"),CAIRN_DAEMON="0",CAIRN_EMBED="off",CAIRN_BACKUP="off",CAIRN_MENUBAR="0")
r=subprocess.run([sys.argv[1],"serve"],input="\n".join(map(json.dumps,msgs))+"\n",capture_output=True,text=True,env=env,timeout=30)
assert '"isError":false' in r.stdout, r.stdout[-500:]+r.stderr[-500:]
t0=datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(seconds=120)
def line(sec,name,args):
    ts=(t0+datetime.timedelta(seconds=sec)).strftime("%Y-%m-%dT%H:%M:%S.000Z")
    return json.dumps({"timestamp":ts,"payload":{"type":"function_call","name":name,"namespace":"mcp__cairn","arguments":json.dumps(args)}})
groups={}
try:
    from heldout import HELDOUT
except ImportError:
    HELDOUT=[]
for q,t,k in HELDOUT:
    g="heldout-"+("lexical" if k=="lexical" else ("partial" if words(q)&E[t] else "none"))
    groups.setdefault(g,[]).append((q,t))
for q,t,k in QUERIES:
    g="lexical" if k=="lexical" else ("partial" if words(q)&E[t] else "none")
    groups.setdefault(g,[]).append((q,t))
for g,qs in groups.items():
    os.makedirs(f"s/{g}",exist_ok=True)
    L=[]
    for i,(q,t) in enumerate(qs):
        L+= [line(20*i,"recall",{"query":q}), line(20*i+10,"remember",{"observations":[{"entity":t,"text":"used"}]})]
    open(f"s/{g}/s.jsonl","w").write("\n".join(L)+"\n")
    print(g,len(qs))
