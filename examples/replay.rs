//! Replay eval: re-run every cairn `recall` found in Codex session logs against the graph
//! as it stood at that moment, and check whether it surfaced the entities the same session
//! went on to write to (remember/supersede). Those writes are the ground truth for "what
//! this task needed"; only entities that already existed at recall time count.
//!
//! Run: cargo run --release --example replay -- [graph.db] [sessions dir]
//! Defaults: $CAIRN_DB and ~/.codex/sessions. Embeddings follow CAIRN_EMBED (default local).

use cairn::embed::EmbedHandle;
use cairn::mcp::call_tool;
use cairn::store::Store;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

struct Recall {
    t: i64,
    args: Value,
    gold: BTreeSet<String>,
}

/// "2026-11-03T14:15:19.700Z" -> unix seconds.
fn ts(s: &str) -> Option<i64> {
    let day = cairn::util::parse_since(s.get(..10)?)?;
    let h: i64 = s.get(11..13)?.parse().ok()?;
    let m: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    Some(day + h * 3600 + m * 60 + sec)
}

/// Entity references a remember/supersede call wrote to.
fn written(name: &str, args: &Value, fact_node: &HashMap<i64, String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut take = |v: Option<&Value>| {
        if let Some(s) = v.and_then(Value::as_str) {
            out.push(s.to_string());
        }
    };
    match name {
        "remember" => {
            for o in args["observations"].as_array().into_iter().flatten() {
                take(o.get("entity"));
            }
            for r in args["relations"].as_array().into_iter().flatten() {
                take(r.get("from"));
                take(r.get("to"));
            }
            for e in args["entities"].as_array().into_iter().flatten() {
                take(e.get("id"));
            }
        }
        "supersede" => {
            take(
                args["fact_id"]
                    .as_i64()
                    .and_then(|id| fact_node.get(&id))
                    .map(|n| Value::String(n.clone()))
                    .as_ref(),
            );
            take(args.pointer("/relation/from"));
            take(args.pointer("/relation/to"));
        }
        _ => {}
    }
    out
}

