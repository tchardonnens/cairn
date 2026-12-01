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
//! Results are split into `exact_lookup`, `filter_listing`, and `free_text` calls.
//! `REPLAY_TEXT=1` is kept as an alias for `REPLAY_CATEGORY=free_text`. With `REPLAY_RANK`,
//! `REPLAY_NEGATIVES=path.jsonl` writes top wrong search candidates for reranker work. Gold is
//! a next-write proxy from agent sessions, not human-judged relevance.

use cairn::embed::{EmbedHandle, Embedder};
use cairn::mcp::call_tool;
use cairn::store::Store;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufWriter, Write};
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

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Category {
    Lookup,
    Listing,
    Search,
}

impl Category {
    const ALL: [Self; 3] = [Self::Lookup, Self::Listing, Self::Search];

    fn as_str(self) -> &'static str {
        match self {
            Self::Lookup => "exact_lookup",
            Self::Listing => "filter_listing",
            Self::Search => "free_text",
        }
    }
}

fn category(query: &str, resolves_directly: bool, exact_mode: bool) -> Category {
    if query.is_empty() {
        Category::Listing
    } else if resolves_directly && !query.contains(char::is_whitespace) && !exact_mode {
        Category::Lookup
    } else {
        Category::Search
    }
}

fn parse_category_filter(value: &str) -> Result<Category, String> {
    Category::ALL
        .into_iter()
        .find(|category| category.as_str() == value)
        .ok_or_else(|| {
            format!(
                "invalid REPLAY_CATEGORY {value:?}; expected one of: exact_lookup, filter_listing, free_text"
            )
        })
}

fn replay_query(args: &Value) -> Result<&str, ()> {
    match args.get("query") {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(query)) => Ok(query.trim()),
        Some(_) => Err(()),
    }
}

fn lookup_reference(query: &str) -> &str {
    query.trim_matches('"')
}

#[derive(Default)]
struct RecallStats {
    cases: usize,
    any_hit: usize,
    gold_found: usize,
    gold_total: usize,
    output_chars: usize,
}

#[derive(Default)]
struct RankStats {
    cases: usize,
    gold_total: usize,
    at_k: [usize; 5],
    success_at_k: [usize; 3],
    mrr: f64,
    buckets: [usize; 5],
    render_checks: usize,
    first_relevant_rendered: usize,
}

impl RankStats {
    fn record_ranking(
        &mut self,
        seeds: &[(String, f64)],
        gold: &BTreeSet<String>,
    ) -> Option<usize> {
        const RECALL_KS: [usize; 5] = [1, 3, 6, 12, 25];
        const SUCCESS_KS: [usize; 3] = [1, 3, 6];

        self.cases += 1;
        self.gold_total += gold.len();
        for (rank, (id, _)) in seeds.iter().enumerate() {
            if gold.contains(id) {
                for (i, k) in RECALL_KS.iter().enumerate() {
                    self.at_k[i] += (rank < *k) as usize;
                }
            }
        }
        let first = seeds.iter().position(|(id, _)| gold.contains(id));
        for (i, k) in SUCCESS_KS.iter().enumerate() {
            self.success_at_k[i] += first.is_some_and(|rank| rank < *k) as usize;
        }
        if let Some(rank) = first {
            self.mrr += 1.0 / (rank + 1) as f64;
        }
        first
    }

