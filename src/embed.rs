//! Text embeddings for semantic search.
//!
//! Providers, chosen with `CAIRN_EMBED`:
//! - `local` (default): an in-process model, picked by its config.json: a BERT encoder
//!   ([`crate::bert`], default `BAAI/bge-small-en-v1.5`, a few ms per query) or Model2Vec
//!   static embeddings (well under a millisecond, weaker on paraphrases).
//!   `CAIRN_EMBED_MODEL` is a Hugging Face repo or local folder, downloaded once by [`crate::hub`].
//! - `http`: any OpenAI-compatible `/v1/embeddings` endpoint (Mistral, OpenAI, Ollama…)
//!   via `CAIRN_EMBED_URL`, `CAIRN_EMBED_MODEL`, `CAIRN_EMBED_API_KEY`. Adds a network
//!   round trip to every query.
//! - `hash`: feature-hashed bag of words and character trigrams. Lexical, not semantic;
//!   for tests and fully offline use.
//! - `off`: no vectors; keyword, exact and metadata search still work.
//!
//! Loading never blocks a query: [`EmbedHandle`] loads in the background, and searches
//! simply skip the semantic channel until it is ready.

use crate::bert::Bert;
use crate::db::{Result, meta_get, meta_set};
use crate::util::retrieval_source;
use crate::vector::quantize;
use rusqlite::{Connection, params};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const DEFAULT_LOCAL_MODEL: &str = "BAAI/bge-small-en-v1.5";

pub trait Embedder: Send + Sync {
    /// Identity of the model; changing it re-embeds everything.
    fn id(&self) -> &str;
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    /// Embed a search query. Models trained with a query instruction add it here;
    /// stored documents never get one.
    fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        Ok(self.embed(&[query.to_string()])?.pop().unwrap_or_default())
    }
}

// ---------------------------------------------------------------- model2vec

pub struct Model2Vec {
    id: String,
    model: model2vec_rs::model::StaticModel,
}

impl Model2Vec {
    /// Load from a local folder or a Hugging Face repo id.
    pub fn load(repo_or_path: &str) -> Result<Self> {
        let dir = crate::hub::model_dir(repo_or_path)?;
        let model = model2vec_rs::model::StaticModel::from_pretrained(&dir, None, Some(true), None)
            .map_err(|e| format!("loading model2vec model `{repo_or_path}`: {e:#}"))?;
        Ok(Self {
            id: format!("model2vec:{repo_or_path}"),
            model,
        })
    }
}

impl Embedder for Model2Vec {
    fn id(&self) -> &str {
        &self.id
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        // The tokenizer reports failures by panicking; keep that from taking down the server.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.model.encode_with_args(texts, Some(256), 256)
        }))
        .map_err(|_| "model2vec failed to encode".into())
    }
}

// ---------------------------------------------------------------- http

pub struct Http {
    id: String,
    url: String,
    model: String,
    key: Option<String>,
    agent: ureq::Agent,
}

impl Http {
    pub fn new(url: String, model: String, key: Option<String>) -> Result<Self> {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(20))
            .try_proxy_from_env(true)
            .build();
        Ok(Self {
            id: format!("http:{url}#{model}"),
            url,
            model,
            key,
            agent,
        })
    }
}

impl Embedder for Http {
    fn id(&self) -> &str {
        &self.id
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut req = self
            .agent
            .post(&self.url)
            .set("Content-Type", "application/json");
        if let Some(k) = &self.key {
            req = req.set("Authorization", &format!("Bearer {k}"));
        }
        let resp: serde_json::Value = req
            .send_json(serde_json::json!({"model": self.model, "input": texts}))
            .map_err(|e| format!("embedding request failed: {e}"))?
            .into_json()?;
        let mut items: Vec<(usize, Vec<f32>)> = resp["data"]
            .as_array()
            .ok_or("embedding response has no `data` array")?
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let idx = d["index"].as_u64().map(|v| v as usize).unwrap_or(i);
                let v = d["embedding"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_f64())
                            .map(|x| x as f32)
                            .collect()
                    })
                    .unwrap_or_default();
                (idx, v)
            })
            .collect();
        items.sort_by_key(|(i, _)| *i);
        if items.len() != texts.len() {
            return Err(format!("expected {} embeddings, got {}", texts.len(), items.len()).into());
        }
        Ok(items.into_iter().map(|(_, v)| v).collect())
    }
}

// ---------------------------------------------------------------- hash

/// Deterministic feature-hashing embedder: words and character trigrams of words,
/// signed-hashed into `dim` buckets. Captures lexical overlap and small typos only.
pub struct Hash {
    id: String,
    dim: usize,
}

