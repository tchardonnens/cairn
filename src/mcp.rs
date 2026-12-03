//! Minimal synchronous MCP server over stdio (newline-delimited JSON-RPC 2.0).
//! No async runtime: one request at a time, which is all a stdio client sends.

use crate::brief::{DEFAULT_BUDGET_TOKENS, brief};
use crate::store::{RecallOpts, RememberIn, Store};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

const SUPPORTED_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const BRIEF_URI: &str = "cairn://brief";

const INSTRUCTIONS: &str = "Persistent project memory (knowledge graph). Before re-deriving context, `recall` it: \
one broad query returns entities, facts and neighbors. Save durable findings in one batched `remember`; \
`supersede` facts by #id when they change.";

pub fn tools() -> Value {
    json!([
      {
        "name": "recall",
        "title": "Recall from project memory",
        "description": "Search project memory; returns matching entities with facts (#id, source, ⚠ stale), relations and neighbors in one block. Hybrid by default: exact id/alias and literal matches, keywords (typo-tolerant), and meaning (embeddings), fused. Use `mode` to force one kind, `filter` to narrow by metadata (works without a query too). Check memory before exploring code or docs for things earlier sessions may have learned.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "query": {"type": "string", "description": "Entity id/alias, keywords, or a natural-language question. Put literal strings in \"quotes\" to require them exactly. Optional when `filter` is given."},
            "mode": {"type": "string", "enum": ["hybrid", "exact", "keyword", "semantic"], "default": "hybrid", "description": "exact = id/alias equality and literal substrings only; keyword = words (stemmed, typo-corrected); semantic = embedding similarity"},
            "filter": {"type": "object", "description": "Metadata constraints, all optional and combined with AND", "properties": {
              "type": {"description": "Entity type or list of types", "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
              "namespace": {"type": "string", "description": "Id prefix: 'svc' means 'svc:*'"},
              "source": {"type": "string", "description": "Facts whose source starts with this path/URL, e.g. 'src/auth/'"},
              "related_to": {"type": "string", "description": "This entity and its direct neighbors"},
              "since": {"type": "string", "description": "Changed since: '12h', '7d', '2w', '2026-10-01'"},
              "stale": {"type": "boolean"},
              "pinned": {"type": "boolean"}
            }},
            "case_sensitive": {"type": "boolean", "default": false, "description": "For literal matches"},
            "depth": {"type": "integer", "minimum": 0, "maximum": 2, "default": 1, "description": "Neighborhood hops to include"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 25, "default": 6, "description": "Max matching entities"},
            "budget_tokens": {"type": "integer", "minimum": 200, "maximum": 20000, "default": 1500, "description": "Approximate size cap of the result"}
          }
        },
        "annotations": {"readOnlyHint": true, "idempotentHint": false, "openWorldHint": false}
      },
      {
        "name": "remember",
        "title": "Save to project memory",
        "description": "Save durable knowledge in one batched, idempotent call. Entities are upserted by id (lowercase, namespaced like 'svc:auth', 'file:src/db.rs', 'decision:use-sqlite'). Facts are short standalone statements attached to an entity; don't start them with a date (recall shows when each was recorded); give `source` (file path, path:line, or URL) whenever possible so the fact can be flagged stale when that file changes. Relations link entities (rel in snake_case: depends_on, calls, owns, part_of, decided_by, replaces). A fact or relation may reference a new entity only by a namespaced id (`incident:x`, `pr:owner/repo#12`); its type comes from the prefix. Unknown unprefixed names and near-misses of existing ids are rejected with the id to use. PR references in any form (URL, `repo#12`, `pr:repo-12`) map to `pr:owner/repo#12`. Re-saving a known fact re-confirms it.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "entities": {"type": "array", "items": {"type": "object", "properties": {
              "id": {"type": "string"}, "name": {"type": "string"}, "type": {"type": "string", "description": "e.g. service, module, file, concept, decision, person, convention"},
              "summary": {"type": "string", "description": "One line: what it is"}, "aliases": {"type": "array", "items": {"type": "string"}},
              "pinned": {"type": "boolean", "description": "Rank first in listings and the optional session brief"}
            }, "required": ["id"]}},
            "observations": {"type": "array", "items": {"type": "object", "properties": {
              "entity": {"type": "string"}, "text": {"type": "string"}, "source": {"type": "string"}
            }, "required": ["entity", "text"]}},
            "relations": {"type": "array", "items": {"type": "object", "properties": {
              "from": {"type": "string"}, "rel": {"type": "string"}, "to": {"type": "string"}, "source": {"type": "string"}
            }, "required": ["from", "rel", "to"]}}
          }
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
      },
      {
        "name": "supersede",
        "title": "Replace an outdated fact",
        "description": "Retire a fact that is no longer true (kept as history, no longer recalled). Pass `fact_id` with `new_text` when it changed, `fact_id` alone when it simply stopped being true (a resolved blocker, a finished step), or `relation` to retire a link. To change several at once (a focus's Status and Next), pass them all in `items`, one call. A ⚠ stale fact still true after checking: re-save it with `remember` to clear the flag. Something that was wrong from the start: `forget` it instead.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "fact_id": {"type": "integer"},
            "new_text": {"type": "string"},
            "source": {"type": "string"},
            "relation": {"type": "object", "properties": {"from": {"type": "string"}, "rel": {"type": "string"}, "to": {"type": "string"}}, "required": ["from", "rel", "to"]},
            "items": {
              "type": "array",
              "description": "Several changes in one call, each shaped like the single form: {fact_id, new_text?, source?} or {relation}. Applied in order; one failing doesn't stop the rest.",
              "items": {
                "type": "object",
                "properties": {
                  "fact_id": {"type": "integer"},
                  "new_text": {"type": "string"},
                  "source": {"type": "string"},
                  "relation": {"type": "object", "properties": {"from": {"type": "string"}, "rel": {"type": "string"}, "to": {"type": "string"}}, "required": ["from", "rel", "to"]}
                }
              }
            }
          }
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false}
      },
      {
        "name": "forget",
        "title": "Delete from project memory",
        "description": "Permanently delete an entity (with its facts and relations) or a single fact. For facts that merely changed, use `supersede` instead. Only use when something was wrong or should never have been saved.",
        "inputSchema": {
          "type": "object",
          "properties": {"entity": {"type": "string"}, "fact_id": {"type": "integer"}}
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false}
      }
      ,{
        "name": "history",
        "title": "Search past agent sessions",
        "description": "Keyword search over the raw transcripts of past Codex and Claude Code sessions (user messages, answers, tool calls and outputs), for detail no saved fact kept: an exact command, error, decision or why. Hits show #id, date, agent, session and a snippet; pass around: <#id> to read the surrounding events. Scoped to this repository (any clone or worktree) unless all_projects is true. Ranks what the user and agent said above tool output, and recent above old. Use after recall comes up short.",
        "inputSchema": {
          "type": "object",
          "properties": {
            "query": {"type": "string", "description": "Keywords; all must match, falling back to any"},
            "around": {"type": "integer", "description": "Event #id from a previous hit: show its neighbors in the same session"},
            "since": {"type": "string", "description": "Only events since: '12h', '7d', '2026-10-01'"},
            "all_projects": {"type": "boolean", "default": false},
            "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10}
          }
        },
        "annotations": {"readOnlyHint": true, "idempotentHint": true, "openWorldHint": false}
      }
    ])
}

