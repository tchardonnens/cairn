//! How much cairn gets used: graph activity from the DB, plus cairn tool calls found in
//! agent session logs: Codex (`~/.codex/sessions`), Claude Code (`~/.claude/projects`) and
//! Vibe (`~/.vibe/logs/session`), each overridable by CODEX_HOME / CLAUDE_CONFIG_DIR / VIBE_HOME.

use crate::db::Result;
use crate::store::Store;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

pub fn usage(store: &Store) -> Result<Value> {
    let c = &store.conn;
    let since: i64 = c.query_row(
        "SELECT coalesce(min(created_at), 0) FROM observations",
        [],
        |r| r.get(0),
    )?;
    let (facts, live, superseded): (i64, i64, i64) = c.query_row(
        "SELECT count(*), coalesce(sum(valid_to IS NULL), 0), coalesce(sum(superseded_by IS NOT NULL), 0) FROM observations",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let (entities, reads): (i64, i64) = c.query_row(
        "SELECT count(*), coalesce(sum(access_count), 0) FROM nodes",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let relations: i64 = c.query_row(
        "SELECT count(*) FROM edges WHERE valid_to IS NULL",
        [],
        |r| r.get(0),
    )?;
    let rows =
        |sql: &str, f: fn(&rusqlite::Row) -> rusqlite::Result<Value>| -> Result<Vec<Value>> {
            let mut s = c.prepare(sql)?;
            let v = s.query_map([], f)?.collect::<std::result::Result<_, _>>()?;
            Ok(v)
        };
    // Facts added, facts retired (replaced or forgotten) and entities created, per local day.
    let per_day = rows(
        "SELECT d, sum(a), sum(r), sum(e) FROM (
           SELECT date(created_at, 'unixepoch', 'localtime') d, 1 a, 0 r, 0 e FROM observations
           UNION ALL SELECT date(valid_to, 'unixepoch', 'localtime'), 0, 1, 0 FROM observations
             WHERE valid_to IS NOT NULL
           UNION ALL SELECT date(created_at, 'unixepoch', 'localtime'), 0, 0, 1 FROM nodes)
         GROUP BY d ORDER BY d",
        |r| {
            Ok(
                json!({"day": r.get::<_, String>(0)?, "facts": r.get::<_, i64>(1)?,
                      "replaced": r.get::<_, i64>(2)?, "entities": r.get::<_, i64>(3)?}),
            )
        },
    )?;
    let types = rows(
        "SELECT type, count(*) FROM nodes GROUP BY type ORDER BY 2 DESC, 1",
        |r| Ok(json!({"type": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?})),
    )?;
    // Seconds to add to UTC for local time, so session days line up with the SQLite days above.
    let offset: i64 = c.query_row(
        "SELECT strftime('%s', datetime('now', 'localtime')) - strftime('%s', 'now')",
        [],
        |r| r.get(0),
    )?;
    let top = rows(
        "SELECT id, name, access_count FROM nodes WHERE access_count > 0 ORDER BY access_count DESC LIMIT 10",
        |r| {
            Ok(
                json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "reads": r.get::<_, i64>(2)?}),
            )
        },
    )?;
    let jobs = rows("SELECT state, count(*) FROM jobs GROUP BY state", |r| {
        Ok(json!({"state": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?}))
    })?;
    Ok(json!({
        "since": since,
        "graph": {"entities": entities, "facts": facts, "live": live, "superseded": superseded,
                  "relations": relations, "reads": reads, "per_day": per_day, "top": top, "types": types},
        "jobs": jobs,
        "sessions": scan_all(since, offset),
    }))
}

#[derive(Default)]
struct Session {
    day: String,
    calls: u64,
    cairn: BTreeMap<String, u64>,
    tokens: u64,
    hits: u64,
    empty: u64,
    hit_tokens: Vec<u64>,
}

impl Session {
    fn call(&mut self, tool: Option<&str>) -> bool {
        self.calls += 1;
        let Some(t) = tool else { return false };
        *self.cairn.entry(t.to_string()).or_default() += 1;
        t == "recall"
    }
    fn recall_result(&mut self, out: &str) {
        if out.contains("### ") {
            self.hits += 1;
            self.hit_tokens.push(out.len() as u64 / 4);
        } else {
            self.empty += 1;
        }
    }
}

pub(crate) fn home(var: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(default)))
}