impl Hash {
    pub fn new(dim: usize) -> Self {
        Self {
            id: format!("hash:{dim}"),
            dim,
        }
    }
    fn bucket(&self, s: &str, v: &mut [f32], w: f32) {
        // FNV-1a
        let mut h: u64 = 0xcbf29ce484222325;
        for b in s.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        let sign = if h >> 63 == 0 { 1.0 } else { -1.0 };
        v[(h % self.dim as u64) as usize] += sign * w;
    }
}

impl Embedder for Hash {
    fn id(&self) -> &str {
        &self.id
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0f32; self.dim];
                for w in t
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                {
                    let w = w.to_lowercase();
                    self.bucket(&w, &mut v, 1.0);
                    let chars: Vec<char> = format!("^{w}$").chars().collect();
                    for g in chars.windows(3) {
                        self.bucket(&g.iter().collect::<String>(), &mut v, 0.5);
                    }
                }
                v
            })
            .collect())
    }
}

// ---------------------------------------------------------------- selection

/// Build the embedder configured by the environment. `Ok(None)` means vectors are off.
pub fn from_env() -> Result<Option<Arc<dyn Embedder>>> {
    let provider = std::env::var("CAIRN_EMBED").unwrap_or_else(|_| "local".into());
    let model = std::env::var("CAIRN_EMBED_MODEL")
        .ok()
        .filter(|m| !m.is_empty());
    Ok(match provider.as_str() {
        "off" | "none" | "0" => None,
        "hash" => Some(Arc::new(Hash::new(256))),
        "http" => {
            let url = std::env::var("CAIRN_EMBED_URL")
                .map_err(|_| "CAIRN_EMBED=http needs CAIRN_EMBED_URL")?;
            let model = model.ok_or("CAIRN_EMBED=http needs CAIRN_EMBED_MODEL")?;
            let key = std::env::var("CAIRN_EMBED_API_KEY")
                .ok()
                .filter(|k| !k.is_empty());
            Some(Arc::new(Http::new(url, model, key)?))
        }
        "local" => Some(load_local(model.as_deref().unwrap_or(DEFAULT_LOCAL_MODEL))?),
        other => {
            return Err(
                format!("unknown CAIRN_EMBED provider `{other}` (local, http, hash, off)").into(),
            );
        }
    })
}

type Loader = fn(&str) -> Result<Arc<dyn Embedder>>;

/// Local architectures by the `model_type` in the model's config.json. Anything else
/// is loaded as Model2Vec.
const LOCAL_MODELS: &[(&str, Loader)] = &[("bert", |m| Ok(Arc::new(Bert::load(m)?)))];

pub fn load_local(repo_or_path: &str) -> Result<Arc<dyn Embedder>> {
    let dir = crate::hub::model_dir(repo_or_path)?;
    let config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("config.json"))?)?;
    match LOCAL_MODELS
        .iter()
        .find(|(t, _)| config["model_type"].as_str() == Some(t))
    {
        Some((_, load)) => load(repo_or_path),
        None => Ok(Arc::new(Model2Vec::load(repo_or_path)?)),
    }
}

/// Remembers the vectors of recent queries, so an agent repeating a search doesn't
/// pay for the model again. Every embedder in an [`EmbedHandle`] is wrapped in one.
struct QueryCache {
    inner: Arc<dyn Embedder>,
    /// Least recently used first.
    recent: Mutex<VecDeque<(String, Vec<f32>)>>,
}

impl QueryCache {
    const CAPACITY: usize = 256;

    fn new(inner: Arc<dyn Embedder>) -> Self {
        Self {
            inner,
            recent: Mutex::default(),
        }
    }
}

impl Embedder for QueryCache {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.inner.embed(texts)
    }
    fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        {
            let mut recent = self.recent.lock().unwrap();
            if let Some(i) = recent.iter().position(|(q, _)| q == query) {
                let hit = recent.remove(i).expect("in range");
                let v = hit.1.clone();
                recent.push_back(hit);
                return Ok(v);
            }
        }
        let v = self.inner.embed_query(query)?;
        let mut recent = self.recent.lock().unwrap();
        recent.push_back((query.to_string(), v.clone()));
        if recent.len() > Self::CAPACITY {
            recent.pop_front();
        }
        Ok(v)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EmbedState {
    Loading,
    Ready(String),
    Off,
    Failed(String),
}

/// Shared, lazily-ready embedder. Cloning shares the same slot.
#[derive(Clone)]
pub struct EmbedHandle {
    slot: Arc<OnceLock<Option<Arc<dyn Embedder>>>>,
    error: Arc<Mutex<Option<String>>>,
}