/// Run one tool. Errors come back as `Err(message)` so they reach the model as `isError` results.
pub fn call_tool(store: &mut Store, name: &str, args: &Value) -> Result<String, String> {
    let s = |k: &str| args.get(k).and_then(Value::as_str);
    let n = |k: &str| args.get(k).and_then(Value::as_u64);
    let e = |err: Box<dyn std::error::Error + Send + Sync>| err.to_string();
    match name {
        "recall" => {
            let query = s("query").unwrap_or("");
            let d = RecallOpts::default();
            let mode = match args.get("mode") {
                None | Some(Value::Null) => d.mode,
                Some(m) => serde_json::from_value(m.clone()).map_err(|_| {
                    "`mode` must be one of hybrid, exact, keyword, semantic".to_string()
                })?,
            };
            let filter = match args.get("filter") {
                None | Some(Value::Null) => d.filter.clone(),
                Some(f) => serde_json::from_value(f.clone())
                    .map_err(|err| format!("invalid filter: {err}"))?,
            };
            let opts = RecallOpts {
                depth: n("depth").map(|v| v.min(2) as u8).unwrap_or(d.depth),
                limit: n("limit").map(|v| v as usize).unwrap_or(d.limit),
                budget_tokens: n("budget_tokens")
                    .map(|v| v as usize)
                    .unwrap_or(d.budget_tokens),
                mode,
                filter,
                case_sensitive: args
                    .get("case_sensitive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            };
            store.recall(query, opts).map_err(e)
        }
        "remember" => {
            let input: RememberIn = serde_json::from_value(args.clone())
                .map_err(|err| format!("invalid arguments: {err}"))?;
            store.remember(&input).map(|r| r.render()).map_err(e)
        }
        "supersede" => match args.get("items").and_then(Value::as_array) {
            Some(items) if !items.is_empty() => {
                let results: Vec<_> = items.iter().map(|it| supersede_one(store, it)).collect();
                let lines: Vec<String> = results
                    .iter()
                    .map(|r| match r {
                        Ok(m) => m.clone(),
                        Err(err) => format!("Error: {err}"),
                    })
                    .collect();
                if results.iter().all(Result::is_err) {
                    Err(lines.join("\n"))
                } else {
                    Ok(lines.join("\n"))
                }
            }
            Some(_) => Err("`items` is empty".into()),
            None => supersede_one(store, args),
        },
        "forget" => match (s("entity"), args.get("fact_id").and_then(Value::as_i64)) {
            (Some(ent), _) => store.forget_entity(ent).map_err(e),
            (None, Some(id)) => store.forget_observation(id).map_err(e),
            _ => Err("pass `entity` or `fact_id`".into()),
        },
        "history" => {
            let since = match s("since") {
                Some(v) => Some(crate::util::parse_since(v).ok_or(format!("invalid since: {v}"))?),
                None => None,
            };
            let all = args.get("all_projects").and_then(Value::as_bool) == Some(true);
            let conn = crate::history::open(&crate::history::db_path()).map_err(e)?;
            crate::history::query(
                &conn,
                &crate::history::Query {
                    text: s("query"),
                    around: args.get("around").and_then(Value::as_i64),
                    project: (!all).then_some(store.root.as_path()),
                    since,
                    limit: n("limit").map(|v| v.clamp(1, 50) as usize).unwrap_or(10),
                },
            )
            .map_err(e)
        }
        other => Err(format!("unknown tool `{other}`")),
    }
}

/// One `supersede` change: `{fact_id, new_text?, source?}` or `{relation: {from, rel, to}}`.
fn supersede_one(store: &mut Store, args: &Value) -> Result<String, String> {
    let s = |k: &str| args.get(k).and_then(Value::as_str);
    let e = |err: Box<dyn std::error::Error + Send + Sync>| err.to_string();
    if let Some(id) = args.get("fact_id").and_then(Value::as_i64) {
        store
            .supersede_observation(id, s("new_text"), s("source"))
            .map_err(e)
    } else if let Some(r) = args.get("relation") {
        let g = |k: &str| {
            r.get(k)
                .and_then(Value::as_str)
                .ok_or(format!("relation.{k} is required"))
        };
        store
            .supersede_relation(g("from")?, g("rel")?, g("to")?)
            .map_err(e)
    } else {
        Err("pass `fact_id` (optionally with `new_text`), `relation`, or `items`".into())
    }
}

/// Opens the project's store, given the workspace the client reported (if any).
pub type Opener = Box<dyn FnMut(Option<&Path>) -> crate::db::Result<Store>>;

const ROOTS_REQUEST_ID: &str = "cairn-roots";

/// MCP server state. The store opens lazily on the first call that needs it, so the
/// project can come from the client's workspace roots (`roots/list`): hosts like Codex
/// start plugin servers inside the plugin directory and pass no project variable.
pub struct Server {
    open: Opener,
    store: Option<Store>,
    roots_hint: Option<PathBuf>,
    client_roots: bool,
    explicit: bool,
}

impl Server {
    pub fn new(open: Opener) -> Self {
        Self {
            open,
            store: None,
            roots_hint: None,
            client_roots: false,
            explicit: crate::db::explicit_location(),
        }
    }

    /// Whether the graph's location is pinned, so client roots aren't needed. Defaults
    /// to this process's environment; the daemon sets it from the client's.
    pub fn explicit(mut self, pinned: bool) -> Self {
        self.explicit = pinned;
        self
    }

    /// A server over an already-open store (tests, embedding).
    pub fn with_store(store: Store) -> Self {
        let mut s = Self::new(Box::new(|_| Err("store already open".into())));
        s.store = Some(store);
        s
    }

    fn store(&mut self) -> Result<&mut Store, String> {
        if self.store.is_none() {
            let st = (self.open)(self.roots_hint.as_deref())
                .map_err(|e| format!("can't open project memory: {e}"))?;
            self.store = Some(st);
        }
        Ok(self.store.as_mut().expect("just opened"))
    }

    /// Process one incoming message. Returns what to send back: a response, and
    /// sometimes a request of our own (`roots/list`).
    pub fn on_message(&mut self, msg: &Value) -> Vec<Value> {
        let method = msg.get("method").and_then(Value::as_str);
        let Some(method) = method else {
            // A response to one of our requests.
            if msg.get("id") == Some(&json!(ROOTS_REQUEST_ID)) {
                self.roots_hint = parse_roots(msg);
                let _ = self.store();
            }
            return vec![];
        };
        if matches!(
            method,
            "notifications/initialized" | "notifications/roots/list_changed"
        ) {
            if self.client_roots && self.store.is_none() && !self.explicit {
                return vec![
                    json!({"jsonrpc": "2.0", "id": ROOTS_REQUEST_ID, "method": "roots/list"}),
                ];
            }
            // Nothing to wait for: open now, so embedding the backlog starts right away.
            // Errors resurface on the first tool call.
            if method == "notifications/initialized" {
                let _ = self.store();
            }
            return vec![];
        }
        let Some(id) = msg.get("id").cloned() else {
            return vec![];
        }; // other notifications
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = self.respond(method, &params);
        vec![match result {
            Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        }]
    }

    fn respond(&mut self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => {
                self.client_roots = params
                    .pointer("/capabilities/roots")
                    .is_some_and(Value::is_object);
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let version = if SUPPORTED_VERSIONS.contains(&requested) {
                    requested
                } else {
                    SUPPORTED_VERSIONS[0]
                };
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}, "resources": {"listChanged": false}},
                    "serverInfo": {"name": "cairn", "title": "cairn project memory", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let (text, is_error) = match self.store() {
                    Ok(store) => match call_tool(store, name, &args) {
                        Ok(t) => (t, false),
                        Err(m) => (m, true),
                    },
                    Err(m) => (m, true),
                };
                Ok(json!({"content": [{"type": "text", "text": text}], "isError": is_error}))
            }
            "resources/list" => Ok(json!({"resources": [{
                "uri": BRIEF_URI, "name": "brief", "title": "Project memory brief",
                "description": "Token-budgeted summary of the most useful cached knowledge", "mimeType": "text/markdown"
            }]})),
            "resources/templates/list" => Ok(json!({"resourceTemplates": []})),
            "resources/read" => match params.get("uri").and_then(Value::as_str) {
                Some(BRIEF_URI) => {
                    let store = self.store().map_err(|m| (-32603, m))?;
                    brief(store, DEFAULT_BUDGET_TOKENS)
                        .map(|text| json!({"contents": [{"uri": BRIEF_URI, "mimeType": "text/markdown", "text": text}]}))
                        .map_err(|err| (-32603, err.to_string()))
                }
                Some(other) => Err((-32002, format!("resource not found: {other}"))),
                None => Err((-32602, "missing uri".into())),
            },
            "prompts/list" => Ok(json!({"prompts": []})),
            _ => Err((-32601, format!("method not found: {method}"))),
        }
    }
}

