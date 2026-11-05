//! Connection setup, schema and database location.

use rusqlite::Connection;
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const SCHEMA_VERSION: i64 = 4;

/// v4: agent jobs started from attention items, and dismissed items. Neither counts as
/// a memory write: they are work queue state, not knowledge.
const SCHEMA_V4: &str = r#"
CREATE TABLE IF NOT EXISTS jobs (
  id          INTEGER PRIMARY KEY,
  key         TEXT NOT NULL,           -- attention item key, e.g. fix_ci:pr:acme/shop#7
  fingerprint TEXT NOT NULL,           -- the item's reason when queued; a new reason is new work
  kind        TEXT NOT NULL,
  entity      TEXT NOT NULL,
  prompt      TEXT NOT NULL,
  cwd         TEXT NOT NULL,
  state       TEXT NOT NULL,           -- queued, running, done, failed, canceled
  pid         INTEGER,
  exit_code   INTEGER,
  log_path    TEXT,
  outcome     TEXT,
  created_at  INTEGER NOT NULL,
  started_at  INTEGER,
  finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS jobs_key ON jobs(key);
CREATE INDEX IF NOT EXISTS jobs_state ON jobs(state);
CREATE TABLE IF NOT EXISTS dismissed (
  key         TEXT PRIMARY KEY,
  fingerprint TEXT NOT NULL,
  at          INTEGER NOT NULL
);
"#;

/// v3: a write counter, bumped by triggers on every change to what memory says
/// (entities, aliases, facts, relations), whichever process makes it. Reads (access
/// counts) and derived data (embeddings, indexes) don't count. Backups compare it to
/// skip snapshots when nothing changed.
const SCHEMA_V3: &str = r#"
INSERT OR IGNORE INTO meta(key, value) VALUES ('write_seq', '0');
CREATE TRIGGER IF NOT EXISTS seq_nodes_ins AFTER INSERT ON nodes BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_nodes_del AFTER DELETE ON nodes BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_nodes_upd AFTER UPDATE OF id, name, type, summary, pinned ON nodes BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_aliases_ins AFTER INSERT ON aliases BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_aliases_del AFTER DELETE ON aliases BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_aliases_upd AFTER UPDATE ON aliases BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_edges_ins AFTER INSERT ON edges BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_edges_del AFTER DELETE ON edges BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_edges_upd AFTER UPDATE ON edges BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_obs_ins AFTER INSERT ON observations BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_obs_del AFTER DELETE ON observations BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
CREATE TRIGGER IF NOT EXISTS seq_obs_upd AFTER UPDATE ON observations BEGIN
  UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'; END;
"#;

/// v2: exact substring search (trigram), typo correction (vocabulary), embeddings.
/// All keyed by the FTS rowid scheme: entity rows `2 * nodes.rowid`, fact rows `2 * observations.id + 1`.
const SCHEMA_V2: &str = r#"
-- Literal substring search. Contentless: the text itself lives in `fts`.
CREATE VIRTUAL TABLE IF NOT EXISTS tri USING fts5(
  body, tokenize = 'trigram remove_diacritics 1', content = '', contentless_delete = 1
);

-- Every word in the graph with its document frequency, for typo correction.
CREATE TABLE IF NOT EXISTS vocab (
  id   INTEGER PRIMARY KEY,
  term TEXT NOT NULL UNIQUE,
  df   INTEGER NOT NULL
);
CREATE VIRTUAL TABLE IF NOT EXISTS vocab_tri USING fts5(
  term, tokenize = 'trigram', content = '', contentless_delete = 1
);

-- Read-only view of the stemmed terms in `fts` (no storage of its own): lets typo
-- correction reach stems, e.g. "limt" -> "limit" when the text only says "limited".
CREATE VIRTUAL TABLE IF NOT EXISTS fts_terms USING fts5vocab(fts, row);

-- int8-quantized, L2-normalized embeddings. `seq` lets a running server load only new rows.
CREATE TABLE IF NOT EXISTS vecs (
  rowid INTEGER PRIMARY KEY,
  seq   INTEGER NOT NULL,
  data  BLOB NOT NULL,
  scale REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS vecs_seq ON vecs(seq);

-- Rows whose text changed and still need an embedding.
CREATE TABLE IF NOT EXISTS pending (rowid INTEGER PRIMARY KEY);
"#;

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
    // Switching to WAL needs an exclusive lock and bypasses the busy handler, so two
    // processes opening a fresh database at once can collide here: retry briefly.
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
        retry_busy(|| conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0)))?;
    }
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16000;
         PRAGMA mmap_size = 134217728;",
    )?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < SCHEMA_VERSION {
        let tx = write_tx(conn)?;
        // Another connection may have migrated while we waited for the lock.
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < SCHEMA_VERSION {
            conn.execute_batch(SCHEMA)?;
            conn.execute_batch(SCHEMA_V2)?;
            conn.execute_batch(SCHEMA_V3)?;
            conn.execute_batch(SCHEMA_V4)?;
            if version == 1 {
                // Existing graph: build the new indexes from what's already in `fts`.
                crate::index::backfill(conn)?;
            }
            conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
        }
        tx.commit()?;
    }
    Ok(())
}

