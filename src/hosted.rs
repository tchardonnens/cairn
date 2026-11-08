//! `cairn serve --http ADDR`: MCP over HTTP for several people, one SQLite file each.
//!
//! Meant to sit behind a TLS-terminating proxy (Traefik). Each request carries
//! `Authorization: Bearer <token>`; the token picks the tenant, and the tenant picks
//! `$CAIRN_DATA/tenants/<tenant>/graph.db`. A token is either a static one from the
//! tokens file or an OAuth access token checked with the provider (`oauth.rs`). Tenant
//! names come only from the tokens file or the OAuth allowlist, never from the request.
//! The server can read every tenant's memory in plaintext.

use crate::embed::{self, EmbedHandle};
use crate::mcp::Server;
use crate::oauth::{self, Oauth};
use crate::store::Store;
use crate::ui::{ConnSlot, MAX_CONNECTIONS, Request, Response, read_request, write_response};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, mpsc};
use std::time::Duration;

static OPEN_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);
const MIN_TOKEN_LEN: usize = 32;

/// `(tenant, token)` pairs. A tenant may have several tokens (one per device), so one
/// can be revoked without the others.
pub type Tokens = Vec<(String, String)>;

pub fn valid_tenant(t: &str) -> bool {
    (1..=32).contains(&t.len())
        && t.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !t.starts_with('-')
}

/// How requests authenticate: static tokens, OAuth, or both. At least one is set.
#[derive(Default)]
pub struct Auth {
    pub tokens: Tokens,
    pub oauth: Option<Oauth>,
}

impl Auth {
    fn tenant_for(&self, req: &Request) -> Option<String> {
        if let Some(t) = tenant_for(&self.tokens, req) {
            return Some(t.to_string());
        }
        let given = bearer(req)?;
        self.oauth.as_ref()?.tenant_for(given)
    }

    fn unauthorized(&self) -> Response {
        let mut r = Response::error(401, "missing or invalid bearer token");
        r.www_authenticate = self.oauth.as_ref().map(Oauth::challenge);
        r
    }
}

fn bearer(req: &Request) -> Option<&str> {
    let v = req.headers.get("authorization")?;
    let (scheme, token) = v.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// Parse a tokens file: one `tenant:token` per line, `#` comments and blank lines ignored.
pub fn parse_tokens(text: &str) -> Result<Tokens, String> {
    let mut out: Tokens = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let n = i + 1;
        let (tenant, token) = line
            .split_once(':')
            .ok_or(format!("line {n}: expected tenant:token"))?;
        let (tenant, token) = (tenant.trim(), token.trim());
        if !valid_tenant(tenant) {
            return Err(format!("line {n}: tenant must match [a-z0-9-]{{1,32}}"));
        }
        if token.len() < MIN_TOKEN_LEN || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(format!(
                "line {n}: token must be at least {MIN_TOKEN_LEN} printable characters"
            ));
        }
        if out.iter().any(|(_, t)| t == token) {
            return Err(format!("line {n}: token already used"));
        }
        out.push((tenant.to_string(), token.to_string()));
    }
    if out.is_empty() {
        return Err("no tokens".into());
    }
    Ok(out)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The tenant a request authenticates as. Checks every token so timing doesn't say which matched.
fn tenant_for<'a>(tokens: &'a Tokens, req: &Request) -> Option<&'a str> {
    let given = bearer(req)?.as_bytes();
    let mut found = None;
    for (tenant, token) in tokens {
        if ct_eq(token.as_bytes(), given) {
            found = Some(tenant.as_str());
        }
    }
    found
}

pub fn tenant_dir(data: &Path, tenant: &str) -> PathBuf {
    debug_assert!(valid_tenant(tenant));
    data.join("tenants").join(tenant)
}

fn open_tenant(data: &Path, tenant: &str, embed: &EmbedHandle) -> crate::db::Result<Server> {
    let dir = tenant_dir(data, tenant);
    let path = dir.join("graph.db");
    let store = Store::new(crate::db::open(&path)?, dir.clone());
    let notify = embed::spawn_worker(path, dir, embed.clone());
    crate::log(format_args!("opened tenant {tenant}"));
    Ok(Server::with_store(
        store.with_embedder(embed.clone()).with_notify(notify),
    ))
}

type Job = (String, Value, mpsc::Sender<Vec<Value>>);

