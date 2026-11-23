//! Replay eval: re-run every cairn `recall` found in Codex session logs against the graph
//! as it stood at that moment, and check whether it surfaced the entities the same session
//! went on to write to (remember/supersede). Those writes are the ground truth for "what
//! this task needed"; only entities that already existed at recall time count.
//!
//! By default a recall's ground truth is the writes made before the session's next recall
//! (`REPLAY_GOLD=session` uses every later write in the session, which charges a recall for
//! entities that later, unrelated work touched). With `REPLAY_RANK`, each needed entity is
//! put in one bucket: in the top 25, found but ranked below 25, missed by search but a 1-
//! or 2-hop neighbor of a top-25 result, or not reached at all.
//!
//! Run: cargo run --release --example replay -- [graph.db] [sessions dir]
//! Defaults: $CAIRN_DB and ~/.codex/sessions. Embeddings follow CAIRN_EMBED (default local).
//! `REPLAY_SAMPLE=K` replays only K recalls, spread evenly over time.
//! `REPLAY_SESSIONS=N` replays only N sessions (with gold in this graph), spread evenly over time.

use cairn::embed::{EmbedHandle, Embedder};
use cairn::mcp::call_tool;
use cairn::store::Store;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Every replayed recall rebuilds the graph and re-embeds it; most texts repeat, so
/// remember their vectors (a remote model would otherwise take minutes per recall).
struct Cached {
    inner: std::sync::Arc<dyn Embedder>,
    seen: std::sync::Mutex<HashMap<String, Vec<f32>>>,
}

impl Embedder for Cached {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn embed(&self, texts: &[String]) -> cairn::db::Result<Vec<Vec<f32>>> {
        let miss: Vec<String> = {
            let seen = self.seen.lock().unwrap();
            let mut m: Vec<String> = texts
                .iter()
                .filter(|t| !seen.contains_key(*t))
                .cloned()
                .collect();
            m.dedup();
            m
        };
        if !miss.is_empty() {
            let v = self.inner.embed(&miss)?;
            self.seen.lock().unwrap().extend(miss.into_iter().zip(v));
        }
        let seen = self.seen.lock().unwrap();
        Ok(texts.iter().map(|t| seen[t].clone()).collect())
    }
    fn embed_query(&self, q: &str) -> cairn::db::Result<Vec<f32>> {
        self.inner.embed_query(q)
    }
}

