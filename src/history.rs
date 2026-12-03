//! Raw session history: an append-only index of past agent sessions (Codex and Claude
//! Code transcripts), searchable by keyword. Facts are a cache; this is the record they
//! were distilled from, so an agent can look up detail no fact kept.
//!
//! One machine-wide database ('history.db' next to the global graph). Logs are append-only
//! JSONL, so each file is read from where the last refresh stopped.

use crate::db::{self, Result};
use crate::util::{fts_queries, parse_since};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS files (
  path    TEXT PRIMARY KEY,
  offset  INTEGER NOT NULL,
  session TEXT,
  cwd     TEXT,
  repo    TEXT
);
CREATE TABLE IF NOT EXISTS events (
  id      INTEGER PRIMARY KEY,
  session TEXT NOT NULL,
  agent   TEXT NOT NULL,
  ts      INTEGER NOT NULL,
  cwd     TEXT,
  repo    TEXT,
  role    TEXT NOT NULL,
  text    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_session ON events(session, id);
CREATE INDEX IF NOT EXISTS events_repo ON events(repo);
CREATE VIRTUAL TABLE IF NOT EXISTS events_fts USING fts5(
  text, content = 'events', content_rowid = 'id', tokenize = 'porter unicode61'
);";

/// Per-file progress: byte offset, then the session, cwd and repo seen so far.
type FileState = (i64, Option<String>, Option<String>, Option<String>);

/// Longest text kept per event: tool outputs can be megabytes.
const MAX_EVENT_CHARS: usize = 4000;

pub fn db_path() -> PathBuf {
    std::env::var_os("CAIRN_HISTORY_DB")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| db::data_dir().join("history.db"))
}

pub fn open(path: &Path) -> Result<Connection> {
    let conn = db::open(path)?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

fn home_dir(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(default)))
}

/// Session log roots: (agent, directory).
fn roots() -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    if let Some(d) = home_dir("CODEX_HOME", ".codex") {
        out.push(("codex", d.join("sessions")));
    }
    if let Some(d) = home_dir("CLAUDE_CONFIG_DIR", ".claude") {
        out.push(("claude", d.join("projects")));
    }
    out
}

fn jsonl_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            jsonl_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "jsonl") {
            out.push(p);
        }
    }
}

/// Index whatever was appended to session logs since the last call. Returns events added.
pub fn refresh(conn: &Connection) -> Result<usize> {
    let mut added = 0;
    let mut repos = HashMap::new();
    for (agent, dir) in roots() {
        let mut files = Vec::new();
        jsonl_files(&dir, &mut files);
        for f in files {
            added += refresh_file(conn, agent, &f, &mut repos)?;
        }
    }
    Ok(added)
}

fn refresh_file(
    conn: &Connection,
    agent: &str,
    path: &Path,
    repos: &mut HashMap<String, Option<String>>,
) -> Result<usize> {
    let key = path.to_string_lossy();
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(0);
    };
    // Lock before reading the offset, so concurrent refreshes can't index a line twice.
    let tx = db::write_tx(conn)?;
    let prev: Option<FileState> = tx
        .query_row(
            "SELECT offset, session, cwd, repo FROM files WHERE path = ?1",
            [&key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (mut offset, mut session, mut cwd, mut repo) = prev.unwrap_or((0, None, None, None));
    // A shorter file was rewritten: start over (its old events stay; rare).
    if (meta.len() as i64) < offset {
        offset = 0;
    }
    if meta.len() as i64 == offset {
        return Ok(0);
    }
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(offset as u64))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    // Only complete lines: the writer may be mid-line.
    let Some(end) = buf.iter().rposition(|&b| b == b'\n') else {
        return Ok(0);
    };
    let text = String::from_utf8_lossy(&buf[..=end]);
    if session.is_none() {
        session = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    }

    let mut added = 0;
    for line in text.lines() {
        let Ok(d) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let parsed = match agent {
            "codex" => codex_event(&d, &mut session, &mut cwd, &mut repo),
            _ => claude_event(&d, &mut session, &mut cwd),
        };
        if repo.is_none()
            && let Some(c) = &cwd
        {
            repo = repos
                .entry(c.clone())
                .or_insert_with(|| repo_of(Path::new(c)))
                .clone();
        }
        for (role, body) in parsed {
            let body = body.trim();
            if body.is_empty() {
                continue;
            }
            let body: String = body.chars().take(MAX_EVENT_CHARS).collect();
            let ts = d["timestamp"].as_str().and_then(iso_ts).unwrap_or(0);
            tx.execute(
                "INSERT INTO events(session, agent, ts, cwd, repo, role, text) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![session.as_deref().unwrap_or(""), agent, ts, cwd, repo, role, body],
            )?;
            tx.execute(
                "INSERT INTO events_fts(rowid, text) VALUES (last_insert_rowid(), ?1)",
                [&body],
            )?;
            added += 1;
        }
    }
    tx.execute(
        "INSERT INTO files(path, offset, session, cwd, repo) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(path) DO UPDATE SET offset = excluded.offset, session = excluded.session,
           cwd = excluded.cwd, repo = excluded.repo",
        params![key, offset + end as i64 + 1, session, cwd, repo],
    )?;
    tx.commit()?;
    Ok(added)
}

