//! Drives the real binary over stdio, the way an MCP client does.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Client {
    fn start(db: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_cairn"))
            .arg("serve")
            .env("CAIRN_DB", db)
            .env("CAIRN_EMBED", "hash")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Client {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn send(&mut self, msg: &Value) {
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        let resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(resp["id"], id);
        resp
    }

    fn call(&mut self, tool: &str, args: Value) -> (String, bool) {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args}));
        let res = &r["result"];
        (
            res["content"][0]["text"].as_str().unwrap().to_string(),
            res["isError"].as_bool().unwrap(),
        )
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn full_protocol_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let mut c = Client::start(&tmp.path().join("g.db"));

    let init = c.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}));
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "cairn");
    // Notifications get no response; the next request must still line up.
    c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let tools = c.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["recall", "remember", "supersede", "confirm", "forget"]
    );

    let (msg, err) = c.call("remember", json!({
        "entities": [{"id": "svc:auth", "name": "Auth service", "type": "service", "summary": "Session tokens"}],
        "observations": [{"entity": "svc:auth", "text": "Tokens are JWTs signed with EdDSA", "source": "src/auth.rs"}],
        "relations": [{"from": "svc:auth", "rel": "depends_on", "to": "db:users"}]
    }));
    assert!(!err, "{msg}");
    assert!(msg.contains("1 facts added"), "{msg}");

    let (out, err) = c.call("recall", json!({"query": "jwt signing"}));
    assert!(
        !err && out.contains("Tokens are JWTs signed with EdDSA (#1, src/auth.rs)"),
        "{out}"
    );

    let (out, err) = c.call(
        "supersede",
        json!({"fact_id": 1, "new_text": "Tokens are opaque and stored server-side"}),
    );
    assert!(!err && out.contains("superseded by #2"), "{out}");

    let (out, err) = c.call("recall", json!({}));
    assert!(
        err && out.contains("query"),
        "missing query and filter is a tool error, not a protocol error"
    );

    let res = c.request("resources/read", json!({"uri": "cairn://brief"}));
    let brief = res["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(
        brief.contains("opaque and stored server-side") && !brief.contains("EdDSA"),
        "{brief}"
    );

    let unknown = c.request("does/not/exist", json!({}));
    assert_eq!(unknown["error"]["code"], -32601);

    let old = c.request("initialize", json!({"protocolVersion": "1999-01-01"}));
    assert_eq!(
        old["result"]["protocolVersion"], "2025-11-25",
        "unknown version falls back to latest"
    );
}

fn run_hook(db: &std::path::Path, dir: &std::path::Path, brief: Option<&str>) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cairn"));
    cmd.args(["hook", "session-start"])
        .env("CAIRN_DB", db)
        .env("CLAUDE_PROJECT_DIR", dir)
        .env_remove("CAIRN_BRIEF")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if let Some(b) = brief {
        cmd.env("CAIRN_BRIEF", b);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hook_event_name":"SessionStart","source":"startup"}"#)
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn session_start_injects_nothing_unless_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("g.db");
    {
        let mut c = Client::start(&db);
        c.call("remember", json!({"observations": [{"entity": "convention:tests", "text": "Integration tests drive the real binary"}]}));
    }
    assert_eq!(
        run_hook(&db, tmp.path(), None),
        "",
        "default: no context injected"
    );
    assert_eq!(
        run_hook(&db, tmp.path(), Some("stale")),
        "",
        "stale mode: nothing stale, nothing injected"
    );

    let full = run_hook(&db, tmp.path(), Some("full"));
    let v: Value = serde_json::from_str(&full).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("Integration tests drive the real binary")
    );
}

#[test]
fn recall_tool_accepts_modes_and_filters() {
    let tmp = tempfile::tempdir().unwrap();
    let mut c = Client::start(&tmp.path().join("g.db"));
    c.request("initialize", json!({"protocolVersion": "2025-06-18"}));
    c.call("remember", json!({
        "entities": [{"id": "svc:auth", "type": "service"}, {"id": "db:users", "type": "database"}],
        "observations": [{"entity": "svc:auth", "text": "Uses RATE_LIMIT_MAX", "source": "src/auth/limits.rs"},
                         {"entity": "db:users", "text": "Postgres 16"}]
    }));
    let (out, err) = c.call(
        "recall",
        json!({"query": "rate_limit_max", "mode": "exact"}),
    );
    assert!(!err && out.contains("svc:auth"), "{out}");
    let (out, err) = c.call("recall", json!({"filter": {"type": ["database"]}}));
    assert!(
        !err && out.contains("db:users") && !out.contains("svc:auth"),
        "{out}"
    );
    let (out, err) = c.call("recall", json!({"query": "postgress", "mode": "keyword"}));
    assert!(!err && out.contains("postgress → postgres"), "{out}");
    let (out, err) = c.call("recall", json!({"query": "x", "mode": "fuzzy"}));
    assert!(err && out.contains("mode"), "{out}");
    let (out, err) = c.call("recall", json!({"filter": {"since": "someday"}}));
    assert!(err && out.contains("since"), "{out}");
    let (out, err) = c.call("recall", json!({}));
    assert!(err && out.contains("query"), "{out}");
}