impl EmbedHandle {
    pub fn off() -> Self {
        let h = Self {
            slot: Arc::new(OnceLock::new()),
            error: Arc::default(),
        };
        let _ = h.slot.set(None);
        h
    }

    pub fn ready(e: Arc<dyn Embedder>) -> Self {
        let h = Self {
            slot: Arc::new(OnceLock::new()),
            error: Arc::default(),
        };
        let _ = h.slot.set(Some(Arc::new(QueryCache::new(e))));
        h
    }

    /// Start loading the configured embedder on a background thread.
    pub fn load_in_background() -> Self {
        let h = Self {
            slot: Arc::new(OnceLock::new()),
            error: Arc::default(),
        };
        let h2 = h.clone();
        std::thread::spawn(move || {
            let loaded = match from_env() {
                Ok(e) => e,
                Err(err) => {
                    crate::log(format_args!("semantic search disabled: {err}"));
                    *h2.error.lock().unwrap() = Some(err.to_string());
                    None
                }
            };
            let _ = h2
                .slot
                .set(loaded.map(|e| Arc::new(QueryCache::new(e)) as Arc<dyn Embedder>));
        });
        h
    }

    /// Load synchronously (CLI). Errors leave vectors off, with the reason recorded.
    pub fn load_now() -> Self {
        match from_env() {
            Ok(Some(e)) => Self::ready(e),
            Ok(None) => Self::off(),
            Err(err) => {
                let h = Self::off();
                *h.error.lock().unwrap() = Some(err.to_string());
                h
            }
        }
    }

    /// The embedder if it is ready; never blocks.
    pub fn get(&self) -> Option<Arc<dyn Embedder>> {
        self.slot.get().and_then(|o| o.clone())
    }

    /// Block until loading finishes (background worker only).
    pub fn wait(&self) -> Option<Arc<dyn Embedder>> {
        self.slot.wait().clone()
    }

    pub fn state(&self) -> EmbedState {
        match self.slot.get() {
            None => EmbedState::Loading,
            Some(Some(e)) => EmbedState::Ready(e.id().to_string()),
            Some(None) => match self.error.lock().unwrap().clone() {
                Some(err) => EmbedState::Failed(err),
                None => EmbedState::Off,
            },
        }
    }
}

// ---------------------------------------------------------------- the embedding queue

/// Version of the text representation stored in vectors. Bump it when [`embed_text`] changes.
pub(crate) const EMBED_TEXT_VERSION: &str = "4";

struct ObservationContext {
    id: String,
    name: String,
    kind: String,
    summary: Option<String>,
    text: String,
    source: Option<String>,
    source_path: Option<String>,
}

fn embedding_format_matches(conn: &Connection, e: &dyn Embedder) -> bool {
    meta_get(conn, "embed_model").as_deref() == Some(e.id())
        && meta_get(conn, "embed_text_version").as_deref() == Some(EMBED_TEXT_VERSION)
}

/// If the configured model or semantic text format differs from the stored vectors,
/// drop them and queue every row again.
pub fn ensure_model(conn: &Connection, e: &dyn Embedder) -> Result<()> {
    if !embedding_format_matches(conn, e) {
        let tx = crate::db::write_tx(conn)?;
        if !embedding_format_matches(conn, e) {
            conn.execute("DELETE FROM vecs", [])?;
            conn.execute(
                "INSERT OR IGNORE INTO pending(rowid) SELECT rowid FROM fts",
                [],
            )?;
            meta_set(conn, "embed_model", e.id())?;
            meta_set(conn, "embed_text_version", EMBED_TEXT_VERSION)?;
        }
        tx.commit()?;
    }
    Ok(())
}

/// Text that represents a row semantically. Observation vectors include their entity's
/// identity, description, and source; rendered fact text remains stored separately.
pub fn embed_text(conn: &Connection, rowid: i64) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    if rowid % 2 == 0 {
        Ok(conn
            .prepare_cached("SELECT body FROM fts WHERE rowid = ?1")?
            .query_row([rowid], |r| r.get(0))
            .optional()?)
    } else {
        let row: Option<ObservationContext> = conn
            .prepare_cached(
                "SELECT n.id, n.name, n.type, n.summary, o.text, o.source, o.source_path
                 FROM observations o JOIN nodes n ON n.id = o.node_id
                 WHERE o.id = ?1 AND o.valid_to IS NULL",
            )?
            .query_row([(rowid - 1) / 2], |r| {
                Ok(ObservationContext {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    kind: r.get(2)?,
                    summary: r.get(3)?,
                    text: r.get(4)?,
                    source: r.get(5)?,
                    source_path: r.get(6)?,
                })
            })
            .optional()?;
        Ok(row.map(|row| {
            let summary = row.summary.map(|s| format!(" — {s}")).unwrap_or_default();
            let source = retrieval_source(row.source.as_deref(), row.source_path.as_deref())
                .map(|s| format!("\nSource: {s}"))
                .unwrap_or_default();
            format!(
                "Entity: {} ({}, {}){summary}\nFact: {}{source}",
                row.name, row.id, row.kind, row.text
            )
        }))
    }
}