/// First `file://` root from a `roots/list` response, as a local path.
fn parse_roots(msg: &Value) -> Option<PathBuf> {
    msg.pointer("/result/roots")?
        .as_array()?
        .iter()
        .find_map(|r| {
            let uri = r.get("uri")?.as_str()?;
            let rest = uri.strip_prefix("file://")?;
            let rest = rest.strip_prefix("localhost").unwrap_or(rest);
            let path = PathBuf::from(crate::util::percent_decode(rest, false));
            path.is_dir().then_some(path)
        })
}

const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Read one line into `buf`, keeping at most `max` bytes. `None` at end of input;
/// `Some(false)` when the line was longer (the rest of it is skipped, not stored).
fn read_line_bounded(
    input: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Option<bool>> {
    let n = std::io::Read::take(&mut *input, max as u64 + 1).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() <= max || buf.ends_with(b"\n") {
        return Ok(Some(true));
    }
    loop {
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            break;
        }
        match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => {
                input.consume(i + 1);
                break;
            }
            None => {
                let len = chunk.len();
                input.consume(len);
            }
        }
    }
    Ok(Some(false))
}

pub fn serve(server: Server) -> std::io::Result<()> {
    serve_io(server, std::io::stdin().lock(), std::io::stdout().lock())
}

/// Serve one client over any line-oriented stream (stdio, or a daemon socket).
pub fn serve_io(
    mut server: Server,
    mut input: impl BufRead,
    mut stdout: impl Write,
) -> std::io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let fits = match read_line_bounded(&mut input, &mut line, MAX_LINE_BYTES)? {
            None => return Ok(()), // client closed stdin
            Some(fits) => fits,
        };
        if !fits {
            let resp = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": format!("message longer than {MAX_LINE_BYTES} bytes")}});
            writeln!(stdout, "{resp}")?;
            stdout.flush()?;
            continue;
        }
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_slice(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {err}")}});
                writeln!(stdout, "{resp}")?;
                stdout.flush()?;
                continue;
            }
        };
        let out: Vec<Value> = match &parsed {
            Value::Array(batch) => batch.iter().flat_map(|m| server.on_message(m)).collect(),
            m => server.on_message(m),
        };
        for r in out {
            writeln!(stdout, "{r}")?;
        }
        stdout.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_line_length() {
        let mut input = &b"0123456789\nok\n"[..];
        let mut buf = Vec::new();
        assert_eq!(
            read_line_bounded(&mut input, &mut buf, 4).unwrap(),
            Some(false)
        );
        buf.clear();
        assert_eq!(
            read_line_bounded(&mut input, &mut buf, 4).unwrap(),
            Some(true)
        );
        assert_eq!(buf, b"ok\n");
        buf.clear();
        assert_eq!(read_line_bounded(&mut input, &mut buf, 4).unwrap(), None);
    }

    #[test]
    fn decodes_file_uris() {
        assert_eq!(
            crate::util::percent_decode("/home/me/My%20Project", false),
            "/home/me/My Project"
        );
        assert_eq!(crate::util::percent_decode("/a%2", false), "/a%2");
        assert_eq!(
            crate::util::percent_decode("/caf%C3%A9/%é", false),
            "/café/%é"
        );
        assert_eq!(crate::util::percent_decode("a+b%2Bc", true), "a b+c");
        let tmp = std::env::temp_dir();
        let uri = format!("file://{}", tmp.display());
        let msg = json!({"id": ROOTS_REQUEST_ID, "result": {"roots": [{"uri": "https://not-a-file"}, {"uri": uri}]}});
        assert_eq!(parse_roots(&msg), Some(tmp));
    }
}
