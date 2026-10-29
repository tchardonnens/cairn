//! Graph operations: write (remember / supersede / forget / confirm) and read (recall).

use crate::db::Result;
use crate::util::{est_tokens, fts_tokens, norm_text, now, slug_id, slug_rel, source_path};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;

/// Above this many full-text matches, a term or query is treated as too common to rank exhaustively.
const COMMON: i64 = 2000;

pub struct Store {
    pub conn: Connection,
    /// Project root, used to turn absolute source paths into repo-relative ones.
    pub root: PathBuf,
}

// ---------------------------------------------------------------- inputs

#[derive(Debug, Deserialize)]
pub struct EntityIn {
    pub id: String,
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub summary: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub pinned: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct ObservationIn {
    pub entity: String,
    pub text: String,
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RelationIn {
    pub from: String,
    pub rel: String,
    pub to: String,
    pub source: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct RememberIn {
    #[serde(default)]
    pub entities: Vec<EntityIn>,
    #[serde(default)]
    pub observations: Vec<ObservationIn>,
    #[serde(default)]
    pub relations: Vec<RelationIn>,
}

#[derive(Debug, Default)]
pub struct RememberReport {
    pub entities_created: usize,
    pub entities_updated: usize,
    pub auto_created: Vec<String>,
    pub observations_added: Vec<(String, i64)>,
    pub observations_duplicate: usize,
    pub relations_added: usize,
    pub relations_duplicate: usize,
}

impl RememberReport {
    pub fn render(&self) -> String {
        let mut s = format!(
            "Saved: {} entities created, {} updated; {} facts added ({} already known); {} relations added ({} already known).",
            self.entities_created,
            self.entities_updated,
            self.observations_added.len(),
            self.observations_duplicate,
            self.relations_added,
            self.relations_duplicate
        );
        if !self.observations_added.is_empty() {
            let ids: Vec<String> = self
                .observations_added
                .iter()
                .map(|(n, id)| format!("#{id} {n}"))
                .collect();
            let _ = write!(s, "\nNew fact ids: {}", ids.join(", "));
        }
        if !self.auto_created.is_empty() {
            let _ = write!(
                s,
                "\nAuto-created bare entities (add a name/type/summary when you know them): {}",
                self.auto_created.join(", ")
            );
        }
        s
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RecallOpts {
    pub depth: u8,
    pub limit: usize,
    pub budget_tokens: usize,
}

impl Default for RecallOpts {
    fn default() -> Self {
        Self {
            depth: 1,
            limit: 6,
            budget_tokens: 1500,
        }
    }
}

#[derive(Debug, Default)]
pub struct Stats {
    pub nodes: i64,
    pub observations: i64,
    pub edges: i64,
    pub stale: i64,
}

// ---------------------------------------------------------------- impl

impl Store {
    pub fn new(conn: Connection, root: PathBuf) -> Self {
        Self { conn, root }
    }

    // ----- resolution

    /// Resolve an entity reference (id, alias or name) to its canonical id.
    pub fn resolve(&self, reference: &str) -> Result<Option<String>> {
        let id = slug_id(reference);
        if id.is_empty() {
            return Ok(None);
        }
        let hit: Option<String> = self
            .conn
            .prepare_cached("SELECT id FROM nodes WHERE id = ?1")?
            .query_row([&id], |r| r.get(0))
            .optional()?;
        if hit.is_some() {
            return Ok(hit);
        }
        let lower = reference.trim().to_lowercase();
        let mut stmt = self
            .conn
            .prepare_cached("SELECT node_id FROM aliases WHERE alias = ?1")?;
        if let Some(h) = stmt.query_row([&lower], |r| r.get(0)).optional()? {
            return Ok(Some(h));
        }
        Ok(stmt.query_row([&id], |r| r.get(0)).optional()?)
    }

    fn node_rowid(&self, id: &str) -> Result<i64> {
        Ok(self
            .conn
            .prepare_cached("SELECT rowid FROM nodes WHERE id = ?1")?
            .query_row([id], |r| r.get(0))?)
    }

    /// Rebuild the FTS row describing a node (id, name, type, summary, aliases).
    fn reindex_node(&self, id: &str) -> Result<()> {
        let (rowid, name, kind, summary): (i64, String, String, Option<String>) = self
            .conn
            .prepare_cached("SELECT rowid, name, type, summary FROM nodes WHERE id = ?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let aliases: Vec<String> = self
            .conn
            .prepare_cached("SELECT alias FROM aliases WHERE node_id = ?1")?
            .query_map([id], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        // Split id punctuation so "svc:auth-api" also indexes "svc", "auth", "api".
        let id_words = id.replace([':', '-', '/', '.', '_'], " ");
        let body = format!(
            "{id} {id_words} {name} {kind} {} {}",
            summary.unwrap_or_default(),
            aliases.join(" ")
        );
        let frow = rowid * 2;
        self.conn
            .prepare_cached("DELETE FROM fts WHERE rowid = ?1")?
            .execute([frow])?;
        self.conn
            .prepare_cached("INSERT INTO fts(rowid, body) VALUES (?1, ?2)")?
            .execute(params![frow, body])?;
        Ok(())
    }

    fn add_alias(&self, alias: &str, node_id: &str) -> Result<()> {
        let a = alias.trim().to_lowercase();
        if !a.is_empty() && a != node_id {
            self.conn
                .prepare_cached("INSERT OR IGNORE INTO aliases(alias, node_id) VALUES (?1, ?2)")?
                .execute([&a, node_id])?;
        }
        Ok(())
    }

    fn touch(&self, id: &str, t: i64) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE nodes SET updated_at = ?2 WHERE id = ?1")?
            .execute(params![id, t])?;
        Ok(())
    }

    // ----- writes

    /// Insert or update an entity. Returns (canonical id, created?).
    pub fn upsert_entity(&self, e: &EntityIn) -> Result<(String, bool)> {
        let t = now();
        let id = slug_id(&e.id);
        if id.is_empty() {
            return Err("entity id must not be empty".into());
        }
        // An id that matches an existing alias refers to that entity.
        let id = match self.resolve(&e.id)? {
            Some(existing) => existing,
            None => id,
        };
        let exists: bool = self
            .conn
            .prepare_cached("SELECT 1 FROM nodes WHERE id = ?1")?
            .query_row([&id], |_| Ok(()))
            .optional()?
            .is_some();
        if exists {
            self.conn
                .prepare_cached(
                    "UPDATE nodes SET name = COALESCE(?2, name), type = COALESCE(?3, type),
                     summary = COALESCE(?4, summary), pinned = COALESCE(?5, pinned), updated_at = ?6
                     WHERE id = ?1",
                )?
                .execute(params![
                    id,
                    e.name,
                    e.kind.as_deref().map(slug_rel),
                    e.summary,
                    e.pinned.map(i64::from),
                    t
                ])?;
        } else {
            let name = e.name.clone().unwrap_or_else(|| e.id.trim().to_string());
            let kind = e
                .kind
                .as_deref()
                .map(slug_rel)
                .filter(|k| !k.is_empty())
                .unwrap_or_else(|| "thing".into());
            self.conn
                .prepare_cached(
                    "INSERT INTO nodes(id, name, type, summary, created_at, updated_at, pinned)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                )?
                .execute(params![
                    id,
                    name,
                    kind,
                    e.summary,
                    t,
                    e.pinned.unwrap_or(false) as i64
                ])?;
        }
        if let Some(n) = &e.name {
            self.add_alias(n, &id)?;
        }
        for a in &e.aliases {
            self.add_alias(a, &id)?;
        }
        self.reindex_node(&id)?;
        Ok((id, !exists))
    }

    /// Resolve a reference, creating a bare entity when it doesn't exist yet.
    fn ensure_entity(&self, reference: &str, report: &mut RememberReport) -> Result<String> {
        if let Some(id) = self.resolve(reference)? {
            return Ok(id);
        }
        let (id, _) = self.upsert_entity(&EntityIn {
            id: reference.to_string(),
            name: None,
            kind: None,
            summary: None,
            aliases: vec![],
            pinned: None,
        })?;
        report.auto_created.push(id.clone());
        Ok(id)
    }

    /// Add a fact to an entity. Returns `Some(id)` when new, `None` when it was
    /// already known (in which case it is re-confirmed: its stale flag is cleared).
    pub fn add_observation(
        &self,
        node_id: &str,
        text: &str,
        source: Option<&str>,
    ) -> Result<Option<i64>> {
        let text = text.trim();
        if text.is_empty() {
            return Err("observation text must not be empty".into());
        }
        let t = now();
        let norm = norm_text(text);
        let spath = source.and_then(|s| source_path(s, &self.root));
        let n = self
            .conn
            .prepare_cached(
                "INSERT OR IGNORE INTO observations(node_id, text, norm, source, source_path, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![node_id, text, norm, source, spath, t])?;
        if n == 0 {
            self.conn
                .prepare_cached(
                    "UPDATE observations SET stale = 0 WHERE node_id = ?1 AND norm = ?2 AND valid_to IS NULL",
                )?
                .execute(params![node_id, norm])?;
            return Ok(None);
        }
        let id = self.conn.last_insert_rowid();
        self.conn
            .prepare_cached("INSERT INTO fts(rowid, body) VALUES (?1, ?2)")?
            .execute(params![id * 2 + 1, text])?;
        self.touch(node_id, t)?;
        Ok(Some(id))
    }

    /// Add a relation. Returns true when new; an existing one is re-confirmed.
    pub fn add_relation(
        &self,
        src: &str,
        rel: &str,
        dst: &str,
        source: Option<&str>,
    ) -> Result<bool> {
        let rel = slug_rel(rel);
        if rel.is_empty() {
            return Err("relation name must not be empty".into());
        }
        let t = now();
        let spath = source.and_then(|s| source_path(s, &self.root));
        let n = self
            .conn
            .prepare_cached(
                "INSERT OR IGNORE INTO edges(src, rel, dst, source, source_path, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![src, rel, dst, source, spath, t])?;
        if n == 0 {
            self.conn
                .prepare_cached(
                    "UPDATE edges SET stale = 0 WHERE src = ?1 AND rel = ?2 AND dst = ?3 AND valid_to IS NULL",
                )?
                .execute(params![src, rel, dst])?;
            return Ok(false);
        }
        self.touch(src, t)?;
        self.touch(dst, t)?;
        Ok(true)
    }

    /// Apply a batch atomically: entities first, then facts, then relations.
    pub fn remember(&mut self, input: &RememberIn) -> Result<RememberReport> {
        if input.entities.is_empty() && input.observations.is_empty() && input.relations.is_empty()
        {
            return Err("nothing to remember: pass entities, observations and/or relations".into());
        }
        let mut report = RememberReport::default();
        let tx = self.conn.unchecked_transaction()?;
        for e in &input.entities {
            let (_, created) = self.upsert_entity(e)?;
            if created {
                report.entities_created += 1;
            } else {
                report.entities_updated += 1;
            }
        }
        for o in &input.observations {
            let node = self.ensure_entity(&o.entity, &mut report)?;
            match self.add_observation(&node, &o.text, o.source.as_deref())? {
                Some(id) => report.observations_added.push((node, id)),
                None => report.observations_duplicate += 1,
            }
        }
        for r in &input.relations {
            let src = self.ensure_entity(&r.from, &mut report)?;
            let dst = self.ensure_entity(&r.to, &mut report)?;
            if self.add_relation(&src, &r.rel, &dst, r.source.as_deref())? {
                report.relations_added += 1;
            } else {
                report.relations_duplicate += 1;
            }
        }
        tx.commit()?;
        Ok(report)
    }

    /// Retire a fact (kept as history, no longer recalled) and optionally record its replacement.
    pub fn supersede_observation(
        &mut self,
        id: i64,
        new_text: Option<&str>,
        source: Option<&str>,
    ) -> Result<String> {
        let tx = self.conn.unchecked_transaction()?;
        let row: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT node_id, source FROM observations WHERE id = ?1 AND valid_to IS NULL",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((node, old_source)) = row else {
            return Err(format!("no current fact #{id} (unknown or already superseded)").into());
        };
        let t = now();
        self.conn.execute(
            "UPDATE observations SET valid_to = ?2 WHERE id = ?1",
            params![id, t],
        )?;
        self.conn
            .execute("DELETE FROM fts WHERE rowid = ?1", [id * 2 + 1])?;
        let msg = match new_text.map(str::trim).filter(|s| !s.is_empty()) {
            Some(txt) => {
                let src = source.or(old_source.as_deref());
                let new_id = match self.add_observation(&node, txt, src)? {
                    Some(n) => n,
                    None => self.conn.query_row(
                        "SELECT id FROM observations WHERE node_id = ?1 AND norm = ?2 AND valid_to IS NULL",
                        params![node, norm_text(txt)],
                        |r| r.get(0),
                    )?,
                };
                self.conn.execute(
                    "UPDATE observations SET superseded_by = ?2 WHERE id = ?1",
                    params![id, new_id],
                )?;
                format!("Fact #{id} on `{node}` superseded by #{new_id}.")
            }
            None => format!("Fact #{id} on `{node}` retired."),
        };
        self.touch(&node, t)?;
        tx.commit()?;
        Ok(msg)
    }

    pub fn supersede_relation(&mut self, from: &str, rel: &str, to: &str) -> Result<String> {
        let src = self
            .resolve(from)?
            .ok_or_else(|| format!("unknown entity `{from}`"))?;
        let dst = self
            .resolve(to)?
            .ok_or_else(|| format!("unknown entity `{to}`"))?;
        let rel = slug_rel(rel);
        let n = self.conn.execute(
            "UPDATE edges SET valid_to = ?4 WHERE src = ?1 AND rel = ?2 AND dst = ?3 AND valid_to IS NULL",
            params![src, rel, dst, now()],
        )?;
        if n == 0 {
            return Err(format!("no current relation `{src}` -{rel}-> `{dst}`").into());
        }
        Ok(format!("Relation `{src}` -{rel}-> `{dst}` retired."))
    }

    /// Hard-delete an entity with all its facts and relations.
    pub fn forget_entity(&mut self, reference: &str) -> Result<String> {
        let id = self
            .resolve(reference)?
            .ok_or_else(|| format!("unknown entity `{reference}`"))?;
        let tx = self.conn.unchecked_transaction()?;
        let rowid = self.node_rowid(&id)?;
        self.conn.execute(
            "DELETE FROM fts WHERE rowid IN (SELECT id * 2 + 1 FROM observations WHERE node_id = ?1)",
            [&id],
        )?;
        self.conn
            .execute("DELETE FROM fts WHERE rowid = ?1", [rowid * 2])?;
        let n_obs: i64 = self.conn.query_row(
            "SELECT count(*) FROM observations WHERE node_id = ?1",
            [&id],
            |r| r.get(0),
        )?;
        self.conn
            .execute("DELETE FROM nodes WHERE id = ?1", [&id])?;
        tx.commit()?;
        Ok(format!(
            "Forgot `{id}` and its {n_obs} facts and relations."
        ))
    }

    pub fn forget_observation(&mut self, id: i64) -> Result<String> {
        let tx = self.conn.unchecked_transaction()?;
        self.conn
            .execute("DELETE FROM fts WHERE rowid = ?1", [id * 2 + 1])?;
        let n = self
            .conn
            .execute("DELETE FROM observations WHERE id = ?1", [id])?;
        tx.commit()?;
        if n == 0 {
            return Err(format!("no fact #{id}").into());
        }
        Ok(format!("Forgot fact #{id}."))
    }

    /// Mark facts as re-verified (clears the stale flag).
    pub fn confirm(&mut self, ids: &[i64]) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let mut n = 0;
        {
            let mut stmt = self
                .conn
                .prepare_cached("UPDATE observations SET stale = 0 WHERE id = ?1 AND stale = 1")?;
            for id in ids {
                n += stmt.execute([id])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    pub fn stats(&self) -> Result<Stats> {
        Ok(self.conn.query_row(
            "SELECT (SELECT count(*) FROM nodes),
                    (SELECT count(*) FROM observations WHERE valid_to IS NULL),
                    (SELECT count(*) FROM edges WHERE valid_to IS NULL),
                    (SELECT count(*) FROM observations INDEXED BY obs_stale WHERE valid_to IS NULL AND stale = 1)
                  + (SELECT count(*) FROM edges INDEXED BY edges_stale WHERE valid_to IS NULL AND stale = 1)",
            [],
            |r| Ok(Stats { nodes: r.get(0)?, observations: r.get(1)?, edges: r.get(2)?, stale: r.get(3)? }),
        )?)
    }

    // ----- reads

    /// Search the graph and return one compact, ranked block: matching entities with
    /// their facts and relations, plus their neighborhood up to `depth` hops.
    pub fn recall(&self, query: &str, opts: RecallOpts) -> Result<String> {
        let depth = opts.depth.min(2);
        let limit = opts.limit.clamp(1, 25);
        let budget_chars = opts.budget_tokens.clamp(200, 20_000) * 4;

        // 1. Seeds: exact id/alias match, then full-text hits on entities and facts.
        let mut score: HashMap<String, f64> = HashMap::new();
        let mut matched_obs: HashMap<String, Vec<i64>> = HashMap::new();
        let exact = self.resolve(query)?;
        // A bare id or alias ("svc:auth") is a lookup, not a search: skip full-text.
        let lookup_only = exact.is_some() && !query.trim().contains(char::is_whitespace);
        if let Some(id) = exact {
            score.insert(id, 1000.0);
        }
        if let Some(toks) = fts_tokens(query).filter(|_| !lookup_only) {
            let mut seen_rows = std::collections::HashSet::new();
            // Entries containing every term: precise, and cheap to rank.
            let all = self.fts_hits(&toks.join(" AND "))?;
            self.absorb_hits(all, 2.0, &mut seen_rows, &mut score, &mut matched_obs)?;
            // Too few? Widen to any term, minus terms so common that ranking them is noise.
            if toks.len() > 1 && score.len() < limit {
                let selective = self.selective_terms(&toks)?;
                let any = self.fts_hits(&selective.join(" OR "))?;
                self.absorb_hits(any, 1.0, &mut seen_rows, &mut score, &mut matched_obs)?;
            }
        }
        if score.is_empty() {
            return self.no_match(query);
        }
        let mut seeds: Vec<(String, f64)> = score.into_iter().collect();
        seeds.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        seeds.truncate(limit);

        // 2. Expand the neighborhood breadth-first along current edges.
        //
        // The graph may contain cycles (A depends_on B, B calls A) and self-loops; that is
        // valid data. The walk is still guaranteed to terminate, and visits each entity at
        // most once, because of four independent bounds:
        //   - `seen`: a node enters the frontier only the first time it is reached, so a
        //     cycle can never re-expand a node;
        //   - `depth` <= 2 outer iterations;
        //   - at most 24 neighbors fetched per node (SQL LIMIT), so hubs can't explode;
        //   - at most `limit * 4` nodes in total.
        // This is the only graph traversal in cairn; nothing else follows edges.
        let mut order: Vec<(String, f64, bool)> =
            seeds.iter().map(|(id, s)| (id.clone(), *s, true)).collect();
        let mut seen: std::collections::HashSet<String> =
            seeds.iter().map(|(id, _)| id.clone()).collect();
        let mut frontier: Vec<(String, f64)> = seeds.clone();
        let max_nodes = limit * 4;
        {
            let mut nb = self.conn.prepare_cached(
                "SELECT dst FROM edges WHERE src = ?1 AND valid_to IS NULL
                 UNION SELECT src FROM edges WHERE dst = ?1 AND valid_to IS NULL LIMIT 24",
            )?;
            for d in 1..=depth {
                let mut next = Vec::new();
                for (id, s) in &frontier {
                    let ns: Vec<String> = nb
                        .query_map([id], |r| r.get(0))?
                        .collect::<std::result::Result<_, _>>()?;
                    for n in ns {
                        if order.len() >= max_nodes {
                            break;
                        }
                        if seen.insert(n.clone()) {
                            let ns_score = s * 0.35 / d as f64;
                            order.push((n.clone(), ns_score, false));
                            next.push((n, ns_score));
                        }
                    }
                }
                frontier = next;
            }
        }

        // 3. Render within budget.
        let mut out = String::new();
        let mut rendered_seeds = Vec::new();
        let mut truncated = 0usize;
        for (id, _, is_seed) in &order {
            let block = self.render_node(
                id,
                *is_seed,
                matched_obs.get(id).map(Vec::as_slice).unwrap_or(&[]),
            )?;
            if !out.is_empty() && out.len() + block.len() > budget_chars {
                truncated += 1;
                continue;
            }
            out.push_str(&block);
            if *is_seed {
                rendered_seeds.push(id.clone());
            }
        }
        if truncated > 0 {
            let _ = writeln!(
                out,
                "\n(+{truncated} related entities omitted for budget; raise budget_tokens or recall them by id)"
            );
        }
        let _ = write!(out, "\n[~{} tokens]", est_tokens(out.len()));

        // 4. Usage feeds the session brief ranking.
        // One transaction for all bumps: a single commit instead of one per entity.
        let t = now();
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut bump = self.conn.prepare_cached(
                "UPDATE nodes SET access_count = access_count + 1, accessed_at = ?2 WHERE id = ?1",
            )?;
            for id in rendered_seeds {
                bump.execute(params![id, t])?;
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// Capped, unranked match count: cheap, because it never computes bm25.
    fn fts_count(&self, fts_query: &str, cap: i64) -> Result<i64> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT count(*) FROM (SELECT 1 FROM fts WHERE fts MATCH ?1 LIMIT ?2)",
        )?;
        Ok(stmt.query_row(params![fts_query, cap], |r| r.get(0))?)
    }

    /// Top hits by bm25. FTS5 scores every match before applying a LIMIT, so for a
    /// query matching more than `COMMON` entries only the newest 400 are scored.
    /// That bounds the cost on large graphs; such broad queries are low-signal anyway.
    fn fts_hits(&self, fts_query: &str) -> Result<Vec<(i64, f64)>> {
        let sql = if self.fts_count(fts_query, COMMON + 1)? <= COMMON {
            "SELECT rowid, bm25(fts) FROM fts WHERE fts MATCH ?1 ORDER BY rank LIMIT 80"
        } else {
            "SELECT rowid, bm25(fts) FROM fts WHERE fts MATCH ?1 ORDER BY rowid DESC LIMIT 400"
        };
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows: Vec<(i64, f64)> = stmt
            .query_map([fts_query], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        rows.sort_by(|a, b| a.1.total_cmp(&b.1));
        rows.truncate(80);
        Ok(rows)
    }

    /// Terms matching at most `COMMON` entries, so OR-widening is driven by the
    /// distinctive words of a query rather than the ubiquitous ones.
    fn selective_terms(&self, toks: &[String]) -> Result<Vec<String>> {
        let mut keep = Vec::new();
        for t in toks {
            let n = self.fts_count(t, COMMON + 1)?;
            if n > 0 && n <= COMMON {
                keep.push(t.clone());
            }
        }
        Ok(if keep.is_empty() { toks.to_vec() } else { keep })
    }

    /// Fold FTS hits into per-entity scores. Entity rows have even FTS rowids, facts odd.
    fn absorb_hits(
        &self,
        hits: Vec<(i64, f64)>,
        weight: f64,
        seen_rows: &mut std::collections::HashSet<i64>,
        score: &mut HashMap<String, f64>,
        matched_obs: &mut HashMap<String, Vec<i64>>,
    ) -> Result<()> {
        let mut node_by_rowid = self
            .conn
            .prepare_cached("SELECT id FROM nodes WHERE rowid = ?1")?;
        let mut node_by_obs = self.conn.prepare_cached(
            "SELECT node_id FROM observations WHERE id = ?1 AND valid_to IS NULL",
        )?;
        for (rowid, bm) in hits {
            if !seen_rows.insert(rowid) {
                continue;
            }
            let s = -bm * weight; // bm25() is lower-is-better
            let (node, w) = if rowid % 2 == 0 {
                match node_by_rowid
                    .query_row([rowid / 2], |r| r.get::<_, String>(0))
                    .optional()?
                {
                    Some(n) => (n, 1.5),
                    None => continue,
                }
            } else {
                let oid = (rowid - 1) / 2;
                match node_by_obs
                    .query_row([oid], |r| r.get::<_, String>(0))
                    .optional()?
                {
                    Some(n) => {
                        matched_obs.entry(n.clone()).or_default().push(oid);
                        (n, 1.0)
                    }
                    None => continue,
                }
            };
            // The best hit counts fully; further hits on the same entity add a little.
            let e = score.entry(node).or_insert(0.0);
            *e = if *e == 0.0 {
                s * w
            } else {
                e.max(s * w) + 0.25 * s * w
            };
        }
        Ok(())
    }

    fn render_node(&self, id: &str, is_seed: bool, matched: &[i64]) -> Result<String> {
        let (name, kind, summary, pinned): (String, String, Option<String>, bool) = self
            .conn
            .prepare_cached("SELECT name, type, summary, pinned FROM nodes WHERE id = ?1")?
            .query_row([id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
            })?;
        let mut s = String::new();
        let marker = if is_seed { "###" } else { "####" };
        let title = if name == id {
            format!("`{id}`")
        } else {
            format!("{name} `{id}`")
        };
        let _ = writeln!(
            s,
            "{marker} {title} · {kind}{}",
            if pinned { " · pinned" } else { "" }
        );
        if let Some(sum) = summary.filter(|x| !x.is_empty()) {
            let _ = writeln!(s, "{sum}");
        }

        // Facts: text matches first, then newest.
        let cap = if is_seed { 12 } else { 3 };
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, text, source, stale FROM observations
             WHERE node_id = ?1 AND valid_to IS NULL ORDER BY created_at DESC, id DESC LIMIT 200",
        )?;
        let mut facts: Vec<(i64, String, Option<String>, bool)> = stmt
            .query_map([id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let total = facts.len();
        facts.sort_by_key(|f| !matched.contains(&f.0));
        for (oid, text, source, stale) in facts.iter().take(cap) {
            let _ = write!(s, "- {text} (#{oid}");
            if let Some(src) = source {
                let _ = write!(s, ", {src}");
            }
            let _ = writeln!(
                s,
                "){}",
                if *stale {
                    " ⚠ stale: source changed since"
                } else {
                    ""
                }
            );
        }
        if total > cap {
            let _ = writeln!(
                s,
                "- …{} more facts (recall `{id}` to see them)",
                total - cap
            );
        }

        if is_seed {
            let mut rels = self.conn.prepare_cached(
                "SELECT e.rel, e.dst, n.name, 1, e.stale FROM edges e JOIN nodes n ON n.id = e.dst
                   WHERE e.src = ?1 AND e.valid_to IS NULL
                 UNION ALL
                 SELECT e.rel, e.src, n.name, 0, e.stale FROM edges e JOIN nodes n ON n.id = e.src
                   WHERE e.dst = ?1 AND e.valid_to IS NULL
                 LIMIT 16",
            )?;
            let rows: Vec<(String, String, String, bool, bool)> = rels
                .query_map([id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, i64>(3)? == 1,
                        r.get::<_, i64>(4)? != 0,
                    ))
                })?
                .collect::<std::result::Result<_, _>>()?;
            for (rel, other, other_name, out_dir, stale) in rows {
                let warn = if stale { " ⚠ stale" } else { "" };
                let label = if other_name == other {
                    format!("`{other}`")
                } else {
                    format!("{other_name} `{other}`")
                };
                if out_dir {
                    let _ = writeln!(s, "→ {rel} → {label}{warn}");
                } else {
                    let _ = writeln!(s, "← {rel} ← {label}{warn}");
                }
            }
        }
        s.push('\n');
        Ok(s)
    }

    fn no_match(&self, query: &str) -> Result<String> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, type FROM nodes ORDER BY pinned DESC, access_count DESC, updated_at DESC LIMIT 12",
        )?;
        let top: Vec<String> = stmt
            .query_map([], |r| {
                Ok(format!(
                    "`{}` ({})",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                ))
            })?
            .collect::<std::result::Result<_, _>>()?;
        if top.is_empty() {
            return Ok(format!("No match for \"{query}\": the graph is empty."));
        }
        Ok(format!(
            "No match for \"{query}\". Nothing cached on this yet. Most-used entities: {}",
            top.join(", ")
        ))
    }
}