/// Embed queued rows in batches until the queue is empty. Returns rows embedded.
pub fn drain_pending(conn: &Connection, e: &dyn Embedder) -> Result<usize> {
    ensure_model(conn, e)?;
    let mut total = 0;
    loop {
        let ids: Vec<i64> = conn
            .prepare_cached("SELECT rowid FROM pending LIMIT 256")?
            .query_map([], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        if ids.is_empty() {
            return Ok(total);
        }
        let mut rows = Vec::with_capacity(ids.len());
        let mut gone = Vec::new();
        for id in ids {
            match embed_text(conn, id)? {
                Some(t) => rows.push((id, t)),
                None => gone.push(id),
            }
        }
        let texts: Vec<String> = rows.iter().map(|(_, t)| t.clone()).collect();
        let vecs = if texts.is_empty() {
            vec![]
        } else {
            e.embed(&texts)?
        };
        // IMMEDIATE takes the write lock up front, so `seq` stays strictly increasing
        // even with several writers (server worker, CLI reindex).
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<()> {
            if !embedding_format_matches(conn, e) {
                return Err(
                    "embedding model or text format changed while a batch was running".into(),
                );
            }
            let seq: i64 =
                conn.query_row("SELECT coalesce(max(seq), 0) + 1 FROM vecs", [], |r| {
                    r.get(0)
                })?;
            let mut ins = conn.prepare_cached(
                "INSERT OR REPLACE INTO vecs(rowid, seq, data, scale) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut del = conn.prepare_cached("DELETE FROM pending WHERE rowid = ?1")?;
            let mut del_vec = conn.prepare_cached("DELETE FROM vecs WHERE rowid = ?1")?;
            for ((id, text), v) in rows.iter().zip(vecs.iter()) {
                // A write can re-queue the same row while the model runs. Only consume the
                // queue entry when the text we embedded is still current.
                match embed_text(conn, *id)? {
                    Some(current) if current == *text => {
                        if del.execute([id])? == 1 && !v.is_empty() {
                            let (q, scale) = quantize(v);
                            let bytes: Vec<u8> = q.iter().map(|x| *x as u8).collect();
                            ins.execute(params![id, seq, bytes, scale])?;
                        }
                    }
                    // Another worker may already have stored the fresh vector and consumed
                    // `pending`; a stale worker must leave both untouched.
                    Some(_) => {}
                    None => {
                        del.execute([id])?;
                        del_vec.execute([id])?;
                    }
                }
            }
            for id in &gone {
                // The INTEGER PRIMARY KEY may have been reused while other rows embedded.
                // Only clean up a row that is still gone under the write lock.
                if embed_text(conn, *id)?.is_none() {
                    del.execute([id])?;
                    del_vec.execute([id])?;
                }
            }
            Ok(())
        })();
        match res {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(err);
            }
        }
        total += rows.len();
    }
}

/// Background worker for the MCP server: refreshes git staleness, waits for the model,
/// embeds the backlog,
/// then embeds new writes whenever it is notified. Returns the notifier.
pub fn spawn_worker(
    db_path: std::path::PathBuf,
    root: std::path::PathBuf,
    handle: EmbedHandle,
) -> std::sync::mpsc::Sender<()> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let conn = match crate::db::open(&db_path) {
            Ok(c) => c,
            Err(err) => {
                crate::log(format_args!(
                    "embedding worker can't open {}: {err}",
                    db_path.display()
                ));
                return;
            }
        };
        // Git staleness belongs to the server too, so it works without any hook.
        let _ = crate::git::refresh_staleness(&conn, &root);
        let Some(e) = handle.wait() else { return };
        loop {
            if let Err(err) = drain_pending(&conn, e.as_ref()) {
                crate::log(format_args!("embedding failed: {err}"));
            }
            match rx.recv_timeout(Duration::from_secs(30)) {
                Ok(()) => while rx.try_recv().is_ok() {}, // coalesce bursts
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    tx
}