    fn record_render(&mut self, rendered: bool) {
        self.render_checks += 1;
        self.first_relevant_rendered += rendered as usize;
    }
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

/// Entity ids that received a full recall block, excluding relation mentions and overflow index rows.
fn rendered_blocks(out: &str) -> BTreeSet<String> {
    out.lines()
        .filter(|line| line.starts_with("### ") || line.starts_with("#### "))
        .filter_map(|line| line.split('`').nth(1))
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
    let category_filter = match std::env::var("REPLAY_CATEGORY") {
        Ok(value) => {
            Some(parse_category_filter(&value).unwrap_or_else(|message| panic!("{message}")))
        }
        Err(std::env::VarError::NotPresent) if std::env::var_os("REPLAY_TEXT").is_some() => {
            Some(Category::Search)
        }
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => panic!(
            "invalid REPLAY_CATEGORY: value is not valid UTF-8; expected one of: exact_lookup, filter_listing, free_text"
        ),
    };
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

    files.sort();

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
    // Keep the legacy aggregate while making category-specific results the default view.
    let mut tot: HashMap<String, RecallStats> = HashMap::new();
    let mut by_category: BTreeMap<(Category, String), RecallStats> = BTreeMap::new();
    let (mut skipped_since, mut skipped_no_gold, mut skipped_malformed) = (0, 0, 0);
    const KS: [usize; 5] = [1, 3, 6, 12, 25];
    let rank_only = std::env::var_os("REPLAY_RANK").is_some();
    let whole_session = std::env::var("REPLAY_GOLD").is_ok_and(|v| v == "session");
    // Needed entities per bucket: top 25, ranked out, 1 hop, 2 hops, unreached.
    const BUCKETS: [&str; 5] = ["top 25", "ranked out", "1 hop", "2 hops", "unreached"];
    let mut rank_total = RankStats::default();
    let mut rank_stats: BTreeMap<Category, RankStats> = BTreeMap::new();
    let mut negatives = std::env::var_os("REPLAY_NEGATIVES").map(|path| {
        BufWriter::new(std::fs::File::create(path).expect("create REPLAY_NEGATIVES file"))
    });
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
            let Ok(q) = replay_query(&r.args) else {
                skipped_malformed += 1;
                continue;
            };
            let category = category(
                q,
                !q.is_empty() && store.resolve(lookup_reference(q)).ok().flatten().is_some(),
                r.args["mode"] == "exact",
            );
            if category_filter.is_some_and(|wanted| wanted != category) {
                continue;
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
                let stats = rank_stats.entry(category).or_default();
                let first = stats.record_ranking(&hits.seeds, &gold);
                rank_total.record_ranking(&hits.seeds, &gold);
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
                    stats.buckets[b] += 1;
                    rank_total.buckets[b] += 1;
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
                if category == Category::Search
                    && let Some(writer) = negatives.as_mut()
                {
                    let mut channel_ranks: HashMap<&str, HashMap<String, usize>> = HashMap::new();
                    for (name, mode) in [
                        ("exact", cairn::search::Mode::Exact),
                        ("keyword", cairn::search::Mode::Keyword),
                        ("semantic", cairn::search::Mode::Semantic),
                    ] {
                        if let Ok(channel_hits) = cairn::search::search(
                            &store,
                            q,
                            &cairn::search::SearchOpts {
                                mode,
                                limit: 25,
                                filter: &filter,
                                case_sensitive: false,
                            },
                        ) {
                            channel_ranks.insert(
                                name,
                                channel_hits
                                    .seeds
                                    .into_iter()
                                    .enumerate()
                                    .map(|(rank, (id, _))| (id, rank + 1))
                                    .collect(),
                            );
                        }
                    }
                    let candidates: Vec<Value> = hits
                        .seeds
                        .iter()
                        .enumerate()
                        .map(|(rank, (id, score))| {
                            let ranks: serde_json::Map<String, Value> = channel_ranks
                                .iter()
                                .filter_map(|(channel, ranks)| {
                                    ranks.get(id).map(|rank| ((*channel).into(), json!(rank)))
                                })
                                .collect();
                            json!({
                                "rank": rank + 1,
                                "id": id,
                                "score": score,
                                "via": hits.via.get(id).cloned().unwrap_or_default(),
                                "channel_ranks": ranks,
                                "context": candidate_context(
                                    &store,
                                    id,
                                    hits.matched.get(id).map(Vec::as_slice).unwrap_or(&[]),
                                ),
                                "relevant": gold.contains(id),
                            })
                        })
                        .collect();
                    serde_json::to_writer(
                        &mut *writer,
                        &json!({
                            "schema_version": 2,
                            "category": category.as_str(),
                            "timestamp": r.t,
                            "session": r.session,
                            "query": q,
                            "filter": r.args.get("filter").cloned().unwrap_or(json!({})),
                            "gold": gold,
                            "first_gold_rank": first.map(|i| i + 1),
                            "candidates": candidates,
                        }),
                    )
                    .unwrap();
                    writeln!(writer).unwrap();
                }
                if let Some(rank) = first {
                    let first_relevant = &hits.seeds[rank].0;
                    let mut render_args = r.args.clone();
                    {
                        let options = render_args
                            .as_object_mut()
                            .expect("recorded recall arguments must be an object");
                        options.insert("mode".into(), json!("hybrid"));
                        for option in ["limit", "depth", "budget_tokens", "case_sensitive"] {
                            options.remove(option);
                        }
                    }
                    let rendered = call_tool(&mut store, "recall", &render_args)
                        .is_ok_and(|out| rendered_blocks(&out).contains(first_relevant));
                    stats.record_render(rendered);
                    rank_total.record_render(rendered);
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
                for e in [
                    tot.entry(mode.clone()).or_default(),
                    by_category.entry((category, mode.clone())).or_default(),
                ] {
                    e.cases += 1;
                    e.any_hit += (found > 0) as usize;
                    e.gold_found += found;
                    e.gold_total += gold.len();
                    e.output_chars += out.len();
                }
            }
        }
    }
    progress(total, total, started);
    eprintln!();
    println!("replayed {total} of {all_cases} recalls");
    println!(
        "{} session files; gold = writes {}; skipped {skipped_since} recalls with `since`, {skipped_no_gold} with no pre-existing written entity, {skipped_malformed} with malformed query",
        files.len(),
        if whole_session {
            "for the rest of the session"
        } else {
            "before the next recall"
        }
    );
    println!("gold labels are a next-write proxy, not human-judged relevance");
    if rank_only {
        flush_negatives(negatives.as_mut()).expect("flush REPLAY_NEGATIVES file");
        let recall: Vec<String> = KS
            .iter()
            .zip(rank_total.at_k)
            .map(|(k, n)| {
                format!(
                    "R@{k} {:.1}%",
                    100.0 * n as f64 / rank_total.gold_total.max(1) as f64
                )
            })
            .collect();
        println!(
            "{} cases  {}  MRR {:.3}",
            rank_total.cases,
            recall.join("  "),
            rank_total.mrr / rank_total.cases.max(1) as f64
        );
        print_rank_semantics(&rank_total);
        let buckets: Vec<String> = BUCKETS
            .iter()
            .zip(rank_total.buckets)
            .map(|(name, n)| {
                format!(
                    "{name} {:.1}%",
                    100.0 * n as f64 / rank_total.gold_total.max(1) as f64
                )
            })
            .collect();
        println!("needed entities: {}", buckets.join("  "));
        for category in Category::ALL {
            let Some(stats) = rank_category_stats(&rank_stats, category) else {
                continue;
            };
            let recall: Vec<String> = KS
                .iter()
                .zip(stats.at_k)
                .map(|(k, n)| {
                    format!(
                        "R@{k} {:.1}%",
                        100.0 * n as f64 / stats.gold_total.max(1) as f64
                    )
                })
                .collect();
            println!(
                "{}: {} cases  {}  MRR {:.3}",
                category.as_str(),
                stats.cases,
                recall.join("  "),
                stats.mrr / stats.cases.max(1) as f64
            );
            print_rank_semantics(stats);
            let buckets: Vec<String> = BUCKETS
                .iter()
                .zip(stats.buckets)
                .map(|(name, n)| {
                    format!(
                        "{name} {:.1}%",
                        100.0 * n as f64 / stats.gold_total.max(1) as f64
                    )
                })
                .collect();
            println!(
                "{} needed entities: {}",
                category.as_str(),
                buckets.join("  ")
            );
        }
        return;
    }
    print_recall_stats(None, &modes, |mode| tot.get(mode));
    for category in Category::ALL {
        if !has_recall_category(&by_category, category) {
            continue;
        }
        print_recall_stats(Some(category.as_str()), &modes, |mode| {
            by_category.get(&(category, mode.to_string()))
        });
    }
}

