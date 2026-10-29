//! Latency benchmark on a synthetic graph.
//! Run: cargo run --release --example bench -- [entities] [facts_per_entity]

use cairn::brief::brief;
use cairn::db;
use cairn::embed::{EmbedHandle, Hash};
use cairn::search::{Filter, Mode, OneOrMany};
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
    // 512-dim vectors: the output size of potion-retrieval-32M, so vector-scan cost is
    // realistic. The hash embedder stands in for the model (no download needed here).
    let mut s = Store::new(db::open(&path).unwrap(), dir.path().to_path_buf())
        .with_embedder(EmbedHandle::ready(Arc::new(Hash::new(512))));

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

    let t = Instant::now();
    let embedded = s.embed_pending().unwrap();
    println!(
        "embedded {embedded} rows in {:.2}s (512-dim, int8)",
        t.elapsed().as_secs_f64()
    );

    let queries = [
        "oauth token refresh",
        "postgres migration retry",
        "mod:cache-7",
        "connector secret scope",
        "latency budget alert ranking",
    ];
    let typos = [
        "oauht tokn refresh",
        "postgress migraton",
        "conector secrte",
        "latncy budgte",
    ];
    let module = || Filter {
        types: OneOrMany::One("module".into()),
        ..Default::default()
    };
    let cases: Vec<(&str, RecallOpts, &[&str])> = vec![
        (
            "hybrid depth=0",
            RecallOpts {
                depth: 0,
                ..Default::default()
            },
            &queries,
        ),
        ("hybrid depth=1", RecallOpts::default(), &queries),
        (
            "hybrid typos",
            RecallOpts {
                depth: 0,
                ..Default::default()
            },
            &typos,
        ),
        (
            "keyword",
            RecallOpts {
                depth: 0,
                mode: Mode::Keyword,
                ..Default::default()
            },
            &queries,
        ),
        (
            "semantic",
            RecallOpts {
                depth: 0,
                mode: Mode::Semantic,
                ..Default::default()
            },
            &queries,
        ),
        (
            "exact substring",
            RecallOpts {
                depth: 0,
                mode: Mode::Exact,
                ..Default::default()
            },
            &["case 77-1", "fallback, see case 123", "secret uses"],
        ),
        (
            "hybrid + filter",
            RecallOpts {
                depth: 0,
                filter: Filter {
                    namespace: Some("mod:auth".into()),
                    ..module()
                },
                ..Default::default()
            },
            &queries,
        ),
        (
            "filter only",
            RecallOpts {
                depth: 0,
                filter: Filter {
                    source: Some("src/auth/".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            &[""],
        ),
    ];
    for (label, opts, qs) in cases {
        let _ = s.recall(qs[0], opts.clone()); // warm (first semantic query loads the index)
        let mut times = Vec::new();
        for r in 0..40 {
            let t = Instant::now();
            let out = s.recall(qs[r % qs.len()], opts.clone()).unwrap();
            times.push(t.elapsed());
            assert!(!out.is_empty());
        }
        println!(
            "{label:16} p50 {:>8.2?}  p95 {:>8.2?}",
            pct(times.clone(), 0.5),
            pct(times, 0.95)
        );
    }

    // Vector index load (what the first semantic query pays once per server process).
    let t = Instant::now();
    let idx = cairn::vector::VecIndex::load(&s.conn).unwrap().unwrap();
    println!(
        "vector index load: {} rows in {:.2?}",
        idx.len(),
        t.elapsed()
    );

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
