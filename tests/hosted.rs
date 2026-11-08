//! `cairn serve --http`: bearer auth and one graph per tenant, over real HTTP.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};

const ALICE: &str = "alice-token-0123456789abcdef0123456789";
const BOB: &str = "bob-token-0123456789abcdef0123456789ab";

struct Hosted {
    child: Child,
    port: u16,
    tmp: tempfile::TempDir,
}

impl Drop for Hosted {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn start() -> Hosted {
    start_with(true, &[])
}

fn start_with(with_tokens: bool, env: &[(&str, String)]) -> Hosted {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cairn"));
    cmd.args(["serve", "--http", "127.0.0.1:0"])
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("CAIRN_DATA", tmp.path().join("data"))
        .env("CAIRN_EMBED", "hash")
        .env_remove("CAIRN_TOKENS_FILE")
        .stderr(Stdio::piped());
    if with_tokens {
        let tokens = tmp.path().join("tokens");
        std::fs::write(&tokens, format!("alice:{ALICE}\nbob:{BOB}\n")).unwrap();
        cmd.env("CAIRN_TOKENS_FILE", &tokens);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("hosted MCP on") {
        line.clear();
        assert!(err.read_line(&mut line).unwrap() > 0, "server exited");
    }
    std::thread::spawn(move || std::io::copy(&mut err, &mut std::io::sink()));
    let port = line.trim().rsplit(':').next().unwrap();
    let port = port.trim_end_matches("/mcp").parse().unwrap();
    Hosted { child, port, tmp }
}

impl Hosted {
    /// `(status, head, body)`.
    fn raw(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &str,
    ) -> (u16, String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let status = out[9..12].parse().unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        (status, head.to_string(), body.to_string())
    }

    fn post(&self, token: Option<&str>, body: &Value) -> (u16, String) {
        let (status, _, body) = self.raw("POST", "/mcp", token, &body.to_string());
        (status, body)
    }

    fn tool(&self, token: &str, name: &str, args: Value) -> String {
        let (status, body) = self.post(
            Some(token),
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": name, "arguments": args}}),
        );
        assert_eq!(status, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        v["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

#[test]
fn rejects_missing_and_wrong_tokens() {
    let h = start();
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    assert_eq!(h.post(None, &ping).0, 401);
    assert_eq!(
        h.post(Some("alice-token-0123456789abcdef012345678x"), &ping)
            .0,
        401
    );
    assert_eq!(h.post(Some(ALICE), &ping).0, 200);
    // Notifications have no reply.
    let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    assert_eq!(h.post(Some(ALICE), &note).0, 202);
}

#[test]
fn tenants_are_isolated() {
    let h = start();
    h.tool(
        ALICE,
        "remember",
        json!({"entities": [{"id": "garden", "type": "concept"}],
               "observations": [{"entity": "garden", "text": "tomatoes go in the north bed"}]}),
    );
    assert!(
        h.tool(ALICE, "recall", json!({"query": "tomatoes"}))
            .contains("north bed")
    );
    assert!(
        !h.tool(BOB, "recall", json!({"query": "tomatoes"}))
            .contains("north bed")
    );
    let data = h.tmp.path().join("data/tenants");
    assert!(data.join("alice/graph.db").exists());
    assert!(data.join("bob/graph.db").exists());
}

/// A tiny OpenID provider: discovery plus a userinfo endpoint that knows two tokens.
fn fake_provider() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let userinfo = format!("{base}/userinfo");
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut r = BufReader::new(s.try_clone().unwrap());
            let (mut first, mut auth, mut line) = (String::new(), String::new(), String::new());
            r.read_line(&mut first).unwrap();
            while r.read_line(&mut line).unwrap() > 2 {
                if line.to_ascii_lowercase().starts_with("authorization:") {
                    auth = line[14..].trim().to_string();
                }
                line.clear();
            }
            let (status, body) = if first.contains("/.well-known/openid-configuration") {
                (200, json!({"userinfo_endpoint": userinfo}))
            } else if first.contains("/userinfo") && auth == "Bearer at-bella" {
                (
                    200,
                    json!({"sub": "p1", "preferred_username": "Bella", "email": "bella@example.com"}),
                )
            } else if first.contains("/userinfo") && auth == "Bearer at-mallory" {
                (200, json!({"sub": "p2", "preferred_username": "mallory"}))
            } else {
                (401, json!({"error": "invalid_token"}))
            };
            let body = body.to_string();
            let _ = write!(
                s,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    base
}

fn oauth_env(issuer: String) -> Vec<(&'static str, String)> {
    vec![
        ("CAIRN_OAUTH_ISSUER", issuer),
        ("CAIRN_PUBLIC_URL", "https://cairn.example.com".into()),
        ("CAIRN_OAUTH_USERS", "bella".into()),
    ]
}

#[test]
fn oauth_discovery_and_tenant_from_userinfo() {
    let issuer = fake_provider();
    let h = start_with(false, &oauth_env(issuer.clone()));
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();

    let (status, head, _) = h.raw("POST", "/mcp", None, &ping);
    assert_eq!(status, 401);
    assert!(
        head.contains("resource_metadata=\"https://cairn.example.com/.well-known/oauth-protected-resource/mcp\""),
        "{head}"
    );
    let (status, _, body) = h.raw("GET", "/.well-known/oauth-protected-resource/mcp", None, "");
    assert_eq!(status, 200);
    let meta: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(meta["resource"], "https://cairn.example.com/mcp");
    assert_eq!(meta["authorization_servers"][0], issuer.as_str());

    assert_eq!(h.raw("POST", "/mcp", Some("at-bella"), &ping).0, 200);
    assert_eq!(h.raw("POST", "/mcp", Some("at-mallory"), &ping).0, 401); // not on the allowlist
    assert_eq!(h.raw("POST", "/mcp", Some("at-unknown"), &ping).0, 401);
    assert_eq!(h.raw("POST", "/mcp", Some(ALICE), &ping).0, 401); // no tokens file
    h.tool(
        "at-bella",
        "remember",
        json!({"entities": [{"id": "x", "type": "concept"}]}),
    );
    let tenants: Vec<_> = std::fs::read_dir(h.tmp.path().join("data/tenants"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(tenants, ["bella"]);
}

#[test]
fn oauth_and_static_tokens_together() {
    let h = start_with(true, &oauth_env(fake_provider()));
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    assert_eq!(h.post(Some(ALICE), &ping).0, 200);
    assert_eq!(h.post(Some("at-bella"), &ping).0, 200);
    assert_eq!(h.post(None, &ping).0, 401);
}

#[test]
fn metadata_404_without_oauth() {
    let h = start();
    assert_eq!(
        h.raw("GET", "/.well-known/oauth-protected-resource", None, "")
            .0,
        404
    );
}
