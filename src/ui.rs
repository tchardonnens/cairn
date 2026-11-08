//! `cairn ui`: a small local web UI to see the graph. Only agents edit it, through
//! the MCP tools; the UI can only start, cancel or dismiss agent work.
//!
//! One binary, no dependencies: a minimal HTTP/1.1 server on 127.0.0.1 serving an
//! embedded page and a JSON API. Connection threads only parse and validate
//! requests; a single worker thread owns the store, so the database is used exactly
//! as in the MCP server.
//!
//! Security, since any web page can try to talk to localhost:
//! - binds to 127.0.0.1 only;
//! - rejects any `Host` other than 127.0.0.1/localhost on our port (DNS rebinding);
//! - writes need `POST`, a JSON body and an `X-Cairn-Token` header holding a random
//!   per-run token that only our own page can read (cross-site requests can neither
//!   read it nor send a custom header without a CORS preflight we never answer);
//! - a strict Content-Security-Policy, and the page renders all text as text.

use crate::db::Result;
use crate::embed::EmbedState;
use crate::search::{self, Filter, Mode, OneOrMany, SearchOpts};
use crate::store::Store;
use crate::util::percent_decode;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

const INDEX_HTML: &str = include_str!("../web/dist/index.html");
/// The React app, built by `npm --prefix web run build`; `web/dist` is committed.
const MODULES: &[(&str, &str)] = &[("/app.js", include_str!("../web/dist/app.js"))];
const APP_CSS: &str = include_str!("../web/dist/app.css");

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;
const DEFAULT_GRAPH_LIMIT: usize = 300;
/// Connections served at once; extra ones are closed so a flood can't spawn unbounded threads.
pub(crate) const MAX_CONNECTIONS: usize = 64;
static OPEN_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

/// A slot in a connection counter, released on drop.
pub(crate) struct ConnSlot(&'static AtomicUsize);

impl ConnSlot {
    pub(crate) fn acquire(count: &'static AtomicUsize, max: usize) -> Option<Self> {
        count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < max).then_some(n + 1)
            })
            .ok()
            .map(|_| ConnSlot(count))
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    /// `WWW-Authenticate` on a 401; plain `Bearer` when `None`.
    pub www_authenticate: Option<String>,
}

impl Response {
    pub(crate) fn json(status: u16, v: Value) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body: v.to_string().into_bytes(),
            www_authenticate: None,
        }
    }
    pub(crate) fn error(status: u16, msg: impl Into<String>) -> Self {
        Self::json(status, json!({"error": msg.into()}))
    }
    fn text(content_type: &'static str, body: &str) -> Self {
        Self {
            status: 200,
            content_type,
            body: body.as_bytes().to_vec(),
            www_authenticate: None,
        }
    }
}

/// Per-run state of the UI server.
pub struct UiState {
    pub token: String,
    pub port: u16,
    pub db_path: PathBuf,
    /// Writes made through the UI (our own commits don't change `data_version`).
    writes: u64,
}

// ---------------------------------------------------------------- server

/// Bind 127.0.0.1 on `port`, or the next free port above it (0 = any).
pub fn bind(port: u16) -> std::io::Result<TcpListener> {
    if port == 0 {
        return TcpListener::bind(("127.0.0.1", 0));
    }
    let mut last = None;
    for p in port..port.saturating_add(20) {
        match TcpListener::bind(("127.0.0.1", p)) {
            Ok(l) => return Ok(l),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free port")))
}

/// Serve until the process is stopped. `on_ready` gets the URL once listening.
pub fn run(
    mut store: Store,
    listener: TcpListener,
    db_path: PathBuf,
    on_ready: impl FnOnce(&str),
) -> std::io::Result<()> {
    let port = listener.local_addr()?.port();
    let mut state = UiState {
        token: random_token(),
        port,
        db_path,
        writes: 0,
    };
    let (tx, rx) = mpsc::channel::<(Request, mpsc::Sender<Response>)>();

    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Some(slot) = ConnSlot::acquire(&OPEN_CONNECTIONS, MAX_CONNECTIONS) else {
                continue; // drops (closes) the stream
            };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                let _ = serve_connection(stream, port, &tx);
            });
        }
    });

    on_ready(&format!("http://cairn.localhost:{port}/"));
    for (req, reply) in rx {
        let resp = handle(&mut store, &mut state, &req);
        let _ = reply.send(resp);
    }
    Ok(())
}

fn serve_connection(
    mut stream: TcpStream,
    port: u16,
    tx: &mpsc::Sender<(Request, mpsc::Sender<Response>)>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let resp = match read_request(&mut stream) {
        Ok(req) => match check_origin(&req, port) {
            Err(r) => r,
            Ok(()) => {
                let (rtx, rrx) = mpsc::channel();
                if tx.send((req, rtx)).is_err() {
                    return Ok(());
                }
                rrx.recv()
                    .unwrap_or_else(|_| Response::error(500, "server stopped"))
            }
        },
        Err(r) => r,
    };
    write_response(&mut stream, &resp)
}

pub(crate) fn read_request(stream: impl Read) -> std::result::Result<Request, Response> {
    let bad = |m: &str| Response::error(400, m);
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = reader
            .read_until(b'\n', &mut line)
            .map_err(|_| bad("read error"))?;
        if n == 0 {
            return Err(bad("connection closed"));
        }
        head.extend_from_slice(&line);
        if head.len() > MAX_HEADER_BYTES {
            return Err(Response::error(431, "headers too large"));
        }
        if line == b"\r\n" || line == b"\n" {
            break;
        }
    }
    let head = String::from_utf8_lossy(&head);
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("").to_string();
    let target = first.next().unwrap_or("/").to_string();
    let mut headers: HashMap<String, String> = HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim().to_string());
            // Request smuggling guard: differing Content-Length values must not collapse last-wins.
            if k == "content-length" && headers.get(&k).is_some_and(|old| *old != v) {
                return Err(bad("conflicting Content-Length headers"));
            }
            headers.insert(k, v);
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY_BYTES {
        return Err(Response::error(413, "body too large"));
    }
    let mut body = vec![0; len];
    reader
        .read_exact(&mut body)
        .map_err(|_| bad("incomplete body"))?;
    let (path, qs) = target.split_once('?').unwrap_or((&target, ""));
    let query = qs
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k, true), percent_decode(v, true))
        })
        .collect();
    Ok(Request {
        method,
        path: percent_decode(path, false),
        query,
        headers,
        body,
    })
}

