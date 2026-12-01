//! Hybrid retrieval: exact, keyword and semantic channels, restricted by metadata
//! filters and merged with weighted reciprocal-rank fusion (RRF).
//!
//! Channels return ranked lists of *rows* (entity descriptions and facts, in the FTS
//! rowid scheme). Fusion happens at the *entity* level: each channel contributes
//! `weight / (K + rank)` for the first position at which an entity appears in it.
//! RRF needs no score calibration between bm25, Hamming/cosine and literal matches,
//! which is why it is the standard way to combine heterogeneous retrievers.

use crate::db::Result;
use crate::index;
use crate::store::Store;
use crate::util::{osa_distance, parse_since, quote_phrase, quote_terms, slug_id, slug_rel, terms};
use rusqlite::{OptionalExtension, ToSql, params_from_iter};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

/// Above this many matches, a keyword query ranks only the newest rows (bm25 scores
/// every match before applying LIMIT, so exhaustive ranking would be the bottleneck).
const COMMON: i64 = 2000;
const RRF_K: f64 = 10.0;
/// Entity filters admitting at most this many entities get their facts precomputed.
const SELECTIVE_NODES: usize = 5000;

const W_EXACT_ID: f64 = 10.0;
const W_SUBSTRING: f64 = 1.5;
const W_KEYWORD_ALL: f64 = 1.2;
const W_KEYWORD_ANY: f64 = 0.7;
const W_SEMANTIC: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// All channels fused (default).
    #[default]
    Hybrid,
    /// Literal only: id/alias equality and exact substring matches.
    Exact,
    /// Words only: bm25 with typo correction, plus id/alias lookup.
    Keyword,
    /// Meaning only: embedding similarity, plus id/alias lookup.
    Semantic,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(untagged)]
pub enum OneOrMany {
    #[default]
    None,
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn values(&self) -> Vec<String> {
        match self {
            OneOrMany::None => vec![],
            OneOrMany::One(s) => vec![s.clone()],
            OneOrMany::Many(v) => v.clone(),
        }
    }
}

/// Metadata constraints applied to every channel (and usable without a query).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Filter {
    /// Entity type(s), e.g. "service" or ["service", "database"].
    #[serde(rename = "type", default)]
    pub types: OneOrMany,
    /// Id prefix: "svc" (means "svc:"), or any literal prefix like "mod:billing/".
    pub namespace: Option<String>,
    /// Facts whose source starts with this path or URL prefix, e.g. "src/auth/".
    pub source: Option<String>,
    /// Only this entity and its direct neighbors.
    pub related_to: Option<String>,
    /// Changed since: "30m", "12h", "7d", "2w", "2026-10-01", or unix seconds.
    pub since: Option<String>,
    /// Only facts flagged stale (true) or not stale (false).
    pub stale: Option<bool>,
    pub pinned: Option<bool>,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.types.values().is_empty()
            && self.namespace.is_none()
            && self.source.is_none()
            && self.related_to.is_none()
            && self.since.is_none()
            && self.stale.is_none()
            && self.pinned.is_none()
    }

    /// Filters that apply to facts rather than entities.
    pub fn has_fact_filter(&self) -> bool {
        self.source.is_some() || self.stale.is_some()
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        let t = self.types.values();
        if !t.is_empty() {
            parts.push(format!("type={}", t.join("|")));
        }
        for (k, v) in [
            ("namespace", &self.namespace),
            ("source", &self.source),
            ("related_to", &self.related_to),
            ("since", &self.since),
        ] {
            if let Some(v) = v {
                parts.push(format!("{k}={v}"));
            }
        }
        if let Some(s) = self.stale {
            parts.push(format!("stale={s}"));
        }
        if let Some(p) = self.pinned {
            parts.push(format!("pinned={p}"));
        }
        parts.join(", ")
    }
}

/// What a filter admits, computed once per search (only when there is a query).
pub struct Allowed {
    /// Entity-level constraint: admitted `nodes.rowid`s and ids. `None` = every entity.
    nodes: Option<(HashSet<i64>, HashSet<String>)>,
    /// Fact-level constraint (source, stale, since): admitted facts per entity, newest first.
    pub facts: Option<HashMap<String, Vec<i64>>>,
    fact_ids: HashSet<i64>,
    /// `nodes.rowid`s that have at least one admitted fact.
    fact_node_rowids: HashSet<i64>,
    /// With source/stale filters, an entity qualifies only through matching facts.
    entity_needs_fact: bool,
    /// `fact_ids` lists every admitted fact (so fact rows are decidable without the database).
    fact_rows_exact: bool,
}

impl Allowed {
    /// Exact check for a row whose entity is known.
    pub fn admits(&self, rowid: i64, node: &str) -> bool {
        if rowid % 2 == 0 {
            let r = rowid / 2;
            self.nodes.as_ref().is_none_or(|(rs, _)| rs.contains(&r))
                && (!self.entity_needs_fact || self.fact_node_rowids.contains(&r))
        } else {
            self.nodes
                .as_ref()
                .is_none_or(|(_, ids)| ids.contains(node))
                && self
                    .facts
                    .as_ref()
                    .is_none_or(|_| self.fact_ids.contains(&((rowid - 1) / 2)))
        }
    }

    /// Check usable without the database (inside the vector scan). For fact rows under a
    /// purely entity-level filter it can't decide and says yes; fusion re-checks exactly.
    pub fn maybe_admits(&self, rowid: i64) -> bool {
        if rowid % 2 == 0 {
            let r = rowid / 2;
            self.nodes.as_ref().is_none_or(|(rs, _)| rs.contains(&r))
                && (!self.entity_needs_fact || self.fact_node_rowids.contains(&r))
        } else if self.facts.is_some() || self.fact_rows_exact {
            self.fact_ids.contains(&((rowid - 1) / 2))
        } else {
            true
        }
    }

