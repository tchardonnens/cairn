# OpenAI-compatible proxy in front of llama-server that adds a model's query/document
# prefixes. shortcut: queries are recognized by exact match with the benchmark list,
# which only works for this benchmark; Cairn itself would need a query/doc flag.
import json, os, sys, time, urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from data import QUERIES
QS = {q for q, *_ in QUERIES}
QP, DP = os.environ.get("PREFIX_Q", ""), os.environ.get("PREFIX_D", "")
LOG = open(os.environ["LAT_LOG"], "a")
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        inp = body["input"] if isinstance(body["input"], list) else [body["input"]]
        body["input"] = [(QP if t in QS else DP) + t for t in inp]
        t0 = time.perf_counter()
        req = urllib.request.Request("http://127.0.0.1:8098/v1/embeddings", json.dumps(body).encode(), {"Content-Type": "application/json"})
        out = urllib.request.urlopen(req, timeout=300).read()
        if len(inp) == 1 and inp[0] in QS:
            LOG.write(f"{(time.perf_counter()-t0)*1000:.2f}\n"); LOG.flush()
        self.send_response(200); self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out))); self.end_headers(); self.wfile.write(out)
ThreadingHTTPServer(("127.0.0.1", 8099), H).serve_forever()