/// Reject requests not addressed to us (DNS rebinding) and cross-origin writes.
fn check_origin(req: &Request, port: u16) -> std::result::Result<(), Response> {
    let ours = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
        // *.localhost always resolves to loopback (RFC 6761), so it can't be rebound.
        format!("cairn.localhost:{port}"),
    ];
    let host = req
        .headers
        .get("host")
        .map(|h| h.to_ascii_lowercase())
        .unwrap_or_default();
    if !ours.contains(&host) {
        return Err(Response::error(403, "unexpected Host header"));
    }
    if let Some(origin) = req.headers.get("origin")
        && !ours
            .iter()
            .any(|o| origin.eq_ignore_ascii_case(&format!("http://{o}")))
    {
        return Err(Response::error(403, "cross-origin request refused"));
    }
    Ok(())
}

pub(crate) fn write_response(stream: &mut TcpStream, r: &Response) -> std::io::Result<()> {
    let reason = match r.status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    // The style hash is TanStack Charts' `style="display:block;overflow:visible"` on each chart SVG; only that exact string is allowed.
    let auth = match (r.status, &r.www_authenticate) {
        (401, Some(v)) => format!("WWW-Authenticate: {v}\r\n"),
        (401, None) => "WWW-Authenticate: Bearer\r\n".to_string(),
        _ => String::new(),
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\n{auth}Content-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-hashes' 'sha256-o/Uyw7zLo4J8BUBBgP512YM+8EomgU1+Z2HO2gZtb3E='; img-src 'self' data:; \
         connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\r\n",
        r.status,
        r.content_type,
        r.body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&r.body)?;
    stream.flush()
}

fn random_token() -> String {
    let mut bytes = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !ok {
        // RandomState is seeded from the OS's randomness on every platform.
        use std::hash::{BuildHasher, Hasher};
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_usize(i);
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------- routing

pub fn handle(store: &mut Store, st: &mut UiState, req: &Request) -> Response {
    if let Some((_, js)) = MODULES
        .iter()
        .find(|(m, _)| req.method == "GET" && *m == req.path)
    {
        return Response::text("text/javascript; charset=utf-8", js);
    }
    let r = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            return Response {
                status: 200,
                content_type: "text/html; charset=utf-8",
                body: INDEX_HTML.replace("{{TOKEN}}", &st.token).into_bytes(),
                www_authenticate: None,
            };
        }
        ("GET", "/app.css") => return Response::text("text/css; charset=utf-8", APP_CSS),
        ("GET", "/api/stats") => stats(store, st),
        ("GET", "/api/usage") => crate::usage::usage(store),
        ("GET", "/api/activity") => project_scope(store, &req.query).and_then(|scope| {
            let limit = req
                .query
                .get("limit")
                .and_then(|v| v.parse().ok())
                .unwrap_or(60);
            crate::activity::activity(
                store,
                scope.as_deref(),
                req.query.get("before").map(String::as_str),
                usize::clamp(limit, 1, 500),
            )
        }),
        ("GET", "/api/latent") => project_scope(store, &req.query)
            .and_then(|scope| crate::latent::latent(store, scope.as_deref())),
        ("GET", "/api/version") => version(store, st),
        ("GET", "/api/graph") => graph(store, &req.query),
        ("GET", "/api/node") => node(store, req.query.get("id").map(String::as_str).unwrap_or("")),
        ("GET", "/api/search") => search_api(store, &req.query),
        ("GET", "/api/overview") => overview(store, &req.query),
        ("GET", "/api/projects") => projects(store),
        ("GET", "/api/timeline") => timeline(store, &req.query),
        ("GET", "/api/prs") => prs(store),
        ("GET", "/api/focuses") => focuses(store),
        ("GET", "/api/attention") => attention(store, &req.query),
        ("GET", "/api/job") => job_detail(store, &req.query),
        ("GET", "/api/job/progress") => req
            .query
            .get("id")
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| "pass ?id=".into())
            .and_then(|id| {
                crate::jobs::get(store, id)?.ok_or_else(|| format!("no job #{id}").into())
            })
            .map(|j| crate::jobs::progress(&j)),
        ("POST", p) if p.starts_with("/api/action/") => {
            return action(store, st, req, &p["/api/action/".len()..]);
        }
        (_, p) if p.starts_with("/api/") || p == "/" => {
            return Response::error(405, "method not allowed");
        }
        _ => return Response::error(404, "not found"),
    };
    match r {
        Ok(v) => Response::json(200, v),
        Err(e) => Response::error(422, e.to_string()),
    }
}

/// Token and content-type checks every write needs.
fn check_write(st: &UiState, req: &Request) -> std::result::Result<(), Response> {
    if req.headers.get("x-cairn-token").map(String::as_str) != Some(st.token.as_str()) {
        return Err(Response::error(403, "missing or wrong X-Cairn-Token"));
    }
    if !req
        .headers
        .get("content-type")
        .is_some_and(|c| c.starts_with("application/json"))
    {
        return Err(Response::error(415, "send application/json"));
    }
    Ok(())
}

/// Attention actions: `run` (start an agent on an item), `dismiss`, `cancel` (a job).
fn action(store: &mut Store, st: &mut UiState, req: &Request, name: &str) -> Response {
    if let Err(r) = check_write(st, req) {
        return r;
    }
    let args: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return Response::error(400, format!("invalid JSON: {e}")),
    };
    let key = args.get("key").and_then(Value::as_str).unwrap_or("");
    let r: Result<Value> = (|| match name {
        "run" => {
            let item = crate::attention::items(store)?
                .into_iter()
                .find(|i| i.key == key)
                .ok_or("that item no longer needs attention")?;
            let id = crate::jobs::enqueue(store, &item)?;
            Ok(json!({"text": format!("Job #{id} queued"), "job": id}))
        }
        "dismiss" => match crate::attention::dismiss(store, key)? {
            true => Ok(json!({"text": "Dismissed until it changes"})),
            false => Err("that item no longer needs attention".into()),
        },
        "refresh_focuses" => {
            let id = crate::jobs::queue_focus_refresh(store)?;
            Ok(json!({"text": format!("Job #{id} queued: refreshing focuses"), "job": id}))
        }
        "cancel" => {
            let id = args.get("job").and_then(Value::as_i64).unwrap_or(0);
            match crate::jobs::cancel(store, id)? {
                true => Ok(json!({"text": format!("Job #{id} canceled")})),
                false => Err(format!("job #{id} isn't queued or running").into()),
            }
        }
        _ => Err(format!("no action `{name}`").into()),
    })();
    match r {
        Ok(v) => {
            st.writes += 1;
            Response::json(200, v)
        }
        Err(e) => Response::error(422, e.to_string()),
    }
}