/// An agent's name, its session log directory and the parser for one log.
type Source = (&'static str, Option<PathBuf>, fn(&Path) -> Option<Session>);

/// Sessions from every agent whose logs exist: Codex, Claude Code, Vibe.
fn scan_all(since: i64, offset: i64) -> Value {
    let sources: [Source; 3] = [
        (
            "Codex",
            home("CODEX_HOME", ".codex").map(|p| p.join("sessions")),
            codex,
        ),
        (
            "Claude Code",
            home("CLAUDE_CONFIG_DIR", ".claude").map(|p| p.join("projects")),
            claude,
        ),
        (
            "Vibe",
            home("VIBE_HOME", ".vibe").map(|p| p.join("logs/session")),
            vibe,
        ),
    ];
    let mut all = Vec::new();
    let mut per = Vec::new();
    for (name, dir, parse) in sources {
        let Some(dir) = dir.filter(|d| d.is_dir()) else {
            continue;
        };
        let mut files = Vec::new();
        walk(&dir, since, &mut files);
        let sessions: Vec<Session> = files
            .iter()
            .filter_map(|f| {
                let mut s = parse(f)?;
                // shortcut: a session counts on the day its log was last written; multi-day sessions count once.
                let mtime = std::fs::metadata(f).and_then(|m| m.modified()).ok()?;
                let t = mtime.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
                s.day = crate::backup::day_string(t + offset);
                Some(s)
            })
            .filter(|s| s.calls > 0)
            .collect();
        let mut v = summarize(&sessions);
        v["name"] = json!(name);
        v["dir"] = json!(dir.display().to_string());
        per.push(v);
        all.extend(sessions);
    }
    let mut v = summarize(&all);
    v["sources"] = json!(per);
    v
}

fn summarize(sessions: &[Session]) -> Value {
    let mut calls: BTreeMap<String, u64> = BTreeMap::new();
    for s in sessions {
        for (k, v) in &s.cairn {
            *calls.entry(k.clone()).or_default() += v;
        }
    }
    let with: Vec<&Session> = sessions.iter().filter(|s| !s.cairn.is_empty()).collect();
    let without: Vec<&Session> = sessions.iter().filter(|s| s.cairn.is_empty()).collect();
    let mut days: BTreeMap<&str, [u64; 4]> = BTreeMap::new();
    for s in sessions {
        let d = days.entry(&s.day).or_default();
        d[0] += 1;
        d[1] += u64::from(!s.cairn.is_empty());
        d[2] += s.cairn.get("recall").copied().unwrap_or(0);
        d[3] += s.cairn.values().sum::<u64>() - s.cairn.get("recall").copied().unwrap_or(0);
    }
    let per_day: Vec<Value> = days
        .iter()
        .map(|(day, [n, w, r, o])| json!({"day": day, "sessions": n, "with_cairn": w, "recalls": r, "other_calls": o}))
        .collect();
    let side = |v: &[&Session]| json!({"tokens": median(v.iter().map(|s| s.tokens).collect()), "calls": median(v.iter().map(|s| s.calls).collect())});
    json!({
        "total": sessions.len(), "with_cairn": with.len(), "calls": calls,
        "recall_hits": sessions.iter().map(|s| s.hits).sum::<u64>(),
        "recall_empty": sessions.iter().map(|s| s.empty).sum::<u64>(),
        "recall_tokens_median": median(sessions.iter().flat_map(|s| s.hit_tokens.iter().copied()).collect()),
        "with": side(&with), "without": side(&without), "per_day": per_day,
    })
}

fn lines(f: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(f) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Codex rollout: `payload.type` function_call / function_call_output / token_count.
fn codex(f: &Path) -> Option<Session> {
    let mut s = Session::default();
    let mut recalls = HashSet::new();
    for e in lines(f) {
        let p = &e["payload"];
        match p["type"].as_str() {
            Some("function_call") => {
                let ns = p["namespace"].as_str().unwrap_or("");
                let name = p["name"].as_str().unwrap_or("");
                // Older logs inline the namespace: mcp__cairn__recall.
                let tool = if ns == "mcp__cairn" {
                    Some(name)
                } else {
                    mcp_tool(name)
                };
                if s.call(tool) {
                    recalls.insert(p["call_id"].as_str().unwrap_or("").to_string());
                }
            }
            Some("function_call_output")
                if recalls.contains(p["call_id"].as_str().unwrap_or("")) =>
            {
                s.recall_result(&p["output"].to_string())
            }
            Some("token_count") => {
                if let Some(t) = p["info"]["total_token_usage"]["total_tokens"].as_u64() {
                    s.tokens = t;
                }
            }
            _ => {}
        }
    }
    Some(s)
}

/// `mcp__cairn__recall` or the plugin form `mcp__plugin_cairn_cairn__recall`.
fn mcp_tool(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("mcp__")?;
    let (server, tool) = rest.split_once("__")?;
    (server == "cairn" || server.ends_with("_cairn")).then_some(tool)
}

/// Claude Code transcript: assistant `tool_use` blocks, user `tool_result` blocks, and
/// per-request `usage` (repeated on every streamed chunk, so counted once per request).
fn claude(f: &Path) -> Option<Session> {
    if f.components().any(|c| c.as_os_str() == "subagents") {
        return None; // folded into the parent session's transcript as Agent calls
    }
    let mut s = Session::default();
    let mut recalls = HashSet::new();
    let mut usage: BTreeMap<String, u64> = BTreeMap::new();
    for e in lines(f) {
        let m = &e["message"];
        if let Some(u) = m["usage"].as_object() {
            let key = e["requestId"]
                .as_str()
                .or(m["id"].as_str())
                .unwrap_or("")
                .to_string();
            let n = [
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
                "output_tokens",
            ]
            .iter()
            .filter_map(|k| u.get(*k).and_then(Value::as_u64))
            .sum();
            usage.insert(key, n);
        }
        for c in m["content"].as_array().into_iter().flatten() {
            match c["type"].as_str() {
                Some("tool_use") => {
                    if s.call(mcp_tool(c["name"].as_str().unwrap_or(""))) {
                        recalls.insert(c["id"].as_str().unwrap_or("").to_string());
                    }
                }
                Some("tool_result")
                    if recalls.contains(c["tool_use_id"].as_str().unwrap_or("")) =>
                {
                    s.recall_result(&c["content"].to_string())
                }
                _ => {}
            }
        }
    }
    s.tokens = usage.values().sum();
    Some(s)
}

/// Vibe session dir: `messages.jsonl` (OpenAI-style tool_calls, MCP tools named
/// `<server>_<tool>`) next to `meta.json` with token totals. Keyed on messages.jsonl.
fn vibe(f: &Path) -> Option<Session> {
    if f.file_name()? != "messages.jsonl" {
        return None;
    }
    let mut s = Session::default();
    let mut recalls = HashSet::new();
    for e in lines(f) {
        for c in e["tool_calls"].as_array().into_iter().flatten() {
            let name = c["function"]["name"].as_str().unwrap_or("");
            if s.call(name.strip_prefix("cairn_")) {
                recalls.insert(c["id"].as_str().unwrap_or("").to_string());
            }
        }
        if e["role"] == "tool" && recalls.contains(e["tool_call_id"].as_str().unwrap_or("")) {
            s.recall_result(&e["content"].to_string());
        }
    }
    let meta: Value = std::fs::read_to_string(f.with_file_name("meta.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    s.tokens = meta["stats"]["session_total_llm_tokens"]
        .as_u64()
        .unwrap_or(0);
    Some(s)
}

fn median(mut v: Vec<u64>) -> u64 {
    v.sort_unstable();
    v.get(v.len() / 2).copied().unwrap_or(0)
}

/// shortcut: logs are rescanned on every request (~0.5s for a week); cache by mtime if it gets slow.
/// `.jsonl` files under `dir` modified at or after `since` (unix seconds).
fn walk(dir: &Path, since: i64, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            walk(&p, since, out);
        } else if p.extension().is_some_and(|x| x == "jsonl") {
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            if mt.is_some_and(|d| d.as_secs() as i64 >= since) {
                out.push(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, lines: &[&str]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n")).unwrap();
    }

    #[test]
    fn codex_counts_calls_hits_and_tokens() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("s.jsonl");
        write(
            &f,
            &[
                r#"{"payload":{"type":"function_call","namespace":"mcp__cairn","name":"recall","call_id":"a"}}"#,
                r####"{"payload":{"type":"function_call_output","call_id":"a","output":"### thing `x`"}}"####,
                r#"{"payload":{"type":"function_call","name":"mcp__cairn__remember","call_id":"b"}}"#,
                r#"{"payload":{"type":"function_call","name":"exec_command","call_id":"c"}}"#,
                r#"{"payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":42}}}}"#,
            ],
        );
        let s = codex(&f).unwrap();
        assert_eq!(
            (
                s.calls,
                s.cairn["recall"],
                s.cairn["remember"],
                s.hits,
                s.tokens
            ),
            (3, 1, 1, 1, 42)
        );
    }

    #[test]
    fn claude_counts_plugin_tools_and_dedups_usage() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("p/s.jsonl");
        write(
            &f,
            &[
                r#"{"type":"assistant","requestId":"r1","message":{"usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"tool_use","id":"t1","name":"mcp__plugin_cairn_cairn__recall"}]}}"#,
                r#"{"type":"assistant","requestId":"r1","message":{"usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"tool_use","id":"t2","name":"Bash"}]}}"#,
                r####"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"### x"}]}]}}"####,
            ],
        );
        let s = claude(&f).unwrap();
        assert_eq!(
            (s.calls, s.cairn["recall"], s.hits, s.tokens),
            (2, 1, 1, 15)
        );
        assert!(claude(&d.path().join("p/subagents/a.jsonl")).is_none());
    }

    #[test]
    fn vibe_reads_prefixed_tools_and_meta_tokens() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("session_1/messages.jsonl");
        write(
            &f,
            &[
                r#"{"role":"assistant","tool_calls":[{"id":"v1","function":{"name":"cairn_recall"}},{"id":"v2","function":{"name":"bash"}}]}"#,
                r#"{"role":"tool","tool_call_id":"v1","content":"nothing found"}"#,
            ],
        );
        write(
            &f.with_file_name("meta.json"),
            &[r#"{"stats":{"session_total_llm_tokens":7}}"#],
        );
        let s = vibe(&f).unwrap();
        assert_eq!(
            (s.calls, s.cairn["recall"], s.empty, s.tokens),
            (2, 1, 1, 7)
        );
        assert!(vibe(&f.with_file_name("meta.json")).is_none());
    }
}