fn session_recalls(path: &Path, fact_node: &HashMap<i64, String>) -> Vec<Recall> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return vec![];
    };
    let mut recalls: Vec<Recall> = Vec::new();
    for line in text.lines().filter(|l| l.contains("\"mcp__cairn\"")) {
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let p = &d["payload"];
        if p["type"] != "function_call" {
            continue;
        }
        let Some(t) = d["timestamp"].as_str().and_then(ts) else {
            continue;
        };
        let args: Value =
            serde_json::from_str(p["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
        let name = p["name"].as_str().unwrap_or("");
        if name == "recall" {
            recalls.push(Recall {
                t,
                args,
                gold: BTreeSet::new(),
            });
        } else {
            let ents = written(name, &args, fact_node);
            for r in recalls.iter_mut() {
                r.gold.extend(ents.iter().cloned());
            }
        }
    }
    recalls
}

/// Entity ids shown in a recall result (backticked ids).
fn shown(out: &str) -> BTreeSet<String> {
    out.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

fn main() {
    let mut argv = std::env::args().skip(1);
    let db = argv
        .next()
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CAIRN_DB").map(PathBuf::from))
        .expect("pass graph.db or set CAIRN_DB");
    let sessions = argv
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap()).join(".codex/sessions"));

    let src =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let fact_node: HashMap<i64, String> = src
        .prepare("SELECT id, node_id FROM observations")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let first_fact: i64 = src
        .query_row("SELECT min(created_at) FROM observations", [], |r| r.get(0))
        .unwrap();

    let mut files = Vec::new();
    let mut stack = vec![sessions];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "jsonl") {
                files.push(p);
            }
        }
    }

    let embed = EmbedHandle::load_now();
    let modes: Vec<String> = std::env::var("REPLAY_MODES")
        .unwrap_or_else(|_| "hybrid,keyword,semantic".into())
        .split(',')
        .map(str::to_string)
        .collect();
    // per mode: (cases, any-hit, gold found, gold total, output chars)
    let mut tot: HashMap<String, (usize, usize, usize, usize, usize)> = HashMap::new();
    let (mut skipped_since, mut skipped_no_gold) = (0, 0);
    const KS: [usize; 5] = [1, 3, 6, 12, 25];
    let rank_only = std::env::var_os("REPLAY_RANK").is_some();
    let text_only = std::env::var_os("REPLAY_TEXT").is_some();
    let (mut ranked, mut gold_total, mut at_k, mut mrr) = (0usize, 0usize, [0usize; 5], 0.0f64);
    for f in &files {
        for r in session_recalls(f, &fact_node) {
            if r.t < first_fact {
                continue;
            }
            if r.args.pointer("/filter/since").is_some() {
                skipped_since += 1; // relative to the real clock, can't be replayed
                continue;
            }
            let mut store = Store::as_of(&db, r.t, PathBuf::from("."))
                .unwrap()
                .with_embedder(embed.clone());
            let gold: BTreeSet<String> = r
                .gold
                .iter()
                .filter_map(|g| store.resolve(g).ok().flatten())
                .collect();
            if gold.is_empty() {
                skipped_no_gold += 1;
                continue;
            }
            let q = r.args["query"].as_str().unwrap_or("").trim();
            if text_only
                && (q.is_empty() || store.resolve(q.trim_matches('"')).ok().flatten().is_some())
            {
                continue; // a lookup or a listing, not a search: ranking doesn't apply
            }
            store.embed_pending().unwrap();
            if rank_only {
                // Where do the needed entities land in the ranked seed list (hybrid, top 25)?
                let filter: cairn::search::Filter = r
                    .args
                    .get("filter")
                    .and_then(|f| serde_json::from_value(f.clone()).ok())
                    .unwrap_or_default();
                let q = r.args["query"].as_str().unwrap_or("");
                let Ok(hits) = cairn::search::search(
                    &store,
                    q,
                    &cairn::search::SearchOpts {
                        mode: cairn::search::Mode::Hybrid,
                        limit: 25,
                        filter: &filter,
                        case_sensitive: false,
                    },
                ) else {
                    continue;
                };
                ranked += 1;
                gold_total += gold.len();
                for (i, (id, _)) in hits.seeds.iter().enumerate() {
                    if gold.contains(id) {
                        for (j, k) in KS.iter().enumerate() {
                            if i < *k {
                                at_k[j] += 1;
                            }
                        }
                    }
                }
                if std::env::var_os("REPLAY_SHOW_MISSES").is_some() {
                    let got: BTreeSet<&String> = hits.seeds.iter().map(|(id, _)| id).collect();
                    let miss: Vec<&String> = gold.iter().filter(|g| !got.contains(g)).collect();
                    if !miss.is_empty() {
                        println!(
                            "MISS q={q:?} filter={} -> {miss:?}",
                            r.args
                                .get("filter")
                                .map(|f| f.to_string())
                                .unwrap_or_default()
                        );
                    }
                }
                if let Some(i) = hits.seeds.iter().position(|(id, _)| gold.contains(id)) {
                    mrr += 1.0 / (i + 1) as f64;
                }
                continue;
            }
            for mode in &modes {
                let mut args = r.args.clone();
                args["mode"] = json!(mode);
                for (var, key) in [
                    ("REPLAY_LIMIT", "limit"),
                    ("REPLAY_BUDGET", "budget_tokens"),
                    ("REPLAY_DEPTH", "depth"),
                ] {
                    if let Some(v) = std::env::var(var).ok().and_then(|v| v.parse::<u64>().ok()) {
                        args[key] = json!(v);
                    }
                }
                let out = call_tool(&mut store, "recall", &args).unwrap_or_default();
                let ids = shown(&out);
                let found = gold.iter().filter(|g| ids.contains(*g)).count();
                let e = tot.entry(mode.clone()).or_default();
                e.0 += 1;
                e.1 += (found > 0) as usize;
                e.2 += found;
                e.3 += gold.len();
                e.4 += out.len();
            }
        }
    }
    println!(
        "{} session files; skipped {skipped_since} recalls with `since`, {skipped_no_gold} with no pre-existing written entity",
        files.len()
    );
    if rank_only {
        let r: Vec<String> = KS
            .iter()
            .zip(at_k)
            .map(|(k, n)| format!("R@{k} {:.1}%", 100.0 * n as f64 / gold_total.max(1) as f64))
            .collect();
        println!(
            "{ranked} cases  {}  MRR {:.3}",
            r.join("  "),
            mrr / ranked.max(1) as f64
        );
        return;
    }
    println!("mode      cases  hit@any  entity recall  avg tokens");
    for mode in &modes {
        let (n, hit, found, all, chars) = tot.get(mode).copied().unwrap_or_default();
        let n1 = n.max(1) as f64;
        println!(
            "{mode:<9} {n:>5}  {:>6.1}%  {:>12.1}%  {:>10.0}",
            100.0 * hit as f64 / n1,
            100.0 * found as f64 / all.max(1) as f64,
            chars as f64 / 4.0 / n1
        );
    }
}
