//! Query latency and indexing throughput of the configured embedder.
//! Run: CAIRN_EMBED_MODEL=BAAI/bge-small-en-v1.5 cargo run --release --example embed_latency

use std::time::{Duration, Instant};

fn main() {
    let e = cairn::embed::from_env()
        .expect("loading embedder")
        .expect("embeddings are off");
    let query = "how does the rate limiter handle bursts";
    for _ in 0..10 {
        e.embed_query(query).unwrap();
    }
    let mut times: Vec<Duration> = (0..200)
        .map(|_| {
            let t = Instant::now();
            e.embed_query(query).unwrap();
            t.elapsed()
        })
        .collect();
    times.sort();
    let pct = |p: usize| times[times.len() * p / 100].as_secs_f64() * 1e3;
    println!(
        "{}: query p50 {:.2} ms  p95 {:.2} ms  ({} runs)",
        e.id(),
        pct(50),
        pct(95),
        times.len()
    );

    let texts: Vec<String> = (0..256)
        .map(|i| {
            format!(
                "Service {i}: requests over the limit get HTTP 429 and a Retry-After header; \
                 tokens refresh every {} minutes",
                i % 60
            )
        })
        .collect();
    let t = Instant::now();
    e.embed(&texts).unwrap();
    println!(
        "indexing: {:.0} texts/s",
        texts.len() as f64 / t.elapsed().as_secs_f64()
    );
}
