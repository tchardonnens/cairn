//! Graph operations: write (remember / supersede / forget) and read (recall).

use crate::db::{Result, meta_get, meta_set, write_tx};
use crate::embed::{EmbedHandle, EmbedState, Embedder};
use crate::index::index_row;
use crate::search::{self, Allowed, Filter, Mode, SearchOpts};
use crate::util::{est_tokens, norm_text, now, retrieval_source, slug_id, slug_rel, source_path};
use crate::vector::VecIndex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

const SEARCH_TEXT_VERSION: &str = "3";

fn observation_search_text(text: &str, source: Option<&str>, source_path: Option<&str>) -> String {
    match retrieval_source(source, source_path) {
        Some(source) => format!("{text}\n{source}"),
        None => text.to_string(),
    }
}

pub struct Store {
    pub conn: Connection,
    /// Project root, used to turn absolute source paths into repo-relative ones.
    pub root: PathBuf,
    /// Embedding model; may still be loading, or off.
    pub embed: EmbedHandle,
    /// Vector index, loaded on the first semantic query and refreshed incrementally.
    vindex: RefCell<Option<VecIndex>>,
    /// Wakes the background embedding worker after writes.
    notify: Option<Sender<()>>,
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

#[derive(Debug, Clone)]
pub struct RecallOpts {
    pub depth: u8,
    pub limit: usize,
    pub budget_tokens: usize,
    pub mode: Mode,
    pub filter: Filter,
    pub case_sensitive: bool,
}

impl Default for RecallOpts {
    fn default() -> Self {
        Self {
            depth: 1,
            limit: 6,
            budget_tokens: 1500,
            mode: Mode::Hybrid,
            filter: Filter::default(),
            case_sensitive: false,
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
        Self {
            conn,
            root,
            embed: EmbedHandle::off(),
            vindex: RefCell::new(None),
            notify: None,
        }
    }

    /// An in-memory copy of the graph at `src` as it stood at unix time `t`: entities and
    /// facts recorded before `t`, with facts retired after `t` live again. For replay evals;
    /// forgotten rows are gone for good and access counts start at zero.
    pub fn as_of(src: &Path, t: i64, root: PathBuf) -> Result<Self> {
        let conn = crate::db::open_in_memory()?;
        conn.execute("ATTACH DATABASE ?1 AS src", [src.to_string_lossy()])?;
        let tx = crate::db::write_tx(&conn)?;
        conn.execute(
            "INSERT INTO nodes(rowid, id, name, type, summary, created_at, updated_at, pinned)
             SELECT rowid, id, name, type, summary, created_at, updated_at, pinned FROM src.nodes n
             WHERE n.created_at < ?1
                OR EXISTS (SELECT 1 FROM src.observations o WHERE o.node_id = n.id AND o.created_at < ?1)",
            [t],
        )?;
        conn.execute_batch(
            "INSERT INTO aliases SELECT a.alias, a.node_id FROM src.aliases a
             WHERE a.node_id IN (SELECT id FROM main.nodes);",
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO observations(id, node_id, text, norm, source, source_path, created_at)
             SELECT id, node_id, text, norm, source, source_path, created_at FROM src.observations
             WHERE created_at < ?1 AND (valid_to IS NULL OR valid_to > ?1)
               AND node_id IN (SELECT id FROM main.nodes)",
            [t],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO edges(id, src, rel, dst, source, source_path, created_at)
             SELECT id, src, rel, dst, source, source_path, created_at FROM src.edges
             WHERE created_at < ?1 AND (valid_to IS NULL OR valid_to > ?1)
               AND src IN (SELECT id FROM main.nodes) AND dst IN (SELECT id FROM main.nodes)",
            [t],
        )?;
        // Last change as of `t`: the newest fact or relation kept, else creation.
        conn.execute_batch(
            "UPDATE nodes SET updated_at = max(created_at,
               coalesce((SELECT max(created_at) FROM observations o WHERE o.node_id = nodes.id), 0),
               coalesce((SELECT max(created_at) FROM edges e WHERE e.src = nodes.id OR e.dst = nodes.id), 0))",
        )?;
        tx.commit()?;
        conn.execute_batch("DETACH DATABASE src")?;
        let store = Self::new(conn, root);
        let tx = crate::db::write_tx(&store.conn)?;
        let ids: Vec<String> = store
            .conn
            .prepare("SELECT id FROM nodes")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for id in ids {
            store.reindex_node(&id, false)?;
        }
        let facts: Vec<(i64, String, Option<String>, Option<String>)> = store
            .conn
            .prepare("SELECT id, text, source, source_path FROM observations")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (id, text, source, source_path) in facts {
            let body = observation_search_text(&text, source.as_deref(), source_path.as_deref());
            store.set_text(id * 2 + 1, Some(&body))?;
        }
        tx.commit()?;
        Ok(store)
    }

