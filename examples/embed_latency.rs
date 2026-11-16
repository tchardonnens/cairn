//! Query latency, end-to-end recall latency and indexing throughput of the configured
//! embedder.
//! Run: CAIRN_EMBED_MODEL=BAAI/bge-small-en-v1.5 cargo run --release --example embed_latency

use cairn::embed::{EmbedHandle, Embedder, Hash};
use cairn::store::{RecallOpts, RememberIn, Store};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

const WORDS: &[&str] = &[
    "auth",
    "token",
    "session",
    "billing",
    "invoice",
    "queue",
    "worker",
    "cache",
    "redis",
    "postgres",
    "migration",
    "schema",
    "retry",
    "timeout",
    "webhook",
    "oauth",
    "scope",
    "limiter",
    "burst",
    "latency",
    "budget",
    "alert",
    "ranking",
    "secret",
];

fn w(i: usize) -> &'static str {
    WORDS[i % WORDS.len()]
}

/// Documents are hash-embedded at the model's width so a large graph builds in seconds;
/// queries go through the real model. Recall then pays the real query cost and a
/// realistically sized vector scan.
struct RealQueries {
    docs: Hash,
    model: Arc<dyn Embedder>,
}

impl Embedder for RealQueries {
    fn id(&self) -> &str {
        self.docs.id()
    }
    fn embed(&self, texts: &[String]) -> cairn::db::Result<Vec<Vec<f32>>> {
        self.docs.embed(texts)
    }
    fn embed_query(&self, query: &str) -> cairn::db::Result<Vec<f32>> {
        self.model.embed_query(query)
    }
}

fn report(label: &str, mut times: Vec<Duration>) {
    times.sort();
    let pct = |p: usize| times[times.len() * p / 100].as_secs_f64() * 1e3;
    println!(
        "{label:14} p50 {:6.2} ms  p95 {:6.2} ms  ({} runs)",
        pct(50),
        pct(95),
        times.len()
    );
}

fn main() {
    let e = cairn::embed::from_env()
        .expect("loading embedder")
        .expect("embeddings are off");
    println!("{}", e.id());

    let query = "how does the rate limiter handle bursts";
    for _ in 0..10 {
        e.embed_query(query).unwrap();
    }
    report(
        "query embed",
        (0..200)
            .map(|_| {
                let t = Instant::now();
                e.embed_query(query).unwrap();
                t.elapsed()
            })
            .collect(),
    );

    // 20k entities x 5 facts, the shape of examples/bench.rs.
    let dir = tempfile::tempdir().unwrap();
    let dim = e.embed_query("x").unwrap().len();
    let docs = RealQueries {
        docs: Hash::new(dim),
        model: e.clone(),
    };
    let mut s = Store::new(
        cairn::db::open(&dir.path().join("g.db")).unwrap(),
        dir.path().to_path_buf(),
    )
    .with_embedder(EmbedHandle::ready(Arc::new(docs)));
    for start in (0..20_000).step_by(500) {
        let (mut ents, mut obs) = (Vec::new(), Vec::new());
        for i in start..start + 500 {
            ents.push(
                json!({"id": format!("mod:{}-{i}", w(i)), "name": format!("{} module {i}", w(i)),
                "type": "module", "summary": format!("Handles {} and {}", w(i), w(i * 7 + 3))}),
            );
            for k in 0..5 {
                obs.push(json!({"entity": format!("mod:{}-{i}", w(i)),
                    "text": format!("{} {} uses {} with {} fallback, see case {i}-{k}", w(i + k), w(i * 3 + k), w(i * 5 + k), w(i * 11 + k))}));
            }
        }
        let input: RememberIn =
            serde_json::from_value(json!({"entities": ents, "observations": obs})).unwrap();
        s.remember(&input).unwrap();
    }
    s.embed_pending().unwrap();
    // Every query is new, so no cache can answer it.
    let q = |i: usize| format!("how does the {} {} handle {} {i}", w(i), w(i * 3), w(i * 7));
    s.recall(&q(0), RecallOpts::default()).unwrap();
    report(
        "hybrid recall",
        (1..=100)
            .map(|i| {
                let t = Instant::now();
                assert!(!s.recall(&q(i), RecallOpts::default()).unwrap().is_empty());
                t.elapsed()
            })
            .collect(),
    );

    report(
        "repeat recall",
        (0..100)
            .map(|_| {
                let t = Instant::now();
                s.recall(&q(1), RecallOpts::default()).unwrap();
                t.elapsed()
            })
            .collect(),
    );

    let texts: Vec<String> = (0..256)
        .map(|i| {
            format!(
                "{} service {i}: requests over the {} limit get HTTP 429 and a Retry-After \
                 header; {} tokens refresh every {} minutes",
                w(i),
                w(i * 5),
                w(i * 7),
                i % 60
            )
        })
        .collect();
    let t = Instant::now();
    e.embed(&texts).unwrap();
    println!(
        "indexing       {:.0} texts/s",
        texts.len() as f64 / t.elapsed().as_secs_f64()
    );
}
