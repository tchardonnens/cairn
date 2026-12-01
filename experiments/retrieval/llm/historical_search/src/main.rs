use cairn::embed::{EmbedHandle, Embedder};
use cairn::search::{Filter, Mode, SearchOpts, search};
use cairn::store::Store;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Cached {
    inner: Arc<dyn Embedder>,
    seen: Mutex<HashMap<String, Vec<f32>>>,
}

impl Embedder for Cached {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn embed(&self, texts: &[String]) -> cairn::db::Result<Vec<Vec<f32>>> {
        let missing = {
            let seen = self.seen.lock().unwrap();
            let mut missing: Vec<String> = texts
                .iter()
                .filter(|text| !seen.contains_key(*text))
                .cloned()
                .collect();
            missing.dedup();
            missing
        };
        if !missing.is_empty() {
            let vectors = self.inner.embed(&missing)?;
            self.seen
                .lock()
                .unwrap()
                .extend(missing.into_iter().zip(vectors));
        }
        let seen = self.seen.lock().unwrap();
        Ok(texts.iter().map(|text| seen[text].clone()).collect())
    }

    fn embed_query(&self, query: &str) -> cairn::db::Result<Vec<f32>> {
        self.inner.embed_query(query)
    }
}

fn lines(path: &str) -> impl Iterator<Item = Value> {
    let file = std::fs::File::open(path).unwrap();
    BufReader::new(file)
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
}

fn key(value: &Value) -> (i64, u64, String) {
    (
        value["timestamp"].as_i64().unwrap(),
        value["session"].as_u64().unwrap(),
        value["query"].as_str().unwrap().to_string(),
    )
}

fn ids(hits: cairn::search::Hits) -> Vec<String> {
    hits.seeds.into_iter().map(|(id, _)| id).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        eprintln!("usage: historical-search GRAPH_DB REPLAY_JSONL LLM_RESULTS_JSONL OUTPUT_JSONL");
        std::process::exit(2);
    }
    let graph = PathBuf::from(&args[1]);
    let replay: BTreeMap<_, _> = lines(&args[2]).map(|row| (key(&row), row)).collect();
    let results: Vec<Value> = lines(&args[3]).collect();
    let embed = match cairn::embed::from_env().expect("embedder failed to load") {
        Some(inner) => EmbedHandle::ready(Arc::new(Cached {
            inner,
            seen: Default::default(),
        })),
        None => EmbedHandle::off(),
    };
    let output = std::fs::File::create(&args[4]).unwrap();
    let mut output = BufWriter::new(output);

    for (index, result) in results.iter().enumerate() {
        let row = replay
            .get(&key(result))
            .expect("LLM result missing from replay export");
        let timestamp = result["timestamp"].as_i64().unwrap();
        let query = result["query"].as_str().unwrap();
        let expanded = result["expanded_query"].as_str().unwrap();
        let combined = format!("{query}\n{expanded}");
        let filter: Filter = serde_json::from_value(row["filter"].clone()).unwrap_or_default();
        let store = Store::as_of(&graph, timestamp, PathBuf::from("."))
            .unwrap()
            .with_embedder(embed.clone());
        store.embed_pending().unwrap();
        let options = SearchOpts {
            mode: Mode::Hybrid,
            limit: 25,
            filter: &filter,
            case_sensitive: false,
        };
        let baseline_ids = ids(search(&store, query, &options).unwrap());
        let expanded_ids = ids(search(&store, &combined, &options).unwrap());
        let cached_baseline: Vec<String> = result["baseline_ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().to_string())
            .collect();
        serde_json::to_writer(
            &mut output,
            &json!({
                "sample_index": result["sample_index"],
                "timestamp": timestamp,
                "session": result["session"],
                "query": query,
                "expanded_query": expanded,
                "combined_query": combined,
                "gold": result["gold"],
                "cached_baseline_ids": cached_baseline,
                "baseline_ids": baseline_ids,
                "expanded_ids": expanded_ids,
                "baseline_matches_cached": baseline_ids == cached_baseline,
            }),
        )
        .unwrap();
        writeln!(output).unwrap();
        eprintln!(
            "[{}/{}] {}",
            index + 1,
            results.len(),
            query.chars().take(72).collect::<String>()
        );
    }
}