    pub fn with_embedder(mut self, embed: EmbedHandle) -> Self {
        self.embed = embed;
        self
    }

    pub fn with_notify(mut self, tx: Sender<()>) -> Self {
        self.notify = Some(tx);
        self
    }

    /// Set or clear a row's searchable text, keeping the in-memory vector index in sync.
    fn set_text(&self, rowid: i64, body: Option<&str>) -> Result<()> {
        if index_row(&self.conn, rowid, body)?
            && let Some(v) = self.vindex.borrow_mut().as_mut()
        {
            v.remove(rowid);
        }
        Ok(())
    }

    /// Rebuild source-aware fact search text once for databases created by older versions.
    fn ensure_search_text(&self) -> Result<()> {
        if meta_get(&self.conn, "search_text_version").as_deref() == Some(SEARCH_TEXT_VERSION) {
            return Ok(());
        }
        let tx = write_tx(&self.conn)?;
        if meta_get(&self.conn, "search_text_version").as_deref() != Some(SEARCH_TEXT_VERSION) {
            let rows: Vec<(i64, String, Option<String>, Option<String>)> = self
                .conn
                .prepare(
                    "SELECT id, text, source, source_path FROM observations
                     WHERE valid_to IS NULL AND (source IS NOT NULL OR source_path IS NOT NULL)",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<_, _>>()?;
            for (id, text, source, source_path) in rows {
                let body =
                    observation_search_text(&text, source.as_deref(), source_path.as_deref());
                self.set_text(id * 2 + 1, Some(&body))?;
            }
            meta_set(&self.conn, "search_text_version", SEARCH_TEXT_VERSION)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn after_write(&self) {
        if let Some(tx) = &self.notify {
            let _ = tx.send(());
        }
    }

    /// Embed every queued row now, on this connection (CLI, tests). Returns rows embedded.
    pub fn embed_pending(&self) -> Result<usize> {
        match self.embed.get() {
            Some(e) => crate::embed::drain_pending(&self.conn, e.as_ref()),
            None => Ok(0),
        }
    }

    /// The embedder for a query, or why the semantic channel can't run: "off",
    /// "warming up", or "unavailable: …".
    pub fn query_embedder(&self) -> std::result::Result<std::sync::Arc<dyn Embedder>, String> {
        match self.embed.state() {
            EmbedState::Ready(_) => Ok(self.embed.get().expect("ready")),
            EmbedState::Loading => Err("warming up (model loading)".into()),
            EmbedState::Off => Err("off".into()),
            EmbedState::Failed(why) => Err(format!("unavailable: {why}")),
        }
    }

    /// Nearest rows to the embedded query `q`. `Ok(Err(reason))` when nothing is
    /// embedded yet.
    pub fn semantic_hits(
        &self,
        q: &[f32],
        k: usize,
        allowed: Option<&Allowed>,
    ) -> Result<std::result::Result<Vec<i64>, String>> {
        {
            let mut slot = self.vindex.borrow_mut();
            let fresh = match slot.as_mut() {
                Some(v) => v.refresh(&self.conn)?,
                None => false,
            };
            if !fresh {
                *slot = VecIndex::load(&self.conn)?;
            }
        }
        let slot = self.vindex.borrow();
        let Some(idx) = slot.as_ref().filter(|v| !v.is_empty()) else {
            return Ok(Err("warming up (nothing embedded yet)".into()));
        };
        let allow_fn = |r: i64| allowed.is_none_or(|a| a.maybe_admits(r));
        let hits = idx.search(
            q,
            k,
            if allowed.is_some() {
                Some(&allow_fn)
            } else {
                None
            },
        );
        // Keep only meaningfully similar rows: an absolute floor, and within reach of the best.
        let floor: f32 = std::env::var("CAIRN_MIN_SIM")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.3);
        let top = hits.first().map(|h| h.1).unwrap_or(0.0);
        Ok(Ok(hits
            .into_iter()
            .filter(|(_, s)| *s >= floor && *s >= top * 0.6)
            .map(|(r, _)| r)
            .collect()))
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
        if let Some(h) = stmt.query_row([&id], |r| r.get(0)).optional()? {
            return Ok(Some(h));
        }
        // Any spelling of a PR (`pr:repo-12`, `repo#12`, a URL) finds the canonical entity.
        match crate::pr::canonical_id(self, reference)? {
            Some(c) if c != id => self.resolve(&c),
            _ => Ok(None),
        }
    }

    pub(crate) fn node_rowid(&self, id: &str) -> Result<i64> {
        Ok(self
            .conn
            .prepare_cached("SELECT rowid FROM nodes WHERE id = ?1")?
            .query_row([id], |r| r.get(0))?)
    }

    /// Rebuild the FTS row describing a node (id, name, type, summary, aliases).
    pub(crate) fn reindex_node(&self, id: &str, reembed_observations: bool) -> Result<()> {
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
        self.set_text(rowid * 2, Some(&body))?;
        if reembed_observations {
            self.reembed_observations(id)?;
        }
        Ok(())
    }

    /// Entity metadata is part of every observation vector, but not its FTS text.
    fn reembed_observations(&self, id: &str) -> Result<()> {
        let rowids: Vec<i64> = self
            .conn
            .prepare_cached(
                "SELECT id * 2 + 1 FROM observations WHERE node_id = ?1 AND valid_to IS NULL",
            )?
            .query_map([id], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        let mut delete = self
            .conn
            .prepare_cached("DELETE FROM vecs WHERE rowid = ?1")?;
        let mut queue = self
            .conn
            .prepare_cached("INSERT OR IGNORE INTO pending(rowid) VALUES (?1)")?;
        for rowid in rowids {
            delete.execute([rowid])?;
            queue.execute([rowid])?;
            if let Some(index) = self.vindex.borrow_mut().as_mut() {
                index.remove(rowid);
            }
        }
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
        // An id that matches an existing alias refers to that entity; a new PR gets the
        // canonical `pr:owner/repo#n` id, keeping the spelling it was given as an alias.
        let pr_id = crate::pr::canonical_id(self, &e.id)?;
        let id = match self.resolve(&e.id)? {
            Some(existing) => existing,
            None => pr_id.clone().unwrap_or(id),
        };
        let old_context: Option<(String, String, String, Option<String>)> = self
            .conn
            .prepare_cached("SELECT id, name, type, summary FROM nodes WHERE id = ?1")?
            .query_row([&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()?;
        let exists = old_context.is_some();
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
            let kind = match e.kind.as_deref().map(slug_rel).filter(|k| !k.is_empty()) {
                _ if pr_id.is_some() => crate::pr::PR_TYPE.to_string(),
                Some(k) => k,
                None => type_from_prefix(&id),
            };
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
        if pr_id.is_some() {
            self.add_alias(&e.id, &id)?;
        }
        for a in &e.aliases {
            self.add_alias(a, &id)?;
        }
        let new_context: (String, String, String, Option<String>) = self
            .conn
            .prepare_cached("SELECT id, name, type, summary FROM nodes WHERE id = ?1")?
            .query_row([&id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        self.reindex_node(&id, old_context.as_ref() != Some(&new_context))?;
        Ok((id, !exists))
    }

    /// Resolve a reference, creating a bare entity when it doesn't exist yet.
    fn ensure_entity(&self, reference: &str, report: &mut RememberReport) -> Result<String> {
        if let Some(id) = self.resolve(reference)? {
            return Ok(id);
        }
        let slug = slug_id(reference);
        if crate::pr::canonical_id(self, reference)?.is_none() {
            if !slug.contains(':') {
                return Err(format!(
                    "unknown entity `{reference}`: use a namespaced id like `svc:{slug}`, or declare it in `entities` with a type"
                )
                .into());
            }
            if let Some(near) = self.near_duplicate(&slug)? {
                return Err(format!(
                    "unknown entity `{reference}`; did you mean `{near}`? Use that id, or declare `{reference}` in `entities` to create it"
                )
                .into());
            }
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

    /// An existing id that `id` most likely misspells: the same name under another
    /// prefix (`task:con-1` vs `issue:con-1`), or a small typo with the same numbers.
    fn near_duplicate(&self, id: &str) -> Result<Option<String>> {
        let Some((prefix, name)) = id.split_once(':') else {
            return Ok(None);
        };
        let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
        let ids: Vec<String> = self
            .conn
            .prepare_cached("SELECT id FROM nodes WHERE id LIKE ?1 || ':%' OR id LIKE '%:' || ?2")?
            .query_map(params![prefix, name], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(ids.into_iter().find(|other| {
            let Some((p, n)) = other.split_once(':') else {
                return false;
            };
            (n == name && p != prefix)
                || (p == prefix
                    && name.len() >= 6
                    && digits(n) == digits(name)
                    && crate::util::osa_distance(n, name, 2).is_some())
        }))
    }

    /// Add a fact to an entity. Returns `Some(id)` when new, `None` when it was
    /// already known (in which case it is re-confirmed: its stale flag is cleared).
    pub fn add_observation(
        &self,
        node_id: &str,
        text: &str,
        source: Option<&str>,
    ) -> Result<Option<i64>> {
        let t = now();
        let text = strip_same_day(text.trim(), t);
        if text.is_empty() {
            return Err("observation text must not be empty".into());
        }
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
        let body = observation_search_text(text, source, spath.as_deref());
        self.set_text(id * 2 + 1, Some(&body))?;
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
        if let Some(o) = input.observations.iter().find(|o| {
            let t = o.text.trim_start();
            (t.starts_with("Opened by @") && !t.trim_end()[11..].contains(char::is_whitespace))
                || t.starts_with("Checks: ")
        }) {
            return Err(format!(
                "don't save `{}`: PR authors and CI checks go stale within hours; `gh pr view` has them live",
                o.text.trim()
            )
            .into());
        }
        let mut report = RememberReport::default();
        let tx = crate::db::write_tx(&self.conn)?;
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
        self.after_write();
        Ok(report)
    }

    /// Retire a fact (kept as history, no longer recalled) and optionally record its replacement.
    pub fn supersede_observation(
        &mut self,
        id: i64,
        new_text: Option<&str>,
        source: Option<&str>,
    ) -> Result<String> {
        let tx = crate::db::write_tx(&self.conn)?;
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
        self.set_text(id * 2 + 1, None)?;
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
        self.after_write();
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
        let tx = crate::db::write_tx(&self.conn)?;
        let rowid = self.node_rowid(&id)?;
        let fact_ids: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM observations WHERE node_id = ?1 AND valid_to IS NULL")?
            .query_map([&id], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for f in fact_ids {
            self.set_text(f * 2 + 1, None)?;
        }
        self.set_text(rowid * 2, None)?;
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
        let tx = crate::db::write_tx(&self.conn)?;
        self.set_text(id * 2 + 1, None)?;
        let n = self
            .conn
            .execute("DELETE FROM observations WHERE id = ?1", [id])?;
        tx.commit()?;
        if n == 0 {
            return Err(format!("no fact #{id}").into());
        }
        Ok(format!("Forgot fact #{id}."))
    }

    /// Fold entity `from` into `into`: its facts, relations and aliases move over (facts
    /// `into` already has are dropped), `from`'s id becomes an alias, and `from` is deleted.
    pub fn merge_entity(&self, from: &str, into: &str) -> Result<()> {
        if from == into {
            return Ok(());
        }
        let c = &self.conn;
        let dup_facts: Vec<i64> = c
            .prepare(
                "SELECT a.id FROM observations a JOIN observations b
                   ON b.node_id = ?2 AND b.norm = a.norm AND b.valid_to IS NULL
                 WHERE a.node_id = ?1 AND a.valid_to IS NULL",
            )?
            .query_map(params![from, into], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for id in dup_facts {
            self.set_text(id * 2 + 1, None)?;
            c.execute("DELETE FROM observations WHERE id = ?1", [id])?;
        }
        c.execute(
            "UPDATE observations SET node_id = ?2 WHERE node_id = ?1",
            params![from, into],
        )?;
        // Relations: drop the ones `into` already has (or that would become self-loops).
        c.execute(
            "DELETE FROM edges WHERE valid_to IS NULL AND (
               (src = ?1 AND (dst = ?2 OR EXISTS (SELECT 1 FROM edges x WHERE x.valid_to IS NULL
                  AND x.src = ?2 AND x.rel = edges.rel AND x.dst = edges.dst)))
            OR (dst = ?1 AND (src = ?2 OR EXISTS (SELECT 1 FROM edges x WHERE x.valid_to IS NULL
                  AND x.dst = ?2 AND x.rel = edges.rel AND x.src = edges.src))))",
            params![from, into],
        )?;
        c.execute(
            "UPDATE edges SET src = ?2 WHERE src = ?1",
            params![from, into],
        )?;
        c.execute(
            "UPDATE edges SET dst = ?2 WHERE dst = ?1",
            params![from, into],
        )?;
        c.execute(
            "UPDATE OR IGNORE aliases SET node_id = ?2 WHERE node_id = ?1",
            params![from, into],
        )?;
        let (name, rowid): (String, i64) =
            c.query_row("SELECT name, rowid FROM nodes WHERE id = ?1", [from], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        self.set_text(rowid * 2, None)?;
        c.execute("DELETE FROM nodes WHERE id = ?1", [from])?;
        self.add_alias(from, into)?;
        if name != from {
            self.add_alias(&name, into)?;
        }
        self.reindex_node(into, true)
    }

    /// Repair what older versions let in: PR entities under non-canonical ids or types,
    /// prefixed entities typed `thing`, PR boilerplate, status notes and dated snapshots on PRs
    /// closed over a week ago, and entities with neither facts nor relations.
    /// Returns one line per change; `apply` false only reports.
    pub fn tidy(&self, apply: bool) -> Result<Vec<String>> {
        let mut log = Vec::new();
        let tx = crate::db::write_tx(&self.conn)?;
        let nodes: Vec<(String, String)> = self
            .conn
            .prepare("SELECT id, type FROM nodes ORDER BY created_at")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        for (id, kind) in &nodes {
            if !id.starts_with("pr:") {
                continue;
            }
            let Some(canon) = crate::pr::canonical_id(self, id)? else {
                continue;
            };
            let mut merged = false;
            if &canon != id {
                let exists = self
                    .conn
                    .query_row("SELECT 1 FROM nodes WHERE id = ?1", [&canon], |_| Ok(()))
                    .optional()?
                    .is_some();
                log.push(if exists {
                    format!("merge `{id}` into `{canon}`")
                } else {
                    format!("rename `{id}` to `{canon}`")
                });
                merged = exists;
                if apply {
                    if exists {
                        self.merge_entity(id, &canon)?;
                    } else {
                        self.conn.execute(
                            "UPDATE nodes SET id = ?2 WHERE id = ?1",
                            params![id, canon],
                        )?;
                        self.add_alias(id, &canon)?;
                        self.reindex_node(&canon, true)?;
                    }
                }
            }
            if !merged && kind != crate::pr::PR_TYPE {
                log.push(format!("type `{canon}` as {}", crate::pr::PR_TYPE));
                if apply {
                    self.conn.execute(
                        "UPDATE nodes SET type = ?2 WHERE id = ?1",
                        params![canon, crate::pr::PR_TYPE],
                    )?;
                    self.reindex_node(&canon, true)?;
                }
            }
        }
        let things: Vec<String> = self
            .conn
            .prepare("SELECT id FROM nodes WHERE type = 'thing' AND id NOT LIKE 'pr:%'")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for id in things {
            let t = type_from_prefix(&id);
            if t != "thing" {
                log.push(format!("type `{id}` as {t}"));
                if apply {
                    self.conn
                        .execute("UPDATE nodes SET type = ?2 WHERE id = ?1", params![id, t])?;
                    self.reindex_node(&id, true)?;
                }
            }
        }
        // PR boilerplate cairn no longer writes, and status notes on PRs merged or
        // closed over a week ago: retire them (kept as history).
        let week_ago = now() - 7 * 86_400;
        let noise: Vec<(i64, String, String)> = self
            .conn
            .prepare(
                "SELECT o.id, o.node_id, o.text FROM observations o JOIN nodes n ON n.id = o.node_id
                  WHERE n.type = ?1 AND o.valid_to IS NULL AND (
                    o.text LIKE 'Checks: %'
                    OR (o.text LIKE 'Opened by @%' AND instr(trim(substr(o.text, 12)), ' ') = 0)
                    OR ((o.text LIKE 'Status:%' OR o.text LIKE 'Next:%' OR o.text LIKE 'Blocked:%'
                         OR o.text LIKE 'As of %' OR o.text GLOB '20[0-9][0-9]-[01][0-9]-[0-3][0-9]*')
                        AND EXISTS (SELECT 1 FROM observations st WHERE st.node_id = o.node_id
                          AND st.valid_to IS NULL AND st.created_at < ?2
                          AND (st.text LIKE 'State: merged%' OR st.text LIKE 'State: closed%'))))
                  ORDER BY o.id",
            )?
            .query_map(params![crate::pr::PR_TYPE, week_ago], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        for (oid, node, text) in noise {
            let short: String = text.chars().take(60).collect();
            log.push(format!("retire #{oid} on `{node}`: {short}"));
            if apply {
                self.conn.execute(
                    "UPDATE observations SET valid_to = ?2 WHERE id = ?1",
                    params![oid, now()],
                )?;
                self.set_text(oid * 2 + 1, None)?;
            }
        }
        let orphans: Vec<String> = self
            .conn
            .prepare(
                "SELECT id FROM nodes n WHERE pinned = 0
                   AND NOT EXISTS (SELECT 1 FROM observations o WHERE o.node_id = n.id AND o.valid_to IS NULL)
                   AND NOT EXISTS (SELECT 1 FROM edges e WHERE (e.src = n.id OR e.dst = n.id) AND e.valid_to IS NULL)",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        for id in orphans {
            log.push(format!("delete empty `{id}` (no facts, no relations)"));
            if apply {
                let rowid = self.node_rowid(&id)?;
                self.set_text(rowid * 2, None)?;
                self.conn
                    .execute("DELETE FROM nodes WHERE id = ?1", [&id])?;
            }
        }
        tx.commit()?;
        if apply {
            self.after_write();
        }
        Ok(log)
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
        self.ensure_search_text()?;
        let depth = opts.depth.min(2);
        let limit = opts.limit.clamp(1, 25);
        let budget_chars = opts.budget_tokens.clamp(200, 20_000) * 4;

        // 1. Seeds from hybrid retrieval (exact, keyword, semantic; metadata-filtered).
        let hits = search::search(
            self,
            query,
            &SearchOpts {
                mode: opts.mode,
                limit,
                filter: &opts.filter,
                case_sensitive: opts.case_sensitive,
            },
        )?;
        if hits.seeds.is_empty() {
            return self.no_match(query, &opts, &hits);
        }
        let seeds = hits.seeds.clone();
        let matched_obs = &hits.matched;
        let relation_edges = &hits.relation_edges;
        // Filtered listings stay focused: no neighborhood expansion.
        let depth = if query.trim().is_empty() { 0 } else { depth };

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
        if !hits.notes.is_empty() {
            let _ = writeln!(out, "> {}\n", hits.notes.join(" · "));
        }
        let mut rendered_seeds = Vec::new();
        let mut truncated = 0usize;
        // A filter-only listing is a brief: fewer facts per entity, and entities past the
        // budget still get a one-line index entry instead of vanishing.
        let listing = query.trim().is_empty();
        let mut index: Vec<String> = Vec::new();
        let mut index_chars = 0usize;
        for (id, _, is_seed) in &order {
            let block = self.render_node(
                id,
                *is_seed,
                matched_obs.get(id).map(Vec::as_slice).unwrap_or(&[]),
                *is_seed && hits.only_matched_facts,
                is_seed.then(|| relation_edges.get(id).copied()).flatten(),
                // The best match gets room for detail; the rest stay short so more entities fit.
                if listing || !rendered_seeds.is_empty() {
                    4
                } else {
                    12
                },
            )?;
            if !out.is_empty() && out.len() + block.len() > budget_chars {
                // Past the budget an entity still gets a one-line index entry (until a
                // quarter-budget cap), so it can be recalled by id instead of vanishing.
                if (listing || index_chars < budget_chars / 4) && (*is_seed || !listing) {
                    let line = self.index_line(id)?;
                    index_chars += line.len();
                    index.push(line);
                } else {
                    truncated += 1;
                }
                continue;
            }
            out.push_str(&block);
            if *is_seed {
                rendered_seeds.push(id.clone());
            }
        }
        if !index.is_empty() {
            let _ = writeln!(out, "Also matching (recall by id for facts):");
            for line in &index {
                let _ = writeln!(out, "{line}");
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
        let tx = crate::db::write_tx(&self.conn)?;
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

    /// One line for an entity in a listing's overflow index: name, id, type, the state
    /// line it is tracked by (`Status:`/`State:`) or its summary.
    fn index_line(&self, id: &str) -> Result<String> {
        let (name, kind, summary): (String, String, Option<String>) = self
            .conn
            .prepare_cached("SELECT name, type, summary FROM nodes WHERE id = ?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let status: Option<String> = self
            .conn
            .prepare_cached(
                "SELECT text FROM observations WHERE node_id = ?1 AND valid_to IS NULL
                 AND (text LIKE 'Status:%' OR text LIKE 'State:%') ORDER BY id DESC LIMIT 1",
            )?
            .query_row([id], |r| r.get(0))
            .optional()?;
        let title = if name == id {
            format!("`{id}`")
        } else {
            format!("{name} `{id}`")
        };
        let mut line = format!("- {title} · {kind}");
        if let Some(x) = status.or(summary).filter(|x| !x.is_empty()) {
            let short: String = x.chars().take(100).collect();
            let _ = write!(line, " · {short}");
        }
        Ok(line)
    }

    fn render_node(
        &self,
        id: &str,
        is_seed: bool,
        matched: &[i64],
        only_matched: bool,
        relation_edge: Option<i64>,
        seed_cap: usize,
    ) -> Result<String> {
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

        // Facts: fetch ranked matches directly, even when they are older than the
        // newest-facts window, then fill the remaining slots with recent context.
        let cap = if is_seed { seed_cap } else { 3 };
        let mut facts: Vec<(i64, String, Option<String>, bool, i64)> = Vec::with_capacity(cap);
        let matched_ids: std::collections::HashSet<i64> = matched.iter().copied().collect();
        if !matched.is_empty() {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, text, source, stale, created_at FROM observations
                 WHERE id = ?1 AND node_id = ?2 AND valid_to IS NULL",
            )?;
            for oid in matched {
                if facts.len() == cap {
                    break;
                }
                if let Some(fact) = stmt
                    .query_row(params![oid, id], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get::<_, i64>(3)? != 0,
                            r.get(4)?,
                        ))
                    })
                    .optional()?
                {
                    facts.push(fact);
                }
            }
        }
        if !only_matched && facts.len() < cap {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, text, source, stale, created_at FROM observations
                 WHERE node_id = ?1 AND valid_to IS NULL
                 ORDER BY created_at DESC, id DESC LIMIT ?2",
            )?;
            let recent = stmt
                .query_map(params![id, (cap + matched_ids.len()) as i64], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, i64>(3)? != 0,
                        r.get(4)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            for fact in recent {
                if !matched_ids.contains(&fact.0) {
                    facts.push(fact);
                    if facts.len() == cap {
                        break;
                    }
                }
            }
        }
        let total = if only_matched {
            matched.len()
        } else {
            self.conn.query_row(
                "SELECT count(*) FROM observations WHERE node_id = ?1 AND valid_to IS NULL",
                [id],
                |r| r.get::<_, i64>(0).map(|n| n as usize),
            )?
        };
        for (oid, text, source, stale, at) in facts.iter().take(cap) {
            // The stored date, so facts don't need a hand-typed one.
            let _ = write!(s, "- {text} (#{oid}, {}", crate::backup::day_string(*at));
            if let Some(src) = source {
                let _ = write!(s, ", {src}");
            }
            let _ = writeln!(
                s,
                "){}",
                if *stale {
                    " ⚠ stale: may be outdated, verify"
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
                "SELECT rel, other, other_name, out_dir, stale FROM (
                   SELECT e.id edge_id, e.rel rel, e.dst other, n.name other_name,
                          1 out_dir, e.stale stale
                     FROM edges e JOIN nodes n ON n.id = e.dst
                    WHERE e.src = ?1 AND e.valid_to IS NULL
                   UNION ALL
                   SELECT e.id edge_id, e.rel rel, e.src other, n.name other_name,
                          0 out_dir, e.stale stale
                     FROM edges e JOIN nodes n ON n.id = e.src
                    WHERE e.dst = ?1 AND e.valid_to IS NULL
                 ) ORDER BY CASE WHEN edge_id = ?2 THEN 0 ELSE 1 END, edge_id LIMIT 16",
            )?;
            let rows: Vec<(String, String, String, bool, bool)> = rels
                .query_map(rusqlite::params![id, relation_edge], |r| {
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

    fn no_match(&self, query: &str, opts: &RecallOpts, hits: &search::Hits) -> Result<String> {
        let mut out = String::new();
        if !hits.notes.is_empty() {
            let _ = writeln!(out, "> {}", hits.notes.join(" · "));
        }
        let what = match opts.mode {
            Mode::Exact => "No exact match",
            _ => "No match",
        };
        let _ = write!(out, "{what} for \"{}\"", query.trim());
        if !opts.filter.is_empty() {
            let _ = write!(out, " with filter {}", opts.filter.describe());
        }
        out.push('.');
        if !hits.suggestions.is_empty() {
            let _ = write!(out, " Did you mean: {}?", hits.suggestions.join(", "));
            return Ok(out);
        }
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
            out.push_str(" The graph is empty.");
        } else {
            let _ = write!(
                out,
                " Nothing cached on this yet. Most-used entities: {}",
                top.join(", ")
            );
        }
        Ok(out)
    }
}

/// The type an unnamed entity gets from its id prefix: `svc:auth` -> `service`,
/// `incident:x` -> `incident`; `thing` when the id has no prefix.
fn type_from_prefix(id: &str) -> String {
    let Some((prefix, rest)) = id.split_once(':') else {
        return "thing".into();
    };
    let t = match prefix {
        "pr" => crate::pr::PR_TYPE,
        "svc" => "service",
        "mod" => "module",
        "db" => "database",
        "lib" => "library",
        "ticket" => "issue",
        p if !rest.is_empty() && !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase()) => p,
        _ => "thing",
    };
    t.to_string()
}

/// Drop a leading `2026-11-05: ` / `2026-11-05 — ` that only repeats the day the fact is
/// recorded; recall prints that date. A different day is real information and stays.
fn strip_same_day(text: &str, t: i64) -> &str {
    let day = crate::backup::day_string(t);
    match text.strip_prefix(day.as_str()) {
        Some(rest) if rest.starts_with([':', ' ', '-', '—', ',']) => {
            let rest = rest.trim_start_matches([':', ' ', '-', '—', ',']);
            if rest.is_empty() { text } else { rest }
        }
        _ => text,
    }
}