// ---------------------------------------------------------------- endpoints

/// What needs attention (optionally within a project), and recent agent jobs.
fn attention(store: &Store, q: &HashMap<String, String>) -> Result<Value> {
    let scope: Option<HashSet<String>> = project_scope(store, q)?.map(|v| v.into_iter().collect());
    let items: Vec<Value> = crate::attention::items(store)?
        .into_iter()
        .filter(|i| scope.as_ref().is_none_or(|s| s.contains(&i.entity)))
        .map(|i| json!(i))
        .collect();
    let jobs: Vec<Value> = crate::jobs::list(store, 30)?
        .into_iter()
        .filter(|j| scope.as_ref().is_none_or(|s| s.contains(&j.entity)))
        .map(|j| json!(j))
        .collect();
    Ok(json!({"items": items, "jobs": jobs}))
}

/// One job with its prompt and the end of its log.
fn job_detail(store: &Store, q: &HashMap<String, String>) -> Result<Value> {
    let id: i64 = q
        .get("id")
        .and_then(|v| v.parse().ok())
        .ok_or("pass ?id=")?;
    let job = crate::jobs::get(store, id)?.ok_or_else(|| format!("no job #{id}"))?;
    let prompt: String =
        store
            .conn
            .query_row("SELECT prompt FROM jobs WHERE id = ?1", [id], |r| r.get(0))?;
    let log = job
        .log_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| {
            let start = t.len().saturating_sub(20_000);
            let start = (start..t.len())
                .find(|i| t.is_char_boundary(*i))
                .unwrap_or(0);
            t[start..].to_string()
        })
        .unwrap_or_default();
    Ok(json!({"job": job, "prompt": prompt, "log": log}))
}

fn version(store: &Store, st: &UiState) -> Result<Value> {
    let dv: i64 = store
        .conn
        .query_row("PRAGMA data_version", [], |r| r.get(0))?;
    Ok(json!({"version": format!("{dv}.{}", st.writes)}))
}