fn flush_negatives(writer: Option<&mut impl Write>) -> std::io::Result<()> {
    writer.map_or(Ok(()), Write::flush)
}

fn rank_category_stats(
    stats: &BTreeMap<Category, RankStats>,
    category: Category,
) -> Option<&RankStats> {
    stats.get(&category).filter(|stats| stats.cases > 0)
}

fn has_recall_category(
    stats: &BTreeMap<(Category, String), RecallStats>,
    category: Category,
) -> bool {
    stats
        .iter()
        .any(|((found, _), stats)| *found == category && stats.cases > 0)
}

fn candidate_context(store: &Store, id: &str, matched: &[i64]) -> Value {
    use rusqlite::OptionalExtension as _;

    let node: Option<(String, String, Option<String>, i64, i64)> = store
        .conn
        .prepare_cached(
            "SELECT name, type, summary, updated_at,
                    (SELECT count(*) FROM observations o WHERE o.node_id = nodes.id AND o.valid_to IS NULL)
             FROM nodes WHERE id = ?1",
        )
        .unwrap()
        .query_row([id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })
        .optional()
        .unwrap();
    let Some((name, kind, summary, updated_at, fact_count)) = node else {
        return json!({});
    };

    let mut facts = Vec::new();
    let mut seen = BTreeSet::new();
    let mut by_id = store
        .conn
        .prepare_cached(
            "SELECT text, source, created_at FROM observations
             WHERE id = ?1 AND node_id = ?2 AND valid_to IS NULL",
        )
        .unwrap();
    for fact_id in matched.iter().take(4) {
        if let Some((text, source, created_at)) = by_id
            .query_row(rusqlite::params![fact_id, id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .optional()
            .unwrap()
        {
            seen.insert(*fact_id);
            facts.push(json!({"id": fact_id, "text": text, "source": source, "created_at": created_at, "matched": true}));
        }
    }
    if facts.len() < 4 {
        let recent = store
            .conn
            .prepare_cached(
                "SELECT id, text, source, created_at FROM observations
                 WHERE node_id = ?1 AND valid_to IS NULL ORDER BY created_at DESC, id DESC LIMIT 8",
            )
            .unwrap()
            .query_map([id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        for (fact_id, text, source, created_at) in recent {
            if seen.insert(fact_id) {
                facts.push(json!({"id": fact_id, "text": text, "source": source, "created_at": created_at, "matched": false}));
                if facts.len() == 4 {
                    break;
                }
            }
        }
    }
    json!({
        "name": name,
        "type": kind,
        "summary": summary,
        "updated_at": updated_at,
        "fact_count": fact_count,
        "facts": facts,
    })
}

fn print_rank_semantics(stats: &RankStats) {
    const SUCCESS_KS: [usize; 3] = [1, 3, 6];
    let success: Vec<String> = SUCCESS_KS
        .iter()
        .zip(stats.success_at_k)
        .map(|(k, n)| {
            format!(
                "Success@{k} {:.1}%",
                100.0 * n as f64 / stats.cases.max(1) as f64
            )
        })
        .collect();
    println!("query success: {}", success.join("  "));
    println!(
        "entity R@1 ceiling {:.1}% ({} rank-1 slots / {} next-write gold entities)",
        100.0 * stats.cases as f64 / stats.gold_total.max(1) as f64,
        stats.cases,
        stats.gold_total
    );
    println!(
        "first relevant entity rendered as a full block with default recall options: {:.1}% ({}/{} queries with a top-25 relevant candidate)",
        100.0 * stats.first_relevant_rendered as f64 / stats.render_checks.max(1) as f64,
        stats.first_relevant_rendered,
        stats.render_checks
    );
}

fn print_recall_stats<'a>(
    category: Option<&str>,
    modes: &[String],
    get: impl Fn(&str) -> Option<&'a RecallStats>,
) {
    match category {
        None => println!("mode      cases  hit@any  entity recall  avg tokens"),
        Some(category) => {
            println!("{category}");
            println!("category/mode            cases  hit@any  entity recall  avg tokens");
        }
    }
    for mode in modes {
        let (n, any_hit, gold_found, gold_total, output_chars) = get(mode)
            .map(|stats| {
                (
                    stats.cases,
                    stats.any_hit,
                    stats.gold_found,
                    stats.gold_total,
                    stats.output_chars,
                )
            })
            .unwrap_or_default();
        let n1 = n.max(1) as f64;
        if let Some(category) = category {
            println!(
                "{category}/{mode:<15} {n:>5}  {:>6.1}%  {:>12.1}%  {:>10.0}",
                100.0 * any_hit as f64 / n1,
                100.0 * gold_found as f64 / gold_total.max(1) as f64,
                output_chars as f64 / 4.0 / n1
            );
        } else {
            println!(
                "{mode:<9} {n:>5}  {:>6.1}%  {:>12.1}%  {:>10.0}",
                100.0 * any_hit as f64 / n1,
                100.0 * gold_found as f64 / gold_total.max(1) as f64,
                output_chars as f64 / 4.0 / n1
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_replay_categories() {
        assert_eq!(category("", false, false), Category::Listing);
        assert_eq!(category("project:cairn", true, false), Category::Lookup);
        assert_eq!(category("Cairn project", true, false), Category::Search);
        assert_eq!(category("project:cairn", true, true), Category::Search);
        assert_eq!(
            category("cairn ranking quality", false, false),
            Category::Search
        );
        assert_eq!(replay_query(&json!({"filter": {"type": "focus"}})), Ok(""));
        assert_eq!(replay_query(&json!({"query": 3})), Err(()));
        let padded = json!({"query": " project:cairn "});
        let padded = replay_query(&padded).unwrap();
        assert_eq!(padded, "project:cairn");
        assert_eq!(category(padded, true, false), Category::Lookup);
        let whitespace = json!({"query": "  "});
        let whitespace = replay_query(&whitespace).unwrap();
        assert_eq!(whitespace, "");
        assert_eq!(category(whitespace, false, false), Category::Listing);
        assert_eq!(lookup_reference("\"project:cairn\""), "project:cairn");
        assert_eq!(lookup_reference("\"\"project:cairn\"\""), "project:cairn");
        assert_eq!(parse_category_filter("exact_lookup"), Ok(Category::Lookup));
        assert_eq!(
            parse_category_filter("filter_listing"),
            Ok(Category::Listing)
        );
        assert_eq!(parse_category_filter("free_text"), Ok(Category::Search));
        assert_eq!(
            parse_category_filter("search"),
            Err("invalid REPLAY_CATEGORY \"search\"; expected one of: exact_lookup, filter_listing, free_text".into())
        );
    }

    #[test]
    fn surfaces_negative_export_flush_errors() {
        struct FailingWriter;
        impl Write for FailingWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("disk full"))
            }
        }

        let error = flush_negatives(Some(&mut FailingWriter)).unwrap_err();
        assert_eq!(error.to_string(), "disk full");
    }

    #[test]
    fn omits_categories_without_cases() {
        let mut rank = BTreeMap::new();
        rank.insert(Category::Search, RankStats::default());
        assert!(rank_category_stats(&rank, Category::Search).is_none());
        rank.get_mut(&Category::Search).unwrap().cases = 1;
        assert!(rank_category_stats(&rank, Category::Search).is_some());

        let mut recall = BTreeMap::new();
        recall.insert((Category::Search, "hybrid".into()), RecallStats::default());
        assert!(!has_recall_category(&recall, Category::Search));
        recall
            .get_mut(&(Category::Search, "hybrid".into()))
            .unwrap()
            .cases = 1;
        assert!(has_recall_category(&recall, Category::Search));
    }

    #[test]
    fn reports_query_success_separately_from_entity_recall() {
        let gold = BTreeSet::from(["a".to_string(), "b".to_string()]);
        let seeds = vec![
            ("x".to_string(), 3.0),
            ("a".to_string(), 2.0),
            ("b".to_string(), 1.0),
        ];
        let mut stats = RankStats::default();

        assert_eq!(stats.record_ranking(&seeds, &gold), Some(1));
        assert_eq!(stats.cases, 1);
        assert_eq!(stats.gold_total, 2);
        assert_eq!(stats.at_k, [0, 2, 2, 2, 2]);
        assert_eq!(stats.success_at_k, [0, 1, 1]);
        assert_eq!(stats.mrr, 0.5);
    }

    #[test]
    fn distinguishes_rendered_blocks_from_mentions_and_overflow_index_rows() {
        let out = "### Alpha `project:alpha` · project\n\
                   → depends_on → Beta `project:beta`\n\
                   Also matching (recall by id for facts):\n\
                   - Gamma `project:gamma` · project";

        assert_eq!(
            rendered_blocks(out),
            BTreeSet::from(["project:alpha".into()])
        );
        assert_eq!(
            shown(out),
            BTreeSet::from([
                "project:alpha".into(),
                "project:beta".into(),
                "project:gamma".into(),
            ])
        );
    }

    #[test]
    fn records_default_budget_rendering_only_when_a_relevant_candidate_exists() {
        let mut stats = RankStats::default();
        stats.record_render(true);
        stats.record_render(false);

        assert_eq!(stats.render_checks, 2);
        assert_eq!(stats.first_relevant_rendered, 1);
    }
}