    /// True when `maybe_admits` is exact, so candidates can be filtered for free.
    pub fn exact_without_db(&self) -> bool {
        self.nodes.is_none() || self.facts.is_some() || self.fact_rows_exact
    }
}

/// SQL condition fragments with their bound parameters.
type Conditions = (Vec<String>, Vec<Box<dyn ToSql>>);
/// Entity ids in order, with the matching fact ids per entity.
type Listing = (Vec<String>, HashMap<String, Vec<i64>>);

/// SQL conditions on `nodes n` for the entity-level part of a filter.
fn node_conditions(store: &Store, f: &Filter) -> Result<Conditions> {
    let mut conds: Vec<String> = Vec::new();
    let mut args: Vec<Box<dyn ToSql>> = Vec::new();
    let types: Vec<String> = f
        .types
        .values()
        .iter()
        .map(|t| slug_rel(t))
        .filter(|t| !t.is_empty())
        .collect();
    if !types.is_empty() {
        conds.push(format!("n.type IN ({})", vec!["?"; types.len()].join(",")));
        args.extend(types.into_iter().map(|t| Box::new(t) as Box<dyn ToSql>));
    }
    if let Some(ns) = f
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let ns = slug_id(ns);
        let prefix = if ns.contains([':', '/']) {
            ns
        } else {
            format!("{ns}:")
        };
        // A primary-key range instead of LIKE: uses the index, nothing to escape.
        conds.push("n.id >= ? AND n.id < ?".into());
        args.push(Box::new(format!("{prefix}\u{10FFFF}")));
        args.insert(args.len() - 1, Box::new(prefix));
    }
    if let Some(p) = f.pinned {
        conds.push("n.pinned = ?".into());
        args.push(Box::new(p as i64));
    }
    if let Some(r) = &f.related_to {
        let id = store
            .resolve(r)?
            .ok_or_else(|| format!("filter related_to: unknown entity `{r}`"))?;
        conds.push(
            "(n.id = ? OR n.id IN (SELECT dst FROM edges WHERE src = ? AND valid_to IS NULL
                                   UNION SELECT src FROM edges WHERE dst = ? AND valid_to IS NULL))"
                .into(),
        );
        for _ in 0..3 {
            args.push(Box::new(id.clone()));
        }
    }
    Ok((conds, args))
}

/// SQL conditions on `observations o` for the fact-level part of a filter.
fn fact_conditions(f: &Filter, since: Option<i64>) -> Conditions {
    let mut conds: Vec<String> = Vec::new();
    let mut args: Vec<Box<dyn ToSql>> = Vec::new();
    if let Some(src) = f.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        // One indexed range: repo paths on `source_path`, URLs on the raw `source`.
        let (col, p) = if src.contains("://") {
            ("o.source", src.to_string())
        } else {
            ("o.source_path", src.trim_start_matches("./").to_string())
        };
        conds.push(format!("{col} IS NOT NULL AND {col} >= ? AND {col} < ?"));
        args.push(Box::new(p.clone()));
        args.push(Box::new(format!("{p}\u{10FFFF}")));
    }
    if let Some(st) = f.stale {
        conds.push("o.stale = ?".into());
        args.push(Box::new(st as i64));
    }
    if let Some(t) = since {
        conds.push("o.created_at >= ?".into());
        args.push(Box::new(t));
    }
    (conds, args)
}

fn parse_filter_since(f: &Filter) -> Result<Option<i64>> {
    match &f.since {
        Some(s) => Ok(Some(parse_since(s).ok_or_else(|| {
            format!("filter since: can't parse `{s}` (use 7d, 12h, 2026-10-01…)")
        })?)),
        None => Ok(None),
    }
}

