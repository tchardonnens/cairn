//! Latency benchmark on a synthetic graph.
//! Run: cargo run --release --example bench -- [entities] [facts_per_entity]

use cairn::brief::brief;
use cairn::db;
use cairn::store::{RecallOpts, RememberIn, Store};
use serde_json::json;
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
    "tenant",
    "shard",
    "index",
    "search",
    "ranking",
    "embedding",
    "pipeline",
    "deploy",
    "rollback",
    "metric",
    "alert",
    "latency",
    "budget",
    "connector",
    "secret",
];

fn w(i: usize) -> &'static str {
    WORDS[i % WORDS.len()]
}

fn pct(mut v: Vec<Duration>, p: f64) -> Duration {
    v.sort();
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

fn main() {
    let args: Vec<usize> = std::env::args()
        .skip(1)
        .filter_map(|a| a.parse().ok())
        .collect();
    let n_entities = args.first().copied().unwrap_or(20_000);
    let facts_per = args.get(1).copied().unwrap_or(5);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bench.db");
    let mut s = Store::new(db::open(&path).unwrap(), dir.path().to_path_buf());

    let t0 = Instant::now();
    let batch = 500;
    for start in (0..n_entities).step_by(batch) {
        let end = (start + batch).min(n_entities);
        let mut ents = Vec::new();
        let mut obs = Vec::new();
        let mut rels = Vec::new();
        for i in start..end {
            ents.push(json!({"id": format!("mod:{}-{i}", w(i)), "name": format!("{} module {i}", w(i)), "type": "module",
                             "summary": format!("Handles {} and {} for subsystem {}", w(i), w(i * 7 + 3), i % 97)}));
            for k in 0..facts_per {
                obs.push(json!({"entity": format!("mod:{}-{i}", w(i)),
                    "text": format!("{} {} uses {} with {} fallback, see case {i}-{k}", w(i + k), w(i * 3 + k), w(i * 5 + k), w(i * 11 + k)),
                    "source": format!("src/{}/{}.rs", w(i), i % 400)}));
            }
            for k in 1..=2 {
                let j = (i * 31 + k * 17) % n_entities;
                rels.push(json!({"from": format!("mod:{}-{i}", w(i)), "rel": "depends_on", "to": format!("mod:{}-{j}", w(j))}));
            }
        }
        let input: RememberIn = serde_json::from_value(
            json!({"entities": ents, "observations": obs, "relations": rels}),
        )
        .unwrap();
        s.remember(&input).unwrap();
    }
    let load = t0.elapsed();
    let st = s.stats().unwrap();
    let size = std::fs::metadata(&path).unwrap().len()
        + std::fs::metadata(dir.path().join("bench.db-wal"))
            .map(|m| m.len())
            .unwrap_or(0);
    println!(
        "graph: {} entities, {} facts, {} relations, {:.1} MB  (bulk load {:.2}s, {:.0} facts/s)",
        st.nodes,
        st.observations,
        st.edges,
        size as f64 / 1e6,
        load.as_secs_f64(),
        st.observations as f64 / load.as_secs_f64()
    );

    let queries = [
        "oauth token refresh",
        "postgres migration retry",
        "mod:cache-7",
        "connector secret scope",
        "latency budget alert ranking",
    ];
    for (label, opts) in [
        (
            "recall depth=0",
            RecallOpts {
                depth: 0,
                ..Default::default()
            },
        ),
        ("recall depth=1", RecallOpts::default()),
        (
            "recall depth=2",
            RecallOpts {
                depth: 2,
                ..Default::default()
            },
        ),
    ] {
        let mut times = Vec::new();
        for r in 0..40 {
            let q = queries[r % queries.len()];
            let t = Instant::now();
            let out = s.recall(q, opts).unwrap();
            times.push(t.elapsed());
            assert!(!out.is_empty());
        }
        println!(
            "{label:16} p50 {:>8.2?}  p95 {:>8.2?}",
            pct(times.clone(), 0.5),
            pct(times, 0.95)
        );
    }

    let mut times = Vec::new();
    for _ in 0..20 {
        let t = Instant::now();
        brief(&s, 2000).unwrap();
        times.push(t.elapsed());
    }
    println!(
        "{:16} p50 {:>8.2?}  p95 {:>8.2?}",
        "brief 2k tokens",
        pct(times.clone(), 0.5),
        pct(times, 0.95)
    );

    let mut times = Vec::new();
    for i in 0..40 {
        let input: RememberIn = serde_json::from_value(json!({
            "observations": [{"entity": format!("mod:{}-{i}", w(i)), "text": format!("benchmark fact number {i}"), "source": "src/x.rs"}],
            "relations": [{"from": format!("mod:{}-{i}", w(i)), "rel": "calls", "to": format!("mod:{}-{}", w(i + 1), i + 1)}]
        })).unwrap();
        let t = Instant::now();
        s.remember(&input).unwrap();
        times.push(t.elapsed());
    }
    println!(
        "{:16} p50 {:>8.2?}  p95 {:>8.2?}",
        "remember (small)",
        pct(times.clone(), 0.5),
        pct(times, 0.95)
    );
    println!("db at {}", path.display());
    std::mem::forget(dir); // keep the file for the cold-start measurement
}
