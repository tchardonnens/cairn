//! Connection setup, schema and database location.

use rusqlite::Connection;
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

-- Nodes keep their implicit rowid: the FTS index keys node rows as rowid*2.
CREATE TABLE IF NOT EXISTS nodes (
  id           TEXT PRIMARY KEY,
  name         TEXT NOT NULL,
  type         TEXT NOT NULL DEFAULT 'thing',
  summary      TEXT,
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL,
  accessed_at  INTEGER,
  access_count INTEGER NOT NULL DEFAULT 0,
  pinned       INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS aliases (
  alias   TEXT PRIMARY KEY,           -- lowercased
  node_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE ON UPDATE CASCADE
);
CREATE INDEX IF NOT EXISTS aliases_node ON aliases(node_id);

CREATE TABLE IF NOT EXISTS edges (
  id          INTEGER PRIMARY KEY,
  src         TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE ON UPDATE CASCADE,
  rel         TEXT NOT NULL,
  dst         TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE ON UPDATE CASCADE,
  source      TEXT,
  source_path TEXT,
  created_at  INTEGER NOT NULL,
  valid_to    INTEGER,                -- NULL = currently true
  stale       INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS edges_live ON edges(src, rel, dst) WHERE valid_to IS NULL;
CREATE INDEX IF NOT EXISTS edges_src  ON edges(src) WHERE valid_to IS NULL;
CREATE INDEX IF NOT EXISTS edges_dst  ON edges(dst) WHERE valid_to IS NULL;
CREATE INDEX IF NOT EXISTS edges_path ON edges(source_path) WHERE valid_to IS NULL AND source_path IS NOT NULL;

-- FTS rowid for an observation is id*2+1.
CREATE TABLE IF NOT EXISTS observations (
  id            INTEGER PRIMARY KEY,
  node_id       TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE ON UPDATE CASCADE,
  text          TEXT NOT NULL,
  norm          TEXT NOT NULL,          -- normalized text for dedup
  source        TEXT,
  source_path   TEXT,                   -- repo-relative path parsed from source, for git staleness
  created_at    INTEGER NOT NULL,
  valid_to      INTEGER,
  superseded_by INTEGER,
  stale         INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX IF NOT EXISTS obs_live ON observations(node_id, norm) WHERE valid_to IS NULL;
CREATE INDEX IF NOT EXISTS obs_node ON observations(node_id) WHERE valid_to IS NULL;
CREATE INDEX IF NOT EXISTS obs_path ON observations(source_path) WHERE valid_to IS NULL AND source_path IS NOT NULL;

CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(body, tokenize = 'porter unicode61');

-- Tiny partial indexes so stale counts and brief ranking never scan the tables.
CREATE INDEX IF NOT EXISTS obs_stale   ON observations(created_at) WHERE valid_to IS NULL AND stale = 1;
CREATE INDEX IF NOT EXISTS edges_stale ON edges(created_at) WHERE valid_to IS NULL AND stale = 1;
CREATE INDEX IF NOT EXISTS nodes_updated ON nodes(updated_at);
CREATE INDEX IF NOT EXISTS nodes_access  ON nodes(access_count);
CREATE INDEX IF NOT EXISTS nodes_pinned  ON nodes(pinned) WHERE pinned = 1;
"#;

/// Open (creating if needed) the database at `path` and apply the schema.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open(path)?;
    configure(&conn)?;
    Ok(conn)
}

/// In-memory database, for tests and benchmarks.
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    configure(&conn)?;
    Ok(conn)
}

fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_millis(3000))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16000;
         PRAGMA mmap_size = 134217728;",
    )?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < SCHEMA_VERSION {
        conn.execute_batch(SCHEMA)?;
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
    }
    Ok(())
}

/// Where this process should keep its graph.
///
/// Order: `$CAIRN_DB`, then `<project root>/.cairn/graph.db`, where the project
/// directory comes from `$CAIRN_PROJECT_DIR`, `$CLAUDE_PROJECT_DIR` or the current
/// directory, widened to the enclosing git root when there is one.
pub fn resolve_db_path(project_hint: Option<&Path>) -> PathBuf {
    if let Some(p) = env_path("CAIRN_DB") {
        return p;
    }
    project_root(project_hint).join(".cairn").join("graph.db")
}

pub fn project_root(project_hint: Option<&Path>) -> PathBuf {
    let start = project_hint
        .map(Path::to_path_buf)
        .or_else(|| env_path("CAIRN_PROJECT_DIR"))
        .or_else(|| env_path("CLAUDE_PROJECT_DIR"))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    find_git_root(&start).unwrap_or(start)
}

fn env_path(key: &str) -> Option<PathBuf> {
    match std::env::var_os(key) {
        // An unexpanded `${CLAUDE_PROJECT_DIR}` placeholder means the host didn't substitute it.
        Some(v) if !v.is_empty() && !v.to_string_lossy().contains("${") => Some(PathBuf::from(v)),
        _ => None,
    }
}

pub fn find_git_root(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

/// Keep the database out of version control by default: `.cairn/.gitignore` with `*`.
pub fn ensure_gitignore(db_path: &Path) {
    if let Some(dir) = db_path.parent() {
        let gi = dir.join(".gitignore");
        if dir.file_name().is_some_and(|n| n == ".cairn") && !gi.exists() {
            let _ = std::fs::write(gi, "# cairn knowledge graph (local by default)\n*\n");
        }
    }
}

pub fn meta_get(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .ok()
}

pub fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}