/// Facts passing the fact-level filter, restricted to entities passing the entity-level one.
fn query_facts(
    store: &Store,
    node_conds: &[String],
    node_args: &[Box<dyn ToSql>],
    fact_conds: &[String],
    fact_args: &[Box<dyn ToSql>],
    limit: Option<usize>,
) -> Result<Vec<(i64, String, i64)>> {
    let mut sql = String::from(
        "SELECT o.id, o.node_id, n.rowid FROM observations o JOIN nodes n ON n.id = o.node_id WHERE o.valid_to IS NULL",
    );
    for c in fact_conds {
        sql.push_str(" AND ");
        sql.push_str(c);
    }
    if !node_conds.is_empty() {
        sql.push_str(&format!(
            " AND o.node_id IN (SELECT n.id FROM nodes n WHERE {})",
            node_conds.join(" AND ")
        ));
    }
    sql.push_str(" ORDER BY o.created_at DESC, o.id DESC");
    if let Some(l) = limit {
        sql.push_str(&format!(" LIMIT {l}"));
    }
    let args: Vec<&dyn ToSql> = fact_args
        .iter()
        .chain(node_args.iter())
        .map(|b| b.as_ref())
        .collect();
    let mut stmt = store.conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Metadata search with no query: one indexed, LIMITed query, nothing materialized.
pub fn list(store: &Store, f: &Filter, limit: usize) -> Result<Listing> {
    let since = parse_filter_since(f)?;
    let (nc, na) = node_conditions(store, f)?;
    let mut facts: HashMap<String, Vec<i64>> = HashMap::new();
    let mut nodes: Vec<String> = Vec::new();
    if f.has_fact_filter() {
        let (fc, fa) = fact_conditions(f, since);
        for (oid, node, _) in query_facts(store, &nc, &na, &fc, &fa, Some(limit * 50))? {
            if !facts.contains_key(&node) {
                if nodes.len() == limit {
                    continue;
                }
                nodes.push(node.clone());
            }
            facts.entry(node).or_default().push(oid);
        }
        return Ok((nodes, facts));
    }
    let mut sql = String::from("SELECT n.id FROM nodes n WHERE 1");
    for c in &nc {
        sql.push_str(" AND ");
        sql.push_str(c);
    }
    let mut args: Vec<&dyn ToSql> = na.iter().map(|b| b.as_ref()).collect();
    if let Some(t) = &since {
        sql.push_str(" AND n.updated_at >= ?");
        args.push(t);
    }
    sql.push_str(&format!(
        " ORDER BY n.pinned DESC, n.updated_at DESC LIMIT {limit}"
    ));
    let mut stmt = store.conn.prepare(&sql)?;
    nodes = stmt
        .query_map(params_from_iter(args), |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    if let Some(t) = since {
        // Highlight what changed in the window.
        let mut q = store.conn.prepare_cached(
            "SELECT id FROM observations WHERE node_id = ?1 AND valid_to IS NULL AND created_at >= ?2
             ORDER BY created_at DESC",
        )?;
        for n in &nodes {
            let ids: Vec<i64> = q
                .query_map(rusqlite::params![n, t], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            if !ids.is_empty() {
                facts.insert(n.clone(), ids);
            }
        }
    }
    Ok((nodes, facts))
}

/// Build the admission sets for a filtered search. Costs scale with what the filter
/// selects: entity conditions use primary-key and type lookups, fact conditions use
/// the partial indexes on source path and stale flags.
pub fn build_allowed(store: &Store, f: &Filter) -> Result<Allowed> {
    let since = parse_filter_since(f)?;
    let (nc, na) = node_conditions(store, f)?;
    let nodes = if nc.is_empty() && since.is_none() {
        None
    } else {
        let mut sql = String::from("SELECT n.rowid, n.id FROM nodes n WHERE 1");
        for c in &nc {
            sql.push_str(" AND ");
            sql.push_str(c);
        }
        let mut args: Vec<&dyn ToSql> = na.iter().map(|b| b.as_ref()).collect();
        if let Some(t) = &since {
            sql.push_str(" AND n.updated_at >= ?");
            args.push(t);
        }
        let mut stmt = store.conn.prepare(&sql)?;
        let mut rs = HashSet::new();
        let mut ids = HashSet::new();
        for row in stmt.query_map(params_from_iter(args), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            let (r, id) = row?;
            rs.insert(r);
            ids.insert(id);
        }
        Some((rs, ids))
    };
    let mut allowed = Allowed {
        nodes,
        facts: None,
        fact_ids: HashSet::new(),
        fact_node_rowids: HashSet::new(),
        entity_needs_fact: f.has_fact_filter(),
        fact_rows_exact: false,
    };
    if f.has_fact_filter() || since.is_some() {
        let (fc, fa) = fact_conditions(f, since);
        let mut facts: HashMap<String, Vec<i64>> = HashMap::new();
        for (oid, node, node_rowid) in query_facts(store, &nc, &na, &fc, &fa, None)? {
            allowed.fact_ids.insert(oid);
            allowed.fact_node_rowids.insert(node_rowid);
            facts.entry(node).or_default().push(oid);
        }
        allowed.facts = Some(facts);
    } else if allowed
        .nodes
        .as_ref()
        .is_some_and(|(rs, _)| rs.len() <= SELECTIVE_NODES)
    {
        // Selective entity filter: list its facts once, so every candidate row is
        // checked with a hash lookup instead of a query.
        for (oid, _, _) in query_facts(store, &nc, &na, &[], &[], None)? {
            allowed.fact_ids.insert(oid);
        }
        allowed.fact_rows_exact = true;
    }
    Ok(allowed)
}

pub struct Hits {
    /// (entity id, fused score), best first.
    pub seeds: Vec<(String, f64)>,
    /// Facts that matched, per entity, in match order.
    pub matched: HashMap<String, Vec<i64>>,
    /// Human-readable notes: corrections, filters, semantic availability.
    pub notes: Vec<String>,
    /// Typo suggestions, for "did you mean" when nothing matched.
    pub suggestions: Vec<String>,
    /// When fact-level filters are active, render only matching facts.
    pub only_matched_facts: bool,
    /// Which kinds of matching found each entity, in channel order (see [`CHANNELS`]).
    pub via: HashMap<String, Vec<&'static str>>,
    /// Which kinds of matching found each fact.
    pub fact_via: HashMap<i64, Vec<&'static str>>,
    /// Per-fact fused evidence score, before facts are grouped into entity blocks.
    pub fact_scores: HashMap<i64, f64>,
    /// Structural edge that caused each relation-routed entity match.
    pub relation_edges: HashMap<String, i64>,
}

/// Kinds of matching, in display order: structural relation, id lookup, literal text, words, meaning.
pub const CHANNELS: [&str; 5] = ["relation", "id", "exact", "keyword", "semantic"];

fn note_channel(list: &mut Vec<&'static str>, ch: &'static str) {
    if !list.contains(&ch) {
        list.push(ch);
        list.sort_by_key(|c| CHANNELS.iter().position(|x| x == c));
    }
}

// ---------------------------------------------------------------- typo correction

/// Closest vocabulary word to `term` within a length-scaled edit distance, preferring
/// smaller distance, then more frequent words. Short words are corrected by generating
/// every single-edit variant (exact, catches transpositions like "atuh"); longer words
/// by trigram candidate retrieval plus edit-distance verification.
pub fn correct(store: &Store, term: &str) -> Result<Option<String>> {
    let len = term.chars().count();
    if len < 3
        || !term.chars().any(char::is_alphabetic)
        || term.chars().any(|c| !c.is_alphanumeric())
    {
        return Ok(None);
    }
    let conn = &store.conn;
    let mut cands: Vec<(String, i64)> = Vec::new();
    if len <= 5 {
        let variants = edits1(term);
        for chunk in variants.chunks(400) {
            let sql = format!(
                "SELECT term, df FROM vocab WHERE term IN ({}) AND df > 0",
                vec!["?"; chunk.len()].join(",")
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
            for r in rows {
                cands.push(r?);
            }
        }
        if cands.is_empty() {
            // Fall back to stems in the keyword index ("limited" is indexed as "limit").
            for chunk in variants.chunks(400) {
                let sql = format!(
                    "SELECT term, doc FROM fts_terms WHERE term IN ({})",
                    vec!["?"; chunk.len()].join(",")
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
                for r in rows {
                    cands.push(r?);
                }
            }
        }
        cands.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        return Ok(cands.into_iter().next().map(|(t, _)| t));
    }
    let chars: Vec<char> = term.chars().collect();
    let mut grams: Vec<String> = chars
        .windows(3)
        .map(|w| w.iter().collect::<String>())
        .collect();
    grams.sort();
    grams.dedup();
    let q = grams
        .iter()
        .map(|g| quote_phrase(g))
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut stmt = conn.prepare_cached(
        "SELECT v.term, v.df FROM vocab_tri t JOIN vocab v ON v.id = t.rowid
         WHERE vocab_tri MATCH ?1 ORDER BY t.rank LIMIT 60",
    )?;
    let rows = stmt.query_map([q], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let max = if len <= 8 { 1 } else { 2 };
    let mut best: Option<(usize, i64, String)> = None;
    for r in rows {
        let (cand, df) = r?;
        if let Some(d) = osa_distance(term, &cand, max).filter(|d| *d > 0) {
            let better = match &best {
                None => true,
                Some((bd, bdf, _)) => d < *bd || (d == *bd && df > *bdf),
            };
            if better {
                best = Some((d, df, cand));
            }
        }
    }
    Ok(best.map(|(_, _, t)| t))
}

fn edits1(w: &str) -> Vec<String> {
    const ALPHA: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
    let c: Vec<char> = w.chars().collect();
    let mut out = HashSet::new();
    for i in 0..c.len() {
        let mut v = c.clone();
        v.remove(i);
        out.insert(v.iter().collect::<String>());
        if i + 1 < c.len() {
            let mut v = c.clone();
            v.swap(i, i + 1);
            out.insert(v.iter().collect());
        }
        for a in ALPHA.chars() {
            let mut v = c.clone();
            v[i] = a;
            out.insert(v.iter().collect());
        }
    }
    for i in 0..=c.len() {
        for a in ALPHA.chars() {
            let mut v = c.clone();
            v.insert(i, a);
            out.insert(v.iter().collect());
        }
    }
    out.remove(w);
    out.into_iter().collect()
}

/// True when `term` already finds something: it is spelled exactly as in the graph, or
/// it shares a stem with an indexed word ("retry" finds "retried"). Such words are
/// never "corrected".
fn known_word(store: &Store, term: &str) -> Result<bool> {
    if index::df(&store.conn, term)? > 0 {
        return Ok(true);
    }
    Ok(store
        .conn
        .prepare_cached("SELECT 1 FROM fts WHERE fts MATCH ?1 LIMIT 1")?
        .query_row([quote_phrase(term)], |_| Ok(()))
        .optional()?
        .is_some())
}

/// True when `prefix` starts at least one vocabulary word (the user may still be typing it).
fn is_prefix_of_vocab(store: &Store, prefix: &str) -> Result<bool> {
    Ok(store
        .conn
        .prepare_cached("SELECT 1 FROM vocab WHERE term >= ?1 AND term < ?2 AND df > 0 LIMIT 1")?
        .query_row([prefix.to_string(), format!("{prefix}\u{10FFFF}")], |_| {
            Ok(())
        })
        .optional()?
        .is_some())
}

// ---------------------------------------------------------------- channels

fn keyword_hits(store: &Store, fts_query: &str, cap: usize) -> Result<Vec<i64>> {
    let conn = &store.conn;
    let count: i64 = conn
        .prepare_cached("SELECT count(*) FROM (SELECT 1 FROM fts WHERE fts MATCH ?1 LIMIT ?2)")?
        .query_row(rusqlite::params![fts_query, COMMON + 1], |r| r.get(0))?;
    let sql = if count <= COMMON {
        "SELECT rowid, bm25(fts) FROM fts WHERE fts MATCH ?1 ORDER BY rank LIMIT ?2"
    } else {
        "SELECT rowid, bm25(fts) FROM fts WHERE fts MATCH ?1 ORDER BY rowid DESC LIMIT ?2"
    };
    let limit = if count <= COMMON {
        cap as i64
    } else {
        (cap as i64).max(400)
    };
    let mut rows: Vec<(i64, f64)> = conn
        .prepare_cached(sql)?
        .query_map(rusqlite::params![fts_query, limit], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    rows.sort_by(|a, b| a.1.total_cmp(&b.1)); // bm25: lower is better
    rows.truncate(cap);
    Ok(rows.into_iter().map(|(r, _)| r).collect())
}

/// Rows containing `phrase` literally (case-insensitive unless `case_sensitive`), newest first.
fn substring_hits(
    store: &Store,
    phrase: &str,
    case_sensitive: bool,
    cap: usize,
) -> Result<Vec<i64>> {
    let conn = &store.conn;
    let ids: Vec<i64> = if phrase.chars().count() >= 3 {
        conn.prepare_cached(
            "SELECT rowid FROM tri WHERE tri MATCH ?1 ORDER BY rowid DESC LIMIT ?2",
        )?
        .query_map(
            rusqlite::params![quote_phrase(phrase), (cap * 4) as i64],
            |r| r.get(0),
        )?
        .collect::<std::result::Result<_, _>>()?
    } else {
        // Trigrams need 3 characters; scan for very short literals.
        let pat = format!(
            "%{}%",
            phrase
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        conn.prepare_cached(
            "SELECT rowid FROM fts WHERE body LIKE ?1 ESCAPE '\\' ORDER BY rowid DESC LIMIT ?2",
        )?
        .query_map(rusqlite::params![pat, (cap * 4) as i64], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?
    };
    if !case_sensitive {
        return Ok(ids.into_iter().take(cap).collect());
    }
    let mut body = conn.prepare_cached("SELECT body FROM fts WHERE rowid = ?1")?;
    let mut out = Vec::new();
    for id in ids {
        let b: Option<String> = body.query_row([id], |r| r.get(0)).optional()?;
        if b.is_some_and(|b| b.contains(phrase)) {
            out.push(id);
            if out.len() == cap {
                break;
            }
        }
    }
    Ok(out)
}

/// Literal fragments worth an exact-substring lookup in hybrid mode: "quoted parts",
/// plus identifier-like tokens (snake_case, dotted.paths, src/paths, camelCase, v2).
fn literal_fragments(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = String::new();
    for (i, part) in query.split('"').enumerate() {
        if i % 2 == 1 {
            if !part.trim().is_empty() {
                out.push(part.trim().to_string());
            }
        } else {
            rest.push_str(part);
            rest.push(' ');
        }
    }
    for tok in rest.split_whitespace() {
        let t =
            tok.trim_matches(|c: char| matches!(c, ',' | ';' | '?' | '!' | '(' | ')' | '`' | '\''));
        let has_sep = t.contains(['_', '.', '/', ':', '-', '#']);
        let has_digit = t.chars().any(|c| c.is_ascii_digit()) && t.chars().any(char::is_alphabetic);
        let camel = t.chars().skip(1).any(char::is_uppercase) && t.chars().any(char::is_lowercase);
        if t.chars().count() >= 3
            && (has_sep || has_digit || camel)
            && !out.contains(&t.to_string())
        {
            out.push(t.to_string());
        }
    }
    out
}

// ---------------------------------------------------------------- fusion

struct Fusion<'a> {
    store: &'a Store,
    allowed: Option<&'a Allowed>,
    score: HashMap<String, f64>,
    matched: HashMap<String, Vec<i64>>,
    node_of: HashMap<i64, Option<String>>,
    via: HashMap<String, Vec<&'static str>>,
    fact_via: HashMap<i64, Vec<&'static str>>,
    fact_score: HashMap<i64, f64>,
    channel_score: HashMap<&'static str, HashMap<String, f64>>,
}

impl<'a> Fusion<'a> {
    fn node(&mut self, rowid: i64) -> Result<Option<String>> {
        if let Some(n) = self.node_of.get(&rowid) {
            return Ok(n.clone());
        }
        let conn = &self.store.conn;
        let n: Option<String> = if rowid % 2 == 0 {
            conn.prepare_cached("SELECT id FROM nodes WHERE rowid = ?1")?
                .query_row([rowid / 2], |r| r.get(0))
                .optional()?
        } else {
            conn.prepare_cached(
                "SELECT node_id FROM observations WHERE id = ?1 AND valid_to IS NULL",
            )?
            .query_row([(rowid - 1) / 2], |r| r.get(0))
            .optional()?
        };
        self.node_of.insert(rowid, n.clone());
        Ok(n)
    }

    /// Add one channel's ranked rows. Returns the number of entities it contributed.
    fn add(&mut self, rows: &[i64], weight: f64, channel: &'static str) -> Result<usize> {
        let mut entity_rank = 0usize;
        let mut row_rank = 0usize;
        let mut seen: HashSet<String> = HashSet::new();
        for &rowid in rows {
            if self.allowed.is_some_and(|a| !a.maybe_admits(rowid)) {
                continue; // decided without touching the database
            }
            let Some(node) = self.node(rowid)? else {
                continue;
            };
            if self.allowed.is_some_and(|a| !a.admits(rowid, &node)) {
                continue;
            }
            if rowid % 2 == 1 {
                let m = self.matched.entry(node.clone()).or_default();
                let oid = (rowid - 1) / 2;
                if !m.contains(&oid) {
                    m.push(oid);
                }
                note_channel(self.fact_via.entry(oid).or_default(), channel);
                *self.fact_score.entry(oid).or_insert(0.0) += weight / (RRF_K + row_rank as f64);
            }
            row_rank += 1;
            note_channel(self.via.entry(node.clone()).or_default(), channel);
            if seen.insert(node.clone()) {
                let contribution = weight / (RRF_K + entity_rank as f64);
                *self.score.entry(node.clone()).or_insert(0.0) += contribution;
                *self
                    .channel_score
                    .entry(channel)
                    .or_default()
                    .entry(node)
                    .or_insert(0.0) += contribution;
                entity_rank += 1;
            }
        }
        Ok(seen.len())
    }

    fn record_channel(&mut self, rows: &[i64], weight: f64, channel: &'static str) -> Result<()> {
        let mut rank = 0usize;
        let mut seen = HashSet::new();
        for &rowid in rows {
            if self.allowed.is_some_and(|a| !a.maybe_admits(rowid)) {
                continue;
            }
            let Some(node) = self.node(rowid)? else {
                continue;
            };
            if self.allowed.is_some_and(|a| !a.admits(rowid, &node)) {
                continue;
            }
            if seen.insert(node.clone()) {
                *self
                    .channel_score
                    .entry(channel)
                    .or_default()
                    .entry(node)
                    .or_insert(0.0) += weight / (RRF_K + rank as f64);
                rank += 1;
            }
        }
        Ok(())
    }

    fn add_entity(&mut self, id: String, weight: f64, channel: &'static str) {
        note_channel(self.via.entry(id.clone()).or_default(), channel);
        let contribution = weight / RRF_K;
        *self.score.entry(id.clone()).or_insert(0.0) += contribution;
        *self
            .channel_score
            .entry(channel)
            .or_default()
            .entry(id)
            .or_insert(0.0) += contribution;
    }
}

pub struct SearchOpts<'a> {
    pub mode: Mode,
    pub limit: usize,
    pub filter: &'a Filter,
    pub case_sensitive: bool,
}

pub fn search(store: &Store, query: &str, o: &SearchOpts) -> Result<Hits> {
    let query = query.trim();
    let mut notes = Vec::new();
    let mut suggestions = Vec::new();
    if !o.filter.is_empty() {
        notes.push(format!("filter {}", o.filter.describe()));
        if query.is_empty() {
            // Metadata search: list what the filter selects.
            let (nodes, facts) = list(store, o.filter, o.limit)?;
            return Ok(Hits {
                seeds: nodes.into_iter().map(|n| (n, 0.0)).collect(),
                matched: facts,
                notes,
                suggestions,
                only_matched_facts: o.filter.has_fact_filter(),
                via: HashMap::new(),
                fact_via: HashMap::new(),
                fact_scores: HashMap::new(),
                relation_edges: HashMap::new(),
            });
        }
    }
    if query.is_empty() {
        return Err("pass a `query`, a `filter`, or both".into());
    }
    let allowed = if o.filter.is_empty() {
        None
    } else {
        Some(build_allowed(store, o.filter)?)
    };

    // A query that explicitly names a live relation and one endpoint is a graph
    // lookup, not a fuzzy text search. Preserve edge direction and relation labels.
    if o.mode == Mode::Hybrid {
        let relation_hits = crate::relation_search::search(store, query, 25)?;
        let mut accepted = Vec::new();
        for hit in relation_hits {
            let admitted = match &allowed {
                None => true,
                Some(a) => store
                    .node_rowid(&hit.entity_id)
                    .map(|rowid| a.admits(rowid * 2, &hit.entity_id))
                    .unwrap_or(false),
            };
            if admitted {
                accepted.push(hit);
            }
        }
        accepted.truncate(o.limit.min(25));
        if !accepted.is_empty() {
            let mut seeds = Vec::new();
            let mut matched = HashMap::new();
            let mut via = HashMap::new();
            let mut relation_edges = HashMap::new();
            for hit in accepted {
                if let Some(facts) = allowed
                    .as_ref()
                    .and_then(|a| a.facts.as_ref())
                    .and_then(|facts| facts.get(&hit.entity_id))
                {
                    matched.insert(hit.entity_id.clone(), facts.clone());
                }
                via.insert(hit.entity_id.clone(), vec!["relation"]);
                relation_edges
                    .entry(hit.entity_id.clone())
                    .or_insert(hit.edge_id);
                seeds.push((hit.entity_id, hit.score as f64));
            }
            return Ok(Hits {
                seeds,
                matched,
                notes,
                suggestions,
                only_matched_facts: o.filter.has_fact_filter(),
                via,
                fact_via: HashMap::new(),
                fact_scores: HashMap::new(),
                relation_edges,
            });
        }
    }

    // Filtered searches fetch more candidates so selective filters don't starve, but only
    // when candidates can be checked for free; broad filters admit most hits anyway.
    let cap = match &allowed {
        Some(a) if a.exact_without_db() => 2000,
        Some(_) => 160,
        None => 80,
    };
    let mut f = Fusion {
        store,
        allowed: allowed.as_ref(),
        score: HashMap::new(),
        matched: HashMap::new(),
        node_of: HashMap::new(),
        via: HashMap::new(),
        fact_via: HashMap::new(),
        fact_score: HashMap::new(),
        channel_score: HashMap::new(),
    };

    // Exact id / alias / name: a lookup, not a search.
    let exact = store.resolve(query.trim_matches('"'))?;
    if let Some(id) = &exact {
        let ok = match &allowed {
            None => true,
            Some(a) => store
                .node_rowid(id)
                .map(|r| a.admits(r * 2, id))
                .unwrap_or(false),
        };
        if ok {
            f.add_entity(id.clone(), W_EXACT_ID, "id");
        }
    }
    let lookup_only =
        exact.is_some() && !query.contains(char::is_whitespace) && o.mode != Mode::Exact;
    // Embed the query on another thread while the other channels run.
    let embedding = (matches!(o.mode, Mode::Hybrid | Mode::Semantic) && !lookup_only).then(|| {
        store.query_embedder().map(|e| {
            let q = query.to_string();
            std::thread::spawn(move || e.embed_query(&q))
        })
    });

    // Exact substring.
    if matches!(o.mode, Mode::Exact) {
        let phrase = query.trim_matches('"');
        let rows = substring_hits(store, phrase, o.case_sensitive, cap)?;
        f.add(&rows, W_SUBSTRING, "exact")?;
        if f.score.is_empty() {
            for t in terms(phrase) {
                if !known_word(store, &t)?
                    && let Some(c) = correct(store, &t)?
                {
                    suggestions.push(format!("{t} → {c}"));
                }
            }
        }
    } else if matches!(o.mode, Mode::Hybrid) && !lookup_only {
        for frag in literal_fragments(query) {
            let rows = substring_hits(store, &frag, o.case_sensitive, cap)?;
            f.add(&rows, W_SUBSTRING, "exact")?;
        }
    }

    // Keyword with typo correction.
    let mut or_fallback = None;
    if matches!(o.mode, Mode::Hybrid | Mode::Keyword) && !lookup_only {
        let mut toks = terms(query);
        let last = toks.len().saturating_sub(1);
        let mut corrections = Vec::new();
        for (i, t) in toks.iter_mut().enumerate() {
            if known_word(store, t)? || (i == last && is_prefix_of_vocab(store, t)?) {
                continue;
            }
            if let Some(c) = correct(store, t)? {
                corrections.push(format!("{t} → {c}"));
                *t = c;
            }
        }
        if !corrections.is_empty() {
            notes.push(format!("corrected {}", corrections.join(", ")));
        }
        let quoted = quote_terms(&toks);
        if !quoted.is_empty() {
            let all = keyword_hits(store, &quoted.join(" AND "), cap)?;
            let n_all = f.add(&all, W_KEYWORD_ALL, "keyword")?;
            if quoted.len() > 1 && n_all < o.limit {
                let selective = selective_terms(store, &quoted)?;
                or_fallback = Some(keyword_hits(store, &selective.join(" OR "), cap)?);
            }
        }
    }

    // Semantic.
    let mut n_semantic = 0;
    if let Some(embedding) = embedding {
        // When the filter can't be checked inside the vector scan, over-fetch and let fusion filter.
        let k = if allowed.as_ref().is_some_and(|a| !a.exact_without_db()) {
            512
        } else {
            64
        };
        let hits = match embedding.map(|h| h.join()) {
            Err(why) => Err(why),
            Ok(Ok(Ok(q))) => store.semantic_hits(&q, k, allowed.as_ref())?,
            Ok(Ok(Err(err))) => Err(format!("unavailable: {err}")),
            Ok(Err(_)) => Err("unavailable: the embedder panicked".into()),
        };
        match hits {
            Ok(rows) => {
                n_semantic = f.add(&rows, W_SEMANTIC, "semantic")?;
            }
            Err(why) => {
                if o.mode == Mode::Semantic {
                    notes.push(format!(
                        "semantic search {why}; using keyword search instead"
                    ));
                    let quoted = quote_terms(&terms(query));
                    if !quoted.is_empty() {
                        let rows = keyword_hits(store, &quoted.join(" OR "), cap)?;
                        f.add(&rows, W_KEYWORD_ANY, "keyword")?;
                    }
                } else if why != "off" {
                    notes.push(format!("semantic {why}"));
                }
            }
        }
    }

    // Matching any one query word is a safety net for when meaning can't fill the results.
    // When the semantic channel fills them, one-stray-word matches only push its hits down
    // (bench/embed, bge-small: queries sharing no words with their fact, R@6 73% -> 87%).
    if let Some(any) = or_fallback {
        if n_semantic < o.limit {
            f.add(&any, W_KEYWORD_ANY, "keyword")?;
        } else {
            f.record_channel(&any, W_KEYWORD_ANY, "keyword")?;
        }
    }

    let mut seeds: Vec<(String, f64)> = f.score.into_iter().collect();
    recency_boost(store, &mut seeds)?;
    seeds.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if o.mode == Mode::Hybrid && seeds.len() > 1 {
        let local_fallback = match crate::decision::rerank(store, query, &seeds, &f.matched) {
            crate::decision::Outcome::Disabled => true,
            crate::decision::Outcome::Keep => false,
            crate::decision::Outcome::Promote(id) => {
                promote_top_three(&mut seeds, &id);
                false
            }
            crate::decision::Outcome::Failed(why) => {
                crate::log(format_args!("{why}; using local ranking"));
                true
            }
        };
        if local_fallback {
            let (keyword_rank, semantic_rank) = rank_channels(
                store,
                f.channel_score.get("keyword"),
                f.channel_score.get("semantic"),
            )?;
            rerank_top_three(store, &keyword_rank, &semantic_rank, &mut seeds)?;
        }
    }
    seeds.truncate(o.limit);
    let mut matched = f.matched;
    if let Some(a) = &allowed
        && o.filter.has_fact_filter()
    {
        // Show the facts that satisfy the filter even when the text hit was elsewhere.
        for (node, _) in &seeds {
            if let Some(fs) = a.facts.as_ref().and_then(|m| m.get(node)) {
                let m = matched.entry(node.clone()).or_default();
                for id in fs {
                    if !m.contains(id) {
                        m.push(*id);
                    }
                }
            }
        }
    }
    let via = f.via;
    let fact_via = f.fact_via;
    let fact_scores = f.fact_score;
    for ids in matched.values_mut() {
        ids.sort_by(|a, b| {
            fact_scores
                .get(b)
                .unwrap_or(&0.0)
                .total_cmp(fact_scores.get(a).unwrap_or(&0.0))
                .then_with(|| b.cmp(a))
        });
    }
    Ok(Hits {
        seeds,
        matched,
        notes,
        suggestions,
        only_matched_facts: o.filter.has_fact_filter(),
        via,
        fact_via,
        fact_scores,
        relation_edges: HashMap::new(),
    })
}

fn promote_top_three(seeds: &mut [(String, f64)], id: &str) {
    let Some(position) = seeds
        .iter()
        .take(3)
        .position(|(candidate, _)| candidate == id)
    else {
        return;
    };
    seeds[..=position].rotate_right(1);
}

fn rank_channels(
    store: &Store,
    keyword: Option<&HashMap<String, f64>>,
    semantic: Option<&HashMap<String, f64>>,
) -> Result<(HashMap<String, usize>, HashMap<String, usize>)> {
    let ids: HashSet<&str> = keyword
        .into_iter()
        .chain(semantic)
        .flat_map(HashMap::keys)
        .map(String::as_str)
        .collect();
    if ids.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let newest: i64 = store
        .conn
        .query_row("SELECT max(updated_at) FROM nodes", [], |row| row.get(0))?;
    let mut factors = HashMap::new();
    {
        let placeholders = (0..ids.len()).map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT id, updated_at FROM nodes WHERE id IN ({placeholders})");
        let mut stmt = store.conn.prepare(&sql)?;
        for row in stmt.query_map(params_from_iter(ids.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })? {
            let (id, updated_at) = row?;
            factors.insert(
                id,
                1.0 + 2.0 * 0.5f64.powf((newest - updated_at) as f64 / (3.0 * 86_400.0)),
            );
        }
    }
    let rank = |scores: Option<&HashMap<String, f64>>| {
        let mut rows: Vec<(String, f64)> = scores
            .into_iter()
            .flat_map(HashMap::iter)
            .map(|(id, score)| (id.clone(), *score * factors.get(id).copied().unwrap_or(1.0)))
            .collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        rows.into_iter()
            .enumerate()
            .map(|(position, (id, _))| (id, position + 1))
            .collect()
    };
    Ok((rank(keyword), rank(semantic)))
}

fn calibrated_top_three_score(score: f64, max_score: f64, keyword_rr: f64, facts: i64) -> f64 {
    2.0 * (score / max_score.max(f64::EPSILON)) + 0.5 * keyword_rr
        - 0.05 * (facts as f64 + 1.0).ln()
}

/// Calibrate only the existing top-three order. The frozen weights were selected
/// on early replay sessions and improved two untouched future periods. Keeping the
/// set fixed makes recall at three and beyond invariant. A semantic guard prevents
/// a lone keyword match from displacing a semantic top result.
fn rerank_top_three(
    store: &Store,
    keyword_rank: &HashMap<String, usize>,
    semantic_rank: &HashMap<String, usize>,
    seeds: &mut [(String, f64)],
) -> Result<()> {
    let max_score = seeds
        .iter()
        .map(|(_, score)| *score)
        .fold(0.0_f64, f64::max)
        .max(f64::EPSILON);
    let mut count = store.conn.prepare_cached(
        "SELECT count(*) FROM observations WHERE node_id = ?1 AND valid_to IS NULL",
    )?;
    let mut head: Vec<(usize, String, f64, f64)> = seeds
        .iter()
        .take(3)
        .enumerate()
        .map(|(baseline_rank, (id, score))| {
            let facts: i64 = count.query_row([id], |row| row.get(0))?;
            let keyword_rr = keyword_rank
                .get(id.as_str())
                .map_or(0.0, |rank| 1.0 / *rank as f64);
            let calibrated = calibrated_top_three_score(*score, max_score, keyword_rr, facts);
            Ok((baseline_rank, id.clone(), *score, calibrated))
        })
        .collect::<Result<_>>()?;
    head.sort_by(|a, b| b.3.total_cmp(&a.3).then_with(|| a.0.cmp(&b.0)));

    let baseline_top = seeds[0].0.as_str();
    let proposed_top = head[0].1.as_str();
    let baseline_semantic_rank = semantic_rank
        .get(baseline_top)
        .copied()
        .unwrap_or(usize::MAX);
    let proposed_semantic_rank = semantic_rank
        .get(proposed_top)
        .copied()
        .unwrap_or(usize::MAX);
    if baseline_semantic_rank < proposed_semantic_rank {
        head.sort_by_key(|item| {
            if item.1 == baseline_top {
                0
            } else {
                item.0 + 1
            }
        });
    }

    for (slot, (_, id, score, _)) in seeds.iter_mut().take(3).zip(head) {
        *slot = (id, score);
    }
    Ok(())
}

/// Favor entities that changed recently: score × (1 + 2 · 0.5^(age / 3 days)).
/// Age is measured from the graph's newest change, not the clock, so a copy of the
/// graph as of a past moment ranks the way the live one did then. Tuned with the
/// replay eval (examples/replay.rs): top-25 recall 66% → 70% on past text queries.
fn recency_boost(store: &Store, seeds: &mut [(String, f64)]) -> Result<()> {
    const W: f64 = 2.0;
    const HALF_LIFE: f64 = 3.0 * 86_400.0;
    if seeds.is_empty() {
        return Ok(());
    }
    let newest: i64 = store
        .conn
        .query_row("SELECT max(updated_at) FROM nodes", [], |r| r.get(0))?;
    let mut stmt = store
        .conn
        .prepare_cached("SELECT updated_at FROM nodes WHERE id = ?1")?;
    for (id, score) in seeds.iter_mut() {
        let at: i64 = stmt
            .query_row([&*id], |r| r.get(0))
            .optional()?
            .unwrap_or(newest);
        *score *= 1.0 + W * 0.5f64.powf((newest - at) as f64 / HALF_LIFE);
    }
    Ok(())
}

/// Terms matching at most `COMMON` rows, so OR-widening is driven by a query's
/// distinctive words. Counting is unranked and capped, so it costs microseconds.
fn selective_terms(store: &Store, quoted: &[String]) -> Result<Vec<String>> {
    let mut stmt = store
        .conn
        .prepare_cached("SELECT count(*) FROM (SELECT 1 FROM fts WHERE fts MATCH ?1 LIMIT ?2)")?;
    let mut keep = Vec::new();
    for t in quoted {
        let n: i64 = stmt.query_row(rusqlite::params![t, COMMON + 1], |r| r.get(0))?;
        if n > 0 && n <= COMMON {
            keep.push(t.clone());
        }
    }
    Ok(if keep.is_empty() {
        quoted.to_vec()
    } else {
        keep
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments() {
        assert_eq!(
            literal_fragments(
                r#"why does "rate limit" use RATE_LIMIT_MAX in src/auth.rs and getUser v2"#
            ),
            ["rate limit", "RATE_LIMIT_MAX", "src/auth.rs", "getUser"]
        );
    }

    #[test]
    fn edits() {
        let e = edits1("atuh");
        assert!(e.contains(&"auth".to_string()));
        assert!(!e.contains(&"atuh".to_string()));
    }

    #[test]
    fn calibrated_top_three_rewards_keyword_evidence_and_penalizes_large_entities() {
        let focused = calibrated_top_three_score(0.9, 1.0, 1.0, 2);
        let broad = calibrated_top_three_score(0.9, 1.0, 0.0, 200);
        assert!(focused > broad);
    }
}