fn texts(content: &Value, keys: &[&str]) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|i| keys.iter().find_map(|k| i[*k].as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Events worth keeping from one Codex rollout line. Skips developer/system prompts and
/// reasoning: they repeat in every session and bury real hits.
fn codex_event(
    d: &Value,
    session: &mut Option<String>,
    cwd: &mut Option<String>,
    repo: &mut Option<String>,
) -> Vec<(&'static str, String)> {
    let p = &d["payload"];
    match (d["type"].as_str(), p["type"].as_str()) {
        (Some("session_meta"), _) => {
            if let Some(id) = p["id"].as_str() {
                *session = Some(id.to_string());
            }
            if let Some(c) = p["cwd"].as_str() {
                *cwd = Some(c.to_string());
            }
            if let Some(u) = p["git"]["repository_url"].as_str() {
                *repo = Some(normalize_remote(u));
            }
            vec![]
        }
        (Some("turn_context"), _) => {
            if let Some(c) = p["cwd"].as_str() {
                *cwd = Some(c.to_string());
            }
            vec![]
        }
        (Some("response_item"), Some("message")) => match p["role"].as_str() {
            // Injected context (AGENTS.md, environment) arrives as user messages too.
            Some("user") => {
                let t = texts(&p["content"], &["text"]);
                if t.starts_with('<') || t.starts_with("# AGENTS.md") {
                    vec![]
                } else {
                    vec![("user", t)]
                }
            }
            Some("assistant") => vec![("assistant", texts(&p["content"], &["text"]))],
            _ => vec![],
        },
        (Some("response_item"), Some("function_call" | "custom_tool_call")) => {
            let name = p["name"].as_str().unwrap_or("tool");
            let args = p["arguments"]
                .as_str()
                .or(p["input"].as_str())
                .unwrap_or("");
            vec![("tool_call", format!("{name} {args}"))]
        }
        (Some("response_item"), Some("function_call_output" | "custom_tool_call_output")) => {
            vec![("tool_output", texts(&p["output"], &["text"]))]
        }
        _ => vec![],
    }
}

fn claude_event(
    d: &Value,
    session: &mut Option<String>,
    cwd: &mut Option<String>,
) -> Vec<(&'static str, String)> {
    if let Some(id) = d["sessionId"].as_str() {
        *session = Some(id.to_string());
    }
    if let Some(c) = d["cwd"].as_str() {
        *cwd = Some(c.to_string());
    }
    if d["isMeta"].as_bool() == Some(true) {
        return vec![];
    }
    let content = &d["message"]["content"];
    let mut out = Vec::new();
    match (d["type"].as_str(), content) {
        (Some("user"), Value::String(s)) => out.push(("user", s.clone())),
        (Some(kind @ ("user" | "assistant")), Value::Array(items)) => {
            for i in items {
                match i["type"].as_str() {
                    Some("text") => out.push((
                        if kind == "user" { "user" } else { "assistant" },
                        i["text"].as_str().unwrap_or("").to_string(),
                    )),
                    Some("tool_use") => out.push((
                        "tool_call",
                        format!("{} {}", i["name"].as_str().unwrap_or("tool"), i["input"]),
                    )),
                    Some("tool_result") => {
                        out.push(("tool_output", texts(&i["content"], &["text"])))
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

/// One key per repository, shared by all its clones and worktrees: the normalized
/// `origin` URL, else the main checkout's path. `None` outside git or when the
/// directory is gone.
pub fn repo_of(dir: &Path) -> Option<String> {
    if let Some(u) = crate::git::git(dir, &["remote", "get-url", "origin"]) {
        return Some(normalize_remote(&u));
    }
    let common = crate::git::git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = Path::new(&common);
    let main = if common.file_name().is_some_and(|n| n == ".git") {
        common.parent()?
    } else {
        common
    };
    Some(main.to_string_lossy().into_owned())
}

/// `git@github.com:a/b.git`, `https://github.com/a/b` and `ssh://git@github.com/a/b`
/// all become `github.com/a/b`.
fn normalize_remote(url: &str) -> String {
    let u = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let u = u.split_once("://").map_or(u, |(_, rest)| rest);
    let u = u.split_once('@').map_or(u, |(_, rest)| rest);
    match u.split_once(':') {
        // scp-like `host:path`; a numeric part is a port in a URL.
        Some((host, path)) if !path.starts_with(|c: char| c.is_ascii_digit()) => {
            format!("{host}/{path}")
        }
        _ => u.to_string(),
    }
    .to_lowercase()
}

/// "2026-12-01T17:49:38.538Z" -> unix seconds (UTC).
fn iso_ts(s: &str) -> Option<i64> {
    let day = parse_since(s.get(..10)?)?;
    let h: i64 = s.get(11..13)?.parse().ok()?;
    let m: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    Some(day + h * 3600 + m * 60 + sec)
}

/// Unix seconds -> "YYYY-MM-DD HH:MM" UTC (inverse of the civil-days algorithm).
fn date(ts: i64) -> String {
    let z = ts.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let secs = ts.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        secs / 3600,
        secs % 3600 / 60
    )
}

pub struct Query<'a> {
    pub text: Option<&'a str>,
    /// Show events around this one, in its session, instead of searching.
    pub around: Option<i64>,
    /// Only sessions in this repository (any clone or worktree), or under this path
    /// when it isn't one.
    pub project: Option<&'a Path>,
    pub since: Option<i64>,
    pub limit: usize,
}

/// Search or read the session record. Refreshes the index first.
pub fn query(conn: &Connection, q: &Query) -> Result<String> {
    refresh(conn)?;
    if let Some(id) = q.around {
        return around(conn, id, q.limit);
    }
    let Some((all, any)) = q.text.and_then(fts_queries) else {
        return Err("pass 'query' or 'around'".into());
    };
    let repo = q.project.and_then(repo_of);
    let prefix = q.project.map(|p| format!("{}%", p.to_string_lossy()));
    let since = q.since.unwrap_or(i64::MIN);
    // bm25 is negative (lower is better). Scale it so what was said outranks raw tool
    // output, and recent events outrank old ones (half weight at 90 days). Identical
    // texts (fork copies, repeated commands) collapse to their best hit, so fetch extra.
    let mut stmt = conn.prepare(
        "SELECT e.id, e.ts, e.agent, e.session, e.role,
                snippet(events_fts, 0, '«', '»', ' … ', 24), e.text
         FROM events_fts JOIN events e ON e.id = events_fts.rowid
         WHERE events_fts MATCH ?1 AND e.ts >= ?3
           AND (?2 IS NULL OR e.repo = ?6 OR (e.repo IS NULL AND e.cwd LIKE ?2))
         ORDER BY bm25(events_fts)
                  * CASE e.role WHEN 'user' THEN 2.0 WHEN 'assistant' THEN 1.5
                                WHEN 'tool_call' THEN 1.0 ELSE 0.5 END
                  / (1.0 + MAX(?5 - e.ts, 0) / 7776000.0)
         LIMIT ?4",
    )?;
    let now = crate::util::now();
    let mut lines = Vec::new();
    for m in [all, any] {
        let mut seen = std::collections::HashSet::new();
        let rows = stmt.query_map(
            params![m, prefix, since, q.limit as i64 * 4, now, repo],
            |r| {
                let text: String = r.get(6)?;
                if !seen.insert(text) {
                    return Ok(None);
                }
                Ok(Some(format!(
                    "#{} {} {} {} {}: {}",
                    r.get::<_, i64>(0)?,
                    date(r.get(1)?),
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?.chars().take(8).collect::<String>(),
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?.replace('\n', " "),
                )))
            },
        )?;
        lines = rows
            .filter_map(|r| r.transpose())
            .take(q.limit)
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !lines.is_empty() {
            break;
        }
    }
    if lines.is_empty() {
        return Ok("No matching session events.".into());
    }
    lines.push("\nRead the context of a hit with around: <#id>.".into());
    Ok(lines.join("\n"))
}

fn around(conn: &Connection, id: i64, limit: usize) -> Result<String> {
    let session: String = conn
        .query_row("SELECT session FROM events WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?
        .ok_or_else(|| format!("no session event #{id}"))?;
    let half = (limit / 2).max(1) as i64;
    let mut stmt = conn.prepare(
        "SELECT id, ts, role, text FROM events
         WHERE session = ?1 AND id BETWEEN ?2 AND ?3 ORDER BY id",
    )?;
    let rows = stmt.query_map(params![session, id - half, id + half], |r| {
        let eid: i64 = r.get(0)?;
        let mark = if eid == id { "▶ " } else { "" };
        let text: String = r.get(3)?;
        Ok(format!(
            "{mark}#{eid} {} {}:\n{}",
            date(r.get(1)?),
            r.get::<_, String>(2)?,
            text.chars().take(1500).collect::<String>()
        ))
    })?;
    let out = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(format!("Session {session}\n\n{}", out.join("\n\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_remotes() {
        for u in [
            "git@github.com:Mistral/Cairn.git",
            "https://github.com/mistral/cairn",
            "ssh://git@github.com/mistral/cairn.git/",
        ] {
            assert_eq!(normalize_remote(u), "github.com/mistral/cairn", "{u}");
        }
        assert_eq!(normalize_remote("ssh://git@host:2222/a/b"), "host:2222/a/b");
    }

    #[test]
    fn formats_dates() {
        assert_eq!(
            date(iso_ts("2026-12-01T17:49:38.538Z").unwrap()),
            "2026-12-01 17:49"
        );
        assert_eq!(date(0), "1970-01-01 00:00");
    }
}