/// Retry an operation that can fail with SQLITE_BUSY outside the busy handler, for up to 3s.
fn retry_busy<T>(mut f: impl FnMut() -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match f() {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

/// Where this process should keep its graph.
///
/// Order: `$CAIRN_DB`; else `<project root>/.cairn/graph.db` (see [`project_root`]);
/// else, when no project can be identified, one global graph at
/// `$XDG_DATA_HOME/cairn/global.db` (default `~/.local/share/cairn/global.db`).
pub fn resolve_db_path(project_hint: Option<&Path>) -> PathBuf {
    if let Some(p) = env_path("CAIRN_DB") {
        return p;
    }
    match detect_project(project_hint) {
        Some(root) => root.join(".cairn").join("graph.db"),
        None => global_db(),
    }
}

/// The project this process serves, for source paths and git staleness. Falls back to
/// the home directory when only the global graph applies.
pub fn project_root(project_hint: Option<&Path>) -> PathBuf {
    detect_project(project_hint)
        .or_else(|| env_path("HOME"))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Find the user's project, widened to its git root.
///
/// First match wins:
/// 1. a hint from the MCP client (`roots/list`), `$CAIRN_PROJECT_DIR`, `$CLAUDE_PROJECT_DIR`;
/// 2. the working directory, unless it is inside an installed plugin;
/// 3. the parent process's working directory. Hosts like Codex start plugin servers
///    inside the plugin directory with no project variable and no roots, but the
///    host process itself runs in the project.
///
/// A location inside an installed plugin is never a project (memory stored there would
/// be wiped by the next update), and neither is `/` or the home directory itself.
/// `None` means: use the global graph.
pub fn detect_project(project_hint: Option<&Path>) -> Option<PathBuf> {
    let explicit = project_hint
        .map(Path::to_path_buf)
        .or_else(|| env_path("CAIRN_PROJECT_DIR"))
        .or_else(|| env_path("CLAUDE_PROJECT_DIR"));
    let start = match explicit {
        Some(p) => p,
        None => {
            let cwd = std::env::current_dir().ok();
            match cwd.filter(|c| !is_plugin_install(c)) {
                Some(c) => c,
                None => parent_cwd().filter(|p| plausible_project(p))?,
            }
        }
    };
    let root = find_git_root(&start).unwrap_or(start);
    (!is_plugin_install(&root)).then_some(root)
}

fn plausible_project(p: &Path) -> bool {
    p.parent().is_some() && env_path("HOME").as_deref() != Some(p) && !is_plugin_install(p)
}

/// Working directory of the process that started us (the host agent).
pub fn parent_cwd() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let ppid = std::os::unix::process::parent_id();
        if let Ok(p) = std::fs::read_link(format!("/proc/{ppid}/cwd")) {
            return Some(p);
        }
        // macOS and other BSDs: no /proc. `lsof -Fn` prints the path on an `n` line.
        let out = std::process::Command::new("lsof")
            .args(["-a", "-d", "cwd", "-p", &ppid.to_string(), "-Fn"])
            .output()
            .ok()?;
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find_map(|l| l.strip_prefix('n'))
            .map(PathBuf::from)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// True for directories where hosts install plugins (Claude Code, Codex).
pub fn is_plugin_install(p: &Path) -> bool {
    let s = p.to_string_lossy().replace('\\', "/");
    ["/.claude/plugins/", "/.codex/plugins/", "/plugins/cache/"]
        .iter()
        .any(|m| s.contains(m))
}

/// True when the environment pins the graph's location, so client roots aren't needed.
pub fn explicit_location() -> bool {
    env_path("CAIRN_DB").is_some()
        || env_path("CAIRN_PROJECT_DIR").is_some()
        || env_path("CLAUDE_PROJECT_DIR").is_some()
}

/// Where cairn keeps machine-wide files: `$XDG_DATA_HOME/cairn`, default
/// `~/.local/share/cairn`.
pub fn data_dir() -> PathBuf {
    let base = env_path("XDG_DATA_HOME")
        .or_else(|| env_path("HOME").map(|h| h.join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("cairn")
}

/// The shared graph used when no project can be identified.
pub fn global_db() -> PathBuf {
    data_dir().join("global.db")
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

/// Begin a write transaction that takes the write lock up front (`BEGIN IMMEDIATE`).
///
/// With several connections writing (the server and its embedding worker), a deferred
/// transaction that reads and then writes fails with SQLITE_BUSY when another writer
/// committed in between, and the busy timeout can't help because its snapshot is stale.
/// Locking first makes contention wait on the busy timeout instead.
pub fn write_tx(conn: &Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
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