fn stats(store: &Store, st: &UiState) -> Result<Value> {
    let s = store.stats()?;
    let mut stmt = store.conn.prepare_cached(
        "SELECT type, count(*) c FROM nodes GROUP BY type ORDER BY c DESC, type LIMIT 24",
    )?;
    let types: Vec<Value> = stmt
        .query_map([], |r| {
            Ok(json!({"type": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?}))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let embed = match store.embed.state() {
        EmbedState::Ready(m) => json!({"state": "ready", "model": m}),
        EmbedState::Loading => json!({"state": "loading"}),
        EmbedState::Off => json!({"state": "off"}),
        EmbedState::Failed(why) => json!({"state": "failed", "error": why}),
    };
    Ok(json!({
        "entities": s.nodes, "facts": s.observations, "relations": s.edges, "stale": s.stale,
        "types": types, "embed": embed,
        "project": store.root.display().to_string(), "db": st.db_path.display().to_string(),
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

fn filter_from_query(q: &HashMap<String, String>) -> Filter {
    let get = |k: &str| {
        q.get(k)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let types: Vec<String> = get("type")
        .map(|t| {
            t.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let flag = |k: &str| {
        get(k).and_then(|v| match v.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        })
    };
    Filter {
        types: if types.is_empty() {
            OneOrMany::None
        } else {
            OneOrMany::Many(types)
        },
        namespace: get("namespace"),
        source: get("source"),
        related_to: get("related_to"),
        since: get("since"),
        stale: flag("stale"),
        pinned: flag("pinned"),
    }
}

fn node_summary(store: &Store, id: &str) -> Result<Option<Value>> {
    Ok(store
        .conn
        .prepare_cached(
            "SELECT n.id, n.name, n.type, n.summary, n.pinned, n.updated_at,
               (SELECT count(*) FROM observations o WHERE o.node_id = n.id AND o.valid_to IS NULL),
               (SELECT count(*) FROM observations o WHERE o.node_id = n.id AND o.valid_to IS NULL AND o.stale = 1),
               (SELECT count(*) FROM edges WHERE src = n.id AND valid_to IS NULL)
             + (SELECT count(*) FROM edges WHERE dst = n.id AND valid_to IS NULL)
             FROM nodes n WHERE n.id = ?1",
        )?
        .query_row([id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "type": r.get::<_, String>(2)?,
                "summary": r.get::<_, Option<String>>(3)?, "pinned": r.get::<_, i64>(4)? != 0,
                "updated_at": r.get::<_, i64>(5)?, "facts": r.get::<_, i64>(6)?,
                "stale": r.get::<_, i64>(7)?, "degree": r.get::<_, i64>(8)?,
            }))
        })
        .optional()?)
}

/// Bounded breadth-first neighborhood (cycle-safe: each entity is visited once).
fn neighborhood(store: &Store, start: &str, depth: usize, cap: usize) -> Result<Vec<String>> {
    let mut nb = store.conn.prepare_cached(
        "SELECT dst FROM edges WHERE src = ?1 AND valid_to IS NULL
         UNION SELECT src FROM edges WHERE dst = ?1 AND valid_to IS NULL LIMIT 60",
    )?;
    let mut order = vec![start.to_string()];
    let mut seen: HashSet<String> = order.iter().cloned().collect();
    let mut frontier = order.clone();
    for _ in 0..depth {
        let mut next = Vec::new();
        for id in &frontier {
            for n in nb.query_map([id], |r| r.get::<_, String>(0))? {
                let n = n?;
                if order.len() >= cap {
                    return Ok(order);
                }
                if seen.insert(n.clone()) {
                    order.push(n.clone());
                    next.push(n);
                }
            }
        }
        frontier = next;
    }
    Ok(order)
}

// ---------------------------------------------------------------- projects

/// Entity types that stand for a project; their neighborhoods are what the page's
/// project picker narrows the map to.
use crate::pr::PROJECT_TYPES;

/// `project=` value meaning "entities linked to no project".
const NO_PROJECT: &str = "-";

/// How far a project reaches: its direct links only.
const MAX_HOPS: u32 = 1;

/// Which project(s) each entity belongs to: the project entities it is directly
/// linked to by a current relation, in either direction. Nothing further away counts,
/// so a project shows only what was explicitly tied to it. An entity linked to several
/// projects, like a person working on two, belongs to each; a project entity belongs
/// only to itself.
struct Territories {
    /// `(id, name, type)` of each project entity, by name.
    projects: Vec<(String, String, String)>,
    /// Entity id -> (distance, indexes into `projects`).
    owners: HashMap<String, (u32, Vec<usize>)>,
}

impl Territories {
    fn compute(store: &Store) -> Result<Self> {
        let marks = PROJECT_TYPES
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = store.conn.prepare_cached(&format!(
            "SELECT id, name, type FROM nodes WHERE lower(type) IN ({marks}) ORDER BY lower(name), id"
        ))?;
        let projects: Vec<(String, String, String)> = stmt
            .query_map(rusqlite::params_from_iter(PROJECT_TYPES), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut owners: HashMap<String, (u32, Vec<usize>)> = HashMap::new();
        if projects.is_empty() {
            return Ok(Self { projects, owners });
        }
        let mut adj: HashMap<String, Vec<String>> = HashMap::new();
        let mut stmt = store
            .conn
            .prepare_cached("SELECT src, dst FROM edges WHERE valid_to IS NULL")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (a, b) = row?;
            adj.entry(a.clone()).or_default().push(b.clone());
            adj.entry(b).or_default().push(a);
        }
        let mut frontier = Vec::new();
        for (i, (id, _, _)) in projects.iter().enumerate() {
            owners.insert(id.clone(), (0, vec![i]));
            frontier.push(id.clone());
        }
        // One hop only: the frontier never grows past the projects' direct links.
        let mut dist = 0;
        while !frontier.is_empty() && dist < MAX_HOPS {
            let mut next = Vec::new();
            for u in &frontier {
                let mine = owners[u].1.clone();
                for v in adj.get(u).map(Vec::as_slice).unwrap_or(&[]) {
                    match owners.get_mut(v) {
                        None => {
                            owners.insert(v.clone(), (dist + 1, mine.clone()));
                            next.push(v.clone());
                        }
                        // Reached at the same distance from another project: shared.
                        Some((d, o)) if *d == dist + 1 => {
                            for p in &mine {
                                if !o.contains(p) {
                                    o.push(*p);
                                }
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
            frontier = next;
            dist += 1;
        }
        Ok(Self { projects, owners })
    }

    /// Entities in scope for a `project=` value, the project first, or `None` if unknown.
    fn scope(&self, store: &Store, project: &str) -> Result<Option<Vec<String>>> {
        if project == NO_PROJECT {
            let all: Vec<String> = store
                .conn
                .prepare_cached(
                    "SELECT id FROM nodes ORDER BY pinned DESC, access_count DESC, updated_at DESC",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            return Ok(Some(
                all.into_iter()
                    .filter(|id| !self.owners.contains_key(id))
                    .collect(),
            ));
        }
        let Some(idx) = self.projects.iter().position(|(id, _, _)| id == project) else {
            return Ok(None);
        };
        let mut ids: Vec<(&String, u32)> = self
            .owners
            .iter()
            .filter(|(_, (_, o))| o.contains(&idx))
            .map(|(id, (d, _))| (id, *d))
            .collect();
        ids.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));
        Ok(Some(ids.into_iter().map(|(id, _)| id.clone()).collect()))
    }
}

/// Project entities the page can narrow the map to, with how many entities each has.
fn projects(store: &Store) -> Result<Value> {
    let t = Territories::compute(store)?;
    let mut counts = vec![0usize; t.projects.len()];
    for (_, o) in t.owners.values() {
        for p in o {
            counts[*p] += 1;
        }
    }
    let total: i64 = store
        .conn
        .query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))?;
    let list: Vec<Value> = t
        .projects
        .iter()
        .zip(counts)
        .map(|((id, name, ty), n)| json!({"id": id, "name": name, "type": ty, "entities": n}))
        .collect();
    let unassigned = if t.projects.is_empty() {
        0
    } else {
        total as usize - t.owners.len()
    };
    let me = match me(store)? {
        None => Value::Null,
        Some(id) => {
            let (scope, teams) = my_scope(store, &id)?;
            let name = |id: &str| -> Result<String> {
                Ok(store
                    .conn
                    .prepare_cached("SELECT name FROM nodes WHERE id = ?1")?
                    .query_row([id], |r| r.get(0))?)
            };
            let teams: Vec<Value> = teams
                .iter()
                .map(|t| Ok(json!({"id": t, "name": name(t)?})))
                .collect::<Result<_>>()?;
            json!({"id": id, "name": name(&id)?, "teams": teams, "entities": scope.len()})
        }
    };
    Ok(
        json!({"projects": list, "unassigned": unassigned, "none": NO_PROJECT, "me": me, "mine": MINE}),
    )
}

// ---------------------------------------------------------------- profile

/// `project=` value meaning "my view": me, my teams and what they work on.
const MINE: &str = "@me";
/// Entity types that stand for a team a person belongs to.
const TEAM_TYPES: &[&str] = &["team", "squad", "group"];

/// The person entity for whoever runs cairn: `$CAIRN_ME` (an id, name or alias),
/// else the project's git `user.name`, then `user.email`, matched to a person.
fn me(store: &Store) -> Result<Option<String>> {
    let names: Vec<String> = match std::env::var("CAIRN_ME")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        Some(v) => vec![v],
        None => ["user.name", "user.email"]
            .iter()
            .filter_map(|k| crate::git::git(&store.root, &["config", k]))
            .collect(),
    };
    let ty = |id: &str| -> Result<Option<String>> {
        Ok(store
            .conn
            .prepare_cached("SELECT lower(type) FROM nodes WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?)
    };
    for name in names.iter().filter(|n| !n.is_empty()) {
        for r in [format!("person:{name}"), name.clone()] {
            if let Some(id) = store.resolve(&r)?
                && ty(&id)?.as_deref() == Some("person")
            {
                return Ok(Some(id));
            }
        }
    }
    Ok(None)
}

/// Current neighbours of an entity, with their types.
fn links(store: &Store, id: &str) -> Result<Vec<(String, String)>> {
    Ok(store
        .conn
        .prepare_cached(
            "SELECT n.id, lower(n.type) FROM nodes n JOIN (
               SELECT dst AS o FROM edges WHERE src = ?1 AND valid_to IS NULL
               UNION SELECT src FROM edges WHERE dst = ?1 AND valid_to IS NULL) x ON x.o = n.id
             ORDER BY n.id",
        )?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?)
}

/// My view: me, my teams, the projects either of us is linked to, and everything
/// directly linked to those teams and projects (a team's services, a project's
/// people and work). Most relevant first. Returns `(scope, teams)`.
fn my_scope(store: &Store, me: &str) -> Result<(Vec<String>, Vec<String>)> {
    let mine = links(store, me)?;
    let teams: Vec<String> = mine
        .iter()
        .filter(|(_, t)| TEAM_TYPES.contains(&t.as_str()))
        .map(|(id, _)| id.clone())
        .collect();
    let mut hubs = teams.clone();
    let mut around = mine;
    for t in &teams {
        around.extend(links(store, t)?);
    }
    hubs.extend(
        around
            .iter()
            .filter(|(_, t)| PROJECT_TYPES.contains(&t.as_str()))
            .map(|(id, _)| id.clone()),
    );
    let mut order = vec![me.to_string()];
    let mut seen: HashSet<String> = order.iter().cloned().collect();
    let mut add = |id: &String, order: &mut Vec<String>| {
        if seen.insert(id.clone()) {
            order.push(id.clone());
        }
    };
    for h in &hubs {
        add(h, &mut order);
    }
    for (id, _) in &around {
        add(id, &mut order);
    }
    for h in hubs.iter().filter(|h| !teams.contains(h)) {
        for (id, _) in links(store, h)? {
            add(&id, &mut order);
        }
    }
    Ok((order, teams))
}

/// The `project=` scope of a request, as a set, if one was asked for.
fn project_scope(store: &Store, q: &HashMap<String, String>) -> Result<Option<Vec<String>>> {
    match q.get("project").map(|p| p.trim()).filter(|p| !p.is_empty()) {
        None => Ok(None),
        Some(MINE) => match me(store)? {
            Some(id) => Ok(Some(my_scope(store, &id)?.0)),
            None => Err("no profile: no person entity matches you (set CAIRN_ME)".into()),
        },
        Some(p) => Territories::compute(store)?
            .scope(store, p)?
            .map(Some)
            .ok_or_else(|| format!("unknown project `{p}`").into()),
    }
}

fn graph(store: &Store, q: &HashMap<String, String>) -> Result<Value> {
    let limit = q
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_GRAPH_LIMIT)
        .clamp(1, 2000);
    let filter = filter_from_query(q);
    let mut scope_total = None;
    let mut scoped = false;
    let mut ids: Vec<String> = if let Some(focus) = q.get("focus").filter(|f| !f.is_empty()) {
        let id = store
            .resolve(focus)?
            .ok_or_else(|| format!("unknown entity `{focus}`"))?;
        let depth = q
            .get("depth")
            .and_then(|v| v.parse().ok())
            .unwrap_or(2)
            .min(3);
        neighborhood(store, &id, depth, limit)?
    } else if let Some(mut scope) = project_scope(store, q)? {
        scope_total = Some(scope.len() as i64);
        scoped = true;
        scope.truncate(limit);
        scope
    } else if !filter.is_empty() {
        search::list(store, &filter, limit)?.0
    } else {
        store
            .conn
            .prepare_cached("SELECT id FROM nodes ORDER BY pinned DESC, access_count DESC, updated_at DESC LIMIT ?1")?
            .query_map([limit as i64], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    // Entities the page asked to keep visible (search results, selection). Watching a
    // project shows nothing beyond it, so outside entities aren't brought in then.
    if let Some(inc) = q.get("include").filter(|_| !scoped) {
        for raw in inc
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(200)
        {
            if let Some(id) = store.resolve(raw)?
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
    }
    let set: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut nodes = Vec::with_capacity(ids.len());
    for id in &ids {
        if let Some(n) = node_summary(store, id)? {
            nodes.push(n);
        }
    }
    let mut edges = Vec::new();
    let mut stmt = store
        .conn
        .prepare_cached("SELECT rel, dst, stale FROM edges WHERE src = ?1 AND valid_to IS NULL")?;
    for id in &ids {
        for row in stmt.query_map([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? != 0,
            ))
        })? {
            let (rel, dst, stale) = row?;
            if set.contains(dst.as_str()) {
                edges.push(json!({"src": id, "rel": rel, "dst": dst, "stale": stale}));
            }
        }
    }
    let total: i64 = match scope_total {
        Some(n) => n,
        None => store
            .conn
            .query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))?,
    };
    Ok(json!({"nodes": nodes, "edges": edges, "total": total}))
}

fn node(store: &Store, raw: &str) -> Result<Value> {
    let id = store
        .resolve(raw)?
        .ok_or_else(|| format!("unknown entity `{raw}`"))?;
    let mut n = node_summary(store, &id)?.ok_or("entity vanished")?;
    let conn = &store.conn;
    let aliases: Vec<String> = conn
        .prepare_cached("SELECT alias FROM aliases WHERE node_id = ?1 ORDER BY alias")?
        .query_map([&id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let facts: Vec<Value> = conn
        .prepare_cached(
            "SELECT id, text, source, stale, created_at FROM observations
             WHERE node_id = ?1 AND valid_to IS NULL ORDER BY created_at DESC, id DESC",
        )?
        .query_map([&id], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "text": r.get::<_, String>(1)?, "source": r.get::<_, Option<String>>(2)?,
                      "stale": r.get::<_, i64>(3)? != 0, "created_at": r.get::<_, i64>(4)?}))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let history: Vec<Value> = conn
        .prepare_cached(
            "SELECT id, text, valid_to, superseded_by FROM observations
             WHERE node_id = ?1 AND valid_to IS NOT NULL ORDER BY valid_to DESC, id DESC LIMIT 20",
        )?
        .query_map([&id], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "text": r.get::<_, String>(1)?, "retired_at": r.get::<_, i64>(2)?,
                      "replaced_by": r.get::<_, Option<i64>>(3)?}))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let rel = |sql: &str| -> Result<Vec<Value>> {
        Ok(conn
            .prepare_cached(sql)?
            .query_map([&id], |r| {
                Ok(json!({"rel": r.get::<_, String>(0)?, "id": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
                          "type": r.get::<_, String>(3)?, "stale": r.get::<_, i64>(4)? != 0, "source": r.get::<_, Option<String>>(5)?}))
            })?
            .collect::<std::result::Result<_, _>>()?)
    };
    let outgoing = rel(
        "SELECT e.rel, e.dst, n.name, n.type, e.stale, e.source FROM edges e JOIN nodes n ON n.id = e.dst
         WHERE e.src = ?1 AND e.valid_to IS NULL ORDER BY e.rel, n.name",
    )?;
    let incoming = rel(
        "SELECT e.rel, e.src, n.name, n.type, e.stale, e.source FROM edges e JOIN nodes n ON n.id = e.src
         WHERE e.dst = ?1 AND e.valid_to IS NULL ORDER BY e.rel, n.name",
    )?;
    let created: i64 =
        conn.query_row("SELECT created_at FROM nodes WHERE id = ?1", [&id], |r| {
            r.get(0)
        })?;
    let obj = n.as_object_mut().expect("object");
    obj.insert("aliases".into(), json!(aliases));
    obj.insert("created_at".into(), json!(created));
    obj.insert("fact_list".into(), json!(facts));
    obj.insert("history".into(), json!(history));
    obj.insert("outgoing".into(), json!(outgoing));
    obj.insert("incoming".into(), json!(incoming));
    Ok(n)
}

fn search_api(store: &Store, q: &HashMap<String, String>) -> Result<Value> {
    let query = q
        .get("q")
        .map(String::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let filter = filter_from_query(q);
    let mode: Mode = match q.get("mode").map(String::as_str).unwrap_or("hybrid") {
        "exact" => Mode::Exact,
        "keyword" => Mode::Keyword,
        "semantic" => Mode::Semantic,
        _ => Mode::Hybrid,
    };
    let limit = q
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(25usize)
        .clamp(1, 100);
    let hits = search::search(
        store,
        &query,
        &SearchOpts {
            mode,
            limit,
            filter: &filter,
            case_sensitive: false,
        },
    )?;
    let mut text = store
        .conn
        .prepare_cached("SELECT text FROM observations WHERE id = ?1")?;
    let mut results = Vec::new();
    for (id, score) in &hits.seeds {
        let Some(mut n) = node_summary(store, id)? else {
            continue;
        };
        let matched: Vec<Value> = hits
            .matched
            .get(id)
            .map(|ids| {
                ids.iter()
                    .take(3)
                    .filter_map(|f| {
                        text.query_row([f], |r| r.get::<_, String>(0)).ok().map(|t| {
                            json!({"id": f, "text": t, "via": hits.fact_via.get(f).cloned().unwrap_or_default()})
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let o = n.as_object_mut().expect("object");
        o.insert("score".into(), json!(score));
        o.insert(
            "via".into(),
            json!(hits.via.get(id).cloned().unwrap_or_default()),
        );
        o.insert("matched".into(), json!(matched));
        results.push(n);
    }
    Ok(json!({"results": results, "notes": hits.notes, "suggestions": hits.suggestions}))
}

/// Entity types that are units of work on the timeline.
const WORK_TYPES: &[&str] = &["task", "issue", "milestone", "pr", crate::pr::PR_TYPE];

/// Work for the timeline: tasks, issues and PRs in scope, everything below them, and
/// whatever blocks them from anywhere (another team's PR, say), plus the `deps`
/// between them (`src` must finish before `dst`) and the lane each item runs in.
/// A lane is the item's parent task, else the task itself, else its project, else
/// its repo or tracker team. Without `project=`, all work.
fn timeline(store: &Store, q: &HashMap<String, String>) -> Result<Value> {
    let conn = &store.conn;
    let marks = WORK_TYPES.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let mut work: HashMap<String, (String, String, Option<String>, i64)> = HashMap::new();
    let mut stmt = conn.prepare(&format!(
        "SELECT id, name, lower(type), summary, updated_at FROM nodes WHERE lower(type) IN ({marks})"
    ))?;
    for row in stmt.query_map(rusqlite::params_from_iter(WORK_TYPES), |r| {
        Ok((
            r.get::<_, String>(0)?,
            (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?),
        ))
    })? {
        let (id, v) = row?;
        work.insert(id, v);
    }
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    let mut deps: Vec<(String, String)> = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT src, rel, dst FROM edges WHERE valid_to IS NULL
         AND rel IN ('blocks', 'depends_on', 'part_of', 'subtask_of') ORDER BY id",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (src, rel, dst) = row?;
        match rel.as_str() {
            "blocks" => deps.push((src, dst)),
            "depends_on" => deps.push((dst, src)),
            _ => parents.entry(src).or_default().push(dst),
        }
    }
    deps.retain(|(a, b)| a != b && work.contains_key(a) && work.contains_key(b));

    let mut ids: HashSet<String> = match project_scope(store, q)? {
        None => work.keys().cloned().collect(),
        Some(scope) => {
            let mut set: HashSet<String> = scope.into_iter().collect();
            loop {
                let below: Vec<String> = parents
                    .iter()
                    .filter(|(c, ps)| {
                        work.contains_key(*c)
                            && !set.contains(*c)
                            && ps.iter().any(|p| set.contains(p))
                    })
                    .map(|(c, _)| c.clone())
                    .collect();
                if below.is_empty() {
                    break;
                }
                set.extend(below);
            }
            set.retain(|id| work.contains_key(id));
            // Blockers from anywhere, and what blocks them.
            loop {
                let blockers: Vec<String> = deps
                    .iter()
                    .filter(|(a, b)| set.contains(b) && !set.contains(a))
                    .map(|(a, _)| a.clone())
                    .collect();
                if blockers.is_empty() {
                    break;
                }
                set.extend(blockers);
            }
            set
        }
    };
    ids.retain(|id| work.contains_key(id));
    deps.retain(|(a, b)| ids.contains(a) && ids.contains(b));

    let is_task = |id: &str| {
        matches!(
            work.get(id).map(|w| w.1.as_str()),
            Some("task" | "milestone")
        )
    };
    let work_parent = |id: &str| -> Option<String> {
        parents
            .get(id)?
            .iter()
            .find(|p| work.contains_key(*p) && *p != id)
            .cloned()
    };
    let lane_of = |id: &str| -> String {
        let mut cur = id.to_string();
        for _ in 0..8 {
            match work_parent(&cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
        if is_task(&cur) {
            return cur;
        }
        if let Some(p) = parents.get(&cur).and_then(|ps| ps.first()) {
            return p.clone();
        }
        // pr:dashboard-123, pr:owner/repo#12 -> repo; issue:con-12 -> team key.
        let bare = cur.split_once(':').map_or(cur.as_str(), |(_, b)| b);
        let bare = bare.rsplit('/').next().unwrap_or(bare);
        let group = bare
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .trim_end_matches(['-', '#']);
        format!("~{}", if group.is_empty() { bare } else { group })
    };

    let mut url = conn.prepare_cached(
        "SELECT alias FROM aliases WHERE node_id = ?1 AND alias LIKE 'http%' LIMIT 1",
    )?;
    let mut name_of = conn.prepare_cached("SELECT name FROM nodes WHERE id = ?1")?;
    // The latest hand-written fact: usually where the work stands or what's next.
    let mut last_note = conn.prepare_cached(
        "SELECT text FROM observations WHERE node_id = ?1 AND valid_to IS NULL
         AND text NOT LIKE 'State: %' AND text NOT LIKE 'Checks: %' ORDER BY created_at DESC, id DESC LIMIT 1",
    )?;
    let mut ordered: Vec<&String> = ids.iter().collect();
    ordered.sort();
    let mut items = Vec::new();
    let mut lanes: Vec<String> = Vec::new();
    for id in ordered {
        let (name, ty, summary, updated) = &work[id];
        let state = if ty == "pr" || ty == crate::pr::PR_TYPE {
            pr_state(store, id)?
        } else {
            summary
                .as_deref()
                .map(|s| s.split(" · ").next().unwrap_or(s).trim())
                .filter(|s| s.len() <= 24)
                .map(str::to_string)
        };
        let lane = lane_of(id);
        if !lanes.contains(&lane) {
            lanes.push(lane.clone());
        }
        let link: Option<String> = url.query_row([id], |r| r.get(0)).optional()?;
        let note: Option<String> = last_note.query_row([id], |r| r.get(0)).optional()?;
        items.push(
            json!({"id": id, "name": name, "type": ty, "state": state, "summary": summary,
            "url": link, "updated_at": updated, "lane": lane, "parent": work_parent(id), "note": note}),
        );
    }
    let mut lane_list = Vec::new();
    for l in lanes {
        let name = match l.strip_prefix('~') {
            Some(g) => g.to_string(),
            None => name_of
                .query_row([&l], |r| r.get(0))
                .optional()?
                .unwrap_or_else(|| l.clone()),
        };
        lane_list.push(json!({"id": l, "name": name}));
    }
    let deps: Vec<Value> = deps
        .iter()
        .map(|(a, b)| json!({"src": a, "dst": b}))
        .collect();
    Ok(json!({"items": items, "deps": deps, "lanes": lane_list}))
}

/// Focuses: the threads of work going on now, each boiled down to its `Status:`,
/// `Next:` and `Blocked:` facts plus the work linked to it (`part_of`), newest first.
/// The focus agent job writes them (see `jobs::queue_focus_refresh`).
fn focuses(store: &Store) -> Result<Value> {
    let conn = &store.conn;
    let mut facts = conn.prepare_cached(
        "SELECT id, text, created_at FROM observations WHERE node_id = ?1 AND valid_to IS NULL
         ORDER BY created_at DESC, id DESC",
    )?;
    let mut members = conn.prepare_cached(
        "SELECT n.id, n.name, lower(n.type), n.summary, n.updated_at FROM edges e JOIN nodes n ON n.id = e.src
         WHERE e.dst = ?1 AND e.rel = 'part_of' AND e.valid_to IS NULL ORDER BY n.updated_at DESC",
    )?;
    let mut url = conn.prepare_cached(
        "SELECT alias FROM aliases WHERE node_id = ?1 AND alias LIKE 'http%' LIMIT 1",
    )?;
    let ids: Vec<(String, String, Option<String>, i64)> = conn
        .prepare_cached(
            "SELECT id, name, summary, updated_at FROM nodes WHERE lower(type) = 'focus' ORDER BY updated_at DESC",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out = Vec::new();
    for (id, name, summary, updated) in ids {
        let (mut status, mut next, mut blocked, mut notes) = (None, None, Vec::new(), Vec::new());
        for row in facts.query_map([&id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })? {
            let (fid, text, at) = row?;
            let f = |t: &str| json!({"id": fid, "text": t.trim(), "at": at});
            if let Some(t) = text.strip_prefix("Status:") {
                status.get_or_insert(f(t));
            } else if let Some(t) = text.strip_prefix("Next:") {
                next.get_or_insert(f(t));
            } else if let Some(t) = text.strip_prefix("Blocked:") {
                blocked.push(f(t));
            } else {
                notes.push(f(&text));
            }
        }
        let mut work = Vec::new();
        for row in members.query_map([&id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })? {
            let (mid, mname, ty, msum, mupd) = row?;
            let state = if ty == "pr" || ty == crate::pr::PR_TYPE {
                pr_state(store, &mid)?
            } else {
                msum.as_deref()
                    .map(|s| s.split(" · ").next().unwrap_or(s).trim().to_string())
                    .filter(|s| s.len() <= 24)
            };
            let link: Option<String> = url.query_row([&mid], |r| r.get(0)).optional()?;
            work.push(json!({"id": mid, "name": mname, "type": ty, "state": state, "url": link, "updated_at": mupd}));
        }
        notes.truncate(3);
        out.push(
            json!({"id": id, "name": name, "summary": summary, "updated_at": updated,
            "status": status, "next": next, "blocked": blocked, "notes": notes, "work": work}),
        );
    }
    let job = crate::jobs::last_focus_job(store)?;
    Ok(json!({"focuses": out, "job": job}))
}

/// A PR's state: its synced `State:` fact, else a hand-written fact that says it merged
/// or closed. `None` means still open as far as memory knows.
/// A PR's state as GitHub last reported it (`pr sync` keeps it current); `None` if never checked.
fn pr_state(store: &Store, id: &str) -> Result<Option<String>> {
    Ok(crate::pr::current_state(store, id)?.map(|s| s.label().to_string()))
}

/// PR state keyed by lowercase `repo#number`, so the UI can badge any PR link.
/// Unchecked PRs are left out: no icon beats a wrong one.
fn prs(store: &Store) -> Result<Value> {
    let rows: Vec<(String, Option<String>)> = store
        .conn
        .prepare_cached(
            "SELECT n.id, group_concat(a.alias, char(10)) FROM nodes n
               LEFT JOIN aliases a ON a.node_id = n.id AND a.alias LIKE 'http%'
              WHERE lower(n.type) IN ('pr', ?1) GROUP BY n.id",
        )?
        .query_map([crate::pr::PR_TYPE], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out = serde_json::Map::new();
    for (id, aliases) in rows {
        let mut keys: Vec<String> = aliases
            .iter()
            .flat_map(|a| a.lines())
            .filter_map(crate::pr::PrRef::parse_url)
            .map(|r| format!("{}#{}", r.repo, r.number).to_lowercase())
            .collect();
        let tail = id.strip_prefix("pr:").unwrap_or("");
        let tail = tail.rsplit('/').next().unwrap_or(tail);
        if let Some((repo, n)) = tail.rsplit_once(['#', '-'])
            && !repo.is_empty()
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
        {
            keys.push(format!("{repo}#{n}").to_lowercase());
        }
        if keys.is_empty() {
            continue;
        }
        let Some(state) = pr_state(store, &id)? else {
            continue;
        };
        for k in keys {
            out.insert(k, json!(state));
        }
    }
    Ok(Value::Object(out))
}

fn overview(store: &Store, q: &HashMap<String, String>) -> Result<Value> {
    let conn = &store.conn;
    let scope: Option<HashSet<String>> = project_scope(store, q)?.map(|v| v.into_iter().collect());
    let in_scope = |id: &str| scope.as_ref().is_none_or(|s| s.contains(id));
    let stale: Vec<Value> = conn
        .prepare_cached(
            "SELECT o.id, o.node_id, n.name, o.text, o.source FROM observations o INDEXED BY obs_stale
             JOIN nodes n ON n.id = o.node_id WHERE o.valid_to IS NULL AND o.stale = 1
             ORDER BY o.created_at DESC LIMIT 2000",
        )?
        .query_map([], |r| {
            Ok(json!({"id": r.get::<_, i64>(0)?, "entity": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?,
                      "text": r.get::<_, String>(3)?, "source": r.get::<_, Option<String>>(4)?}))
        })?
        .filter(|v| v.as_ref().map_or(true, |v| in_scope(v["entity"].as_str().unwrap_or(""))))
        .take(20)
        .collect::<std::result::Result<_, _>>()?;
    let recent: Vec<Value> = conn
        .prepare_cached("SELECT id, name, type, updated_at FROM nodes ORDER BY updated_at DESC")?
        .query_map([], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "type": r.get::<_, String>(2)?,
                      "updated_at": r.get::<_, i64>(3)?}))
        })?
        .filter(|v| v.as_ref().map_or(true, |v| in_scope(v["id"].as_str().unwrap_or(""))))
        .take(12)
        .collect::<std::result::Result<_, _>>()?;
    // Pull requests, newest activity first; the state is the summary's first part.
    let prs: Vec<Value> = conn
        .prepare_cached(
            "SELECT id, name, summary, updated_at FROM nodes WHERE type = ?1 ORDER BY updated_at DESC",
        )?
        .query_map([crate::pr::PR_TYPE], |r| {
            let summary: Option<String> = r.get(2)?;
            let state = summary
                .as_deref()
                .map(|s| s.split(" · ").next().unwrap_or(s))
                .and_then(crate::pr::PrState::parse)
                .map(|s| s.label());
            Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?,
                      "state": state, "updated_at": r.get::<_, i64>(3)?}))
        })?
        .filter(|v| v.as_ref().map_or(true, |v| in_scope(v["id"].as_str().unwrap_or(""))))
        .take(60)
        .collect::<std::result::Result<_, _>>()?;
    Ok(json!({"stale": stale, "recent": recent, "prs": prs}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, path: &str, headers: &[(&str, &str)]) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            query: HashMap::new(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: vec![],
        }
    }

    #[test]
    fn origin_checks() {
        let ok = req("GET", "/", &[("host", "127.0.0.1:7878")]);
        assert!(check_origin(&ok, 7878).is_ok());
        assert!(check_origin(&req("GET", "/", &[("host", "localhost:7878")]), 7878).is_ok());
        assert!(check_origin(&req("GET", "/", &[("host", "cairn.localhost:7878")]), 7878).is_ok());
        assert!(
            check_origin(&req("GET", "/", &[("host", "evil.example:7878")]), 7878).is_err(),
            "DNS rebinding"
        );
        assert!(check_origin(&req("GET", "/", &[("host", "127.0.0.1:9999")]), 7878).is_err());
        assert!(check_origin(&req("GET", "/", &[]), 7878).is_err());
        let xo = req(
            "POST",
            "/api/action/dismiss",
            &[
                ("host", "127.0.0.1:7878"),
                ("origin", "https://evil.example"),
            ],
        );
        assert!(check_origin(&xo, 7878).is_err());
        let same = req(
            "POST",
            "/api/action/dismiss",
            &[
                ("host", "127.0.0.1:7878"),
                ("origin", "http://127.0.0.1:7878"),
            ],
        );
        assert!(check_origin(&same, 7878).is_ok());
    }

    #[test]
    fn caps_connections() {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let a = ConnSlot::acquire(&COUNT, 2).unwrap();
        let _b = ConnSlot::acquire(&COUNT, 2).unwrap();
        assert!(ConnSlot::acquire(&COUNT, 2).is_none());
        drop(a);
        assert!(ConnSlot::acquire(&COUNT, 2).is_some());
        assert_eq!(COUNT.load(Ordering::Acquire), 1);
    }

    #[test]
    fn rejects_conflicting_content_length() {
        let raw = |cl: &str| format!("POST / HTTP/1.1\r\nHost: x\r\n{cl}\r\nab");
        let r = read_request(raw("Content-Length: 2\r\ncontent-length: 0\r\n").as_bytes());
        assert_eq!(r.err().map(|e| e.status), Some(400));
        let ok = read_request(raw("Content-Length: 2\r\nContent-Length: 2\r\n").as_bytes());
        assert_eq!(ok.ok().map(|r| r.body), Some(b"ab".to_vec()));
    }

    #[test]
    fn tokens_are_random_hex() {
        let a = random_token();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, random_token());
    }
}
