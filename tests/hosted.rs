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
    let tmp = tempfile::tempdir().unwrap();
    let tokens = tmp.path().join("tokens");
    std::fs::write(&tokens, format!("alice:{ALICE}\nbob:{BOB}\n")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_cairn"))
        .args(["serve", "--http", "127.0.0.1:0"])
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("CAIRN_TOKENS_FILE", &tokens)
        .env("CAIRN_DATA", tmp.path().join("data"))
        .env("CAIRN_EMBED", "hash")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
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
    fn post(&self, token: Option<&str>, body: &Value) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let body = body.to_string();
        let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let status = out[9..12].parse().unwrap();
        let body = out.split_once("\r\n\r\n").unwrap().1.to_string();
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