struct Recall {
    t: i64,
    session: usize,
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

fn session_recalls(
    path: &Path,
    fact_node: &HashMap<i64, String>,
    whole_session: bool,
) -> Vec<Recall> {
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
                session: 0,
                args,
                gold: BTreeSet::new(),
            });
        } else {
            let ents = written(name, &args, fact_node);
            let n = if whole_session { recalls.len() } else { 1 };
            for r in recalls.iter_mut().rev().take(n) {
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

/// Entities one relation away from any of `ids`, excluding `ids` themselves.
fn neighbors<'a>(store: &Store, ids: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    let ids: BTreeSet<&str> = ids.collect();
    let mut stmt = store
        .conn
        .prepare_cached(
            "SELECT dst FROM edges WHERE src = ?1 AND valid_to IS NULL
             UNION SELECT src FROM edges WHERE dst = ?1 AND valid_to IS NULL",
        )
        .unwrap();
    let mut out = BTreeSet::new();
    for id in &ids {
        for n in stmt.query_map([id], |r| r.get::<_, String>(0)).unwrap() {
            let n = n.unwrap();
            if !ids.contains(n.as_str()) {
                out.insert(n);
            }
        }
    }
    out
}

fn progress(done: usize, total: usize, started: std::time::Instant) {
    const W: usize = 30;
    let filled = W * done / total.max(1);
    let secs = started.elapsed().as_secs();
    let eta = if done > 0 {
        format!("{}s left", secs * (total - done) as u64 / done as u64)
    } else {
        "…".into()
    };
    eprint!(
        "\r\x1b[K[{}{}] {done}/{total}  {secs}s, {eta}",
        "#".repeat(filled),
        "-".repeat(W - filled)
    );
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

    // A model that failed to load would silently score as keyword-only search.
    let embed = match cairn::embed::from_env().expect("embedder failed to load") {
        Some(e) => EmbedHandle::ready(std::sync::Arc::new(Cached {
            inner: e,
            seen: Default::default(),
        })),
        None => EmbedHandle::off(),
    };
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
    let whole_session = std::env::var("REPLAY_GOLD").is_ok_and(|v| v == "session");
    // Needed entities per bucket: top 25, ranked out, 1 hop, 2 hops, unreached.
    const BUCKETS: [&str; 5] = ["top 25", "ranked out", "1 hop", "2 hops", "unreached"];
    let mut buckets = [0usize; 5];
    let text_only = std::env::var_os("REPLAY_TEXT").is_some();
    let (mut ranked, mut gold_total, mut at_k, mut mrr) = (0usize, 0usize, [0usize; 5], 0.0f64);
    let mut cases: Vec<Recall> = Vec::new();
    let known: BTreeSet<String> = src
        .prepare("SELECT id FROM nodes UNION SELECT alias FROM aliases")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut by_session: Vec<Vec<Recall>> = files
        .iter()
        .map(|f| session_recalls(f, &fact_node, whole_session))
        .filter(|rs| {
            rs.iter()
                .any(|r| r.t >= first_fact && r.gold.iter().any(|g| known.contains(g)))
        })
        .collect();
    by_session.sort_by_key(|rs| rs[0].t);
    if let Some(n) = std::env::var("REPLAY_SESSIONS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0 && n < by_session.len())
    {
        let len = by_session.len();
        by_session = (0..n)
            .map(|i| std::mem::take(&mut by_session[i * len / n]))
            .collect();
        println!("sessions: {n} of {len} with gold in this graph");
    }
    for (si, rs) in by_session.into_iter().enumerate() {
        for mut r in rs {
            r.session = si;
            if r.t < first_fact {
                continue;
            }
            if r.args.pointer("/filter/since").is_some() {
                skipped_since += 1; // relative to the real clock, can't be replayed
                continue;
            }
            cases.push(r);
        }
    }
    cases.sort_by_key(|r| r.t);
    let all_cases = cases.len();
    // REPLAY_SAMPLE=K keeps K recalls spread evenly over time, so a run is cheap but
    // still covers the whole history (and is the same K on every run).
    if let Some(k) = std::env::var("REPLAY_SAMPLE")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&k| k > 0 && k < cases.len())
    {
        let n = cases.len();
        let keep: Vec<usize> = (0..k).map(|i| i * n / k).collect();
        cases = cases
            .into_iter()
            .enumerate()
            .filter(|(i, _)| keep.binary_search(i).is_ok())
            .map(|(_, r)| r)
            .collect();
    }
    let total = cases.len();
    let started = std::time::Instant::now();
    {
        for (done, r) in cases.into_iter().enumerate() {
            progress(done, total, started);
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
                let got: BTreeSet<&String> = hits.seeds.iter().map(|(id, _)| id).collect();
                let hop1 = neighbors(&store, got.iter().map(|s| s.as_str()));
                let hop2 = neighbors(&store, hop1.iter().map(String::as_str));
                let mut miss = Vec::new();
                for g in &gold {
                    let b = if got.contains(g) {
                        0
                    } else if hits.via.contains_key(g) {
                        1
                    } else if hop1.contains(g) {
                        2
                    } else if hop2.contains(g) {
                        3
                    } else {
                        4
                    };
                    buckets[b] += 1;
                    if b > 0 {
                        let via = hits.via.get(g).map(|v| v.join("+")).unwrap_or_default();
                        miss.push(format!(
                            "{g} [{}{}{via}]",
                            BUCKETS[b],
                            if via.is_empty() { "" } else { ", via " }
                        ));
                    }
                }
                if std::env::var_os("REPLAY_SHOW_MISSES").is_some() && !miss.is_empty() {
                    println!(
                        "MISS q={q:?} filter={} -> {}",
                        r.args
                            .get("filter")
                            .map(|f| f.to_string())
                            .unwrap_or_default(),
                        miss.join(", ")
                    );
                }
                let first = hits.seeds.iter().position(|(id, _)| gold.contains(id));
                if std::env::var_os("REPLAY_SHOW_TOP").is_some() && first.is_none_or(|i| i >= 6) {
                    let top: Vec<String> = hits
                        .seeds
                        .iter()
                        .take(6)
                        .map(|(id, s)| {
                            let via = hits.via.get(id).map(|v| v.join("+")).unwrap_or_default();
                            format!("{id} {s:.3} [{via}]")
                        })
                        .collect();
                    let at = first.map_or("not in top 25".into(), |i| format!("rank {}", i + 1));
                    println!("TOP q={q:?} gold {gold:?} {at}\n    {}", top.join("\n    "));
                }
                if let Some(i) = first {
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
    progress(total, total, started);
    eprintln!();
    println!("replayed {total} of {all_cases} recalls");
    println!(
        "{} session files; gold = writes {}; skipped {skipped_since} recalls with `since`, {skipped_no_gold} with no pre-existing written entity",
        files.len(),
        if whole_session {
            "for the rest of the session"
        } else {
            "before the next recall"
        }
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
        let b: Vec<String> = BUCKETS
            .iter()
            .zip(buckets)
            .map(|(name, n)| format!("{name} {:.1}%", 100.0 * n as f64 / gold_total.max(1) as f64))
            .collect();
        println!("needed entities: {}", b.join("  "));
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