pub fn serve(
    listener: TcpListener,
    data: PathBuf,
    auth: Auth,
    embed: EmbedHandle,
    on_ready: impl FnOnce(&str),
) -> std::io::Result<()> {
    let addr = listener.local_addr()?;
    let (tx, rx) = mpsc::channel::<Job>();
    let auth = Arc::new(auth);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let Some(slot) = ConnSlot::acquire(&OPEN_CONNECTIONS, MAX_CONNECTIONS) else {
                continue;
            };
            let (tx, auth) = (tx.clone(), Arc::clone(&auth));
            std::thread::spawn(move || {
                let _slot = slot;
                let _ = serve_connection(stream, &auth, &tx);
            });
        }
    });
    on_ready(&format!("http://{addr}/mcp"));
    // One owner thread for every store: Store isn't Sync, and SQLite writes serialize anyway.
    // shortcut: one thread for all tenants, fine for a handful of people; shard per tenant if it queues.
    let mut servers: HashMap<String, Server> = HashMap::new();
    for (tenant, msg, reply) in rx {
        if !servers.contains_key(&tenant) {
            match open_tenant(&data, &tenant, &embed) {
                Ok(s) => {
                    servers.insert(tenant.clone(), s);
                }
                Err(err) => {
                    crate::log(format_args!("can't open tenant {tenant}: {err}"));
                    let _ = reply.send(vec![json!({"jsonrpc": "2.0", "id": msg.get("id"),
                        "error": {"code": -32603, "message": "can't open memory"}})]);
                    continue;
                }
            }
        }
        let server = servers.get_mut(&tenant).expect("just inserted");
        let out = match &msg {
            Value::Array(batch) => batch.iter().flat_map(|m| server.on_message(m)).collect(),
            m => server.on_message(m),
        };
        let _ = reply.send(out);
    }
    Ok(())
}

fn serve_connection(
    mut stream: TcpStream,
    auth: &Auth,
    tx: &mpsc::Sender<Job>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let resp = match read_request(&mut stream) {
        Ok(req) => handle(&req, auth, tx),
        Err(r) => r,
    };
    write_response(&mut stream, &resp)
}

fn handle(req: &Request, auth: &Auth, tx: &mpsc::Sender<Job>) -> Response {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/healthz") => Response::json(200, json!({"ok": true})),
        ("GET", p)
            if auth.oauth.is_some()
                && (p == oauth::METADATA_PATH || p == format!("{}/mcp", oauth::METADATA_PATH)) =>
        {
            Response::json(200, auth.oauth.as_ref().expect("checked").metadata())
        }
        (_, "/mcp") => {
            let Some(tenant) = auth.tenant_for(req) else {
                return auth.unauthorized();
            };
            if req.method != "POST" {
                // No server-sent events: every reply comes back in the POST response.
                return Response::error(405, "POST only");
            }
            let msg: Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(err) => {
                    return Response::json(
                        400,
                        json!({"jsonrpc": "2.0", "id": null,
                        "error": {"code": -32700, "message": format!("parse error: {err}")}}),
                    );
                }
            };
            let batch = msg.is_array();
            let (rtx, rrx) = mpsc::channel();
            if tx.send((tenant, msg, rtx)).is_err() {
                return Response::error(500, "server stopped");
            }
            let mut out = rrx.recv().unwrap_or_default();
            match (out.len(), batch) {
                (0, _) => Response {
                    status: 202,
                    content_type: "application/json",
                    body: Vec::new(),
                    www_authenticate: None,
                },
                (1, false) => Response::json(200, out.remove(0)),
                _ => Response::json(200, Value::Array(out)),
            }
        }
        _ => Response::error(404, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn tenants() {
        assert!(valid_tenant("alice") && valid_tenant("a-1"));
        for bad in ["", "-a", "A", "a/b", "..", "a.b", &"a".repeat(33)] {
            assert!(!valid_tenant(bad), "{bad}");
        }
    }

    #[test]
    fn tokens_file() {
        let t = parse_tokens(&format!("# c\n\nalice:{T}\nalice: {T}x\n")).unwrap();
        assert_eq!(t.len(), 2);
        assert!(parse_tokens(&format!("../x:{T}")).is_err());
        assert!(parse_tokens("alice:short").is_err());
        assert!(parse_tokens(&format!("a:{T}\nb:{T}")).is_err()); // shared token
        assert!(parse_tokens("# only comments").is_err());
    }

    #[test]
    fn bearer_picks_tenant() {
        let tokens = parse_tokens(&format!("alice:{T}\nbob:{T}b")).unwrap();
        let req = |auth: &str| Request {
            method: "POST".into(),
            path: "/mcp".into(),
            query: HashMap::new(),
            headers: HashMap::from([("authorization".into(), auth.into())]),
            body: vec![],
        };
        assert_eq!(
            tenant_for(&tokens, &req(&format!("Bearer {T}b"))),
            Some("bob")
        );
        assert_eq!(
            tenant_for(&tokens, &req(&format!("Bearer {T}"))),
            Some("alice")
        );
        assert_eq!(tenant_for(&tokens, &req("Bearer nope")), None);
        assert_eq!(tenant_for(&tokens, &req(T)), None);
    }
}
