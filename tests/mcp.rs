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
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cairn"));
        cmd.env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
            .env("XDG_DATA_HOME", db.parent().unwrap())
            .env("CAIRN_DAEMON", "0");
        cmd.env("CAIRN_DB", db);
        Self::spawn(cmd)
    }

    /// Spawn `cairn serve` from a prepared command (env, cwd), embeddings on `hash`.
    fn spawn(mut cmd: Command) -> Self {
        let mut child = cmd
            .arg("serve")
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

    /// Spawn a prepared command as-is (it must run `cairn serve` itself).
    fn spawn_raw(mut cmd: Command) -> Self {
        let mut child = cmd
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

    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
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
        ["recall", "remember", "supersede", "forget", "history"]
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
        !err && out.contains("Tokens are JWTs signed with EdDSA (#1, ")
            && out.contains(", src/auth.rs)"),
        "{out}"
    );

    let (out, err) = c.call(
        "supersede",
        json!({"fact_id": 1, "new_text": "Tokens are opaque and stored server-side"}),
    );
    assert!(!err && out.contains("superseded by #2"), "{out}");

    // Several at once: each applied, a bad one reported without stopping the rest.
    c.call(
        "remember",
        json!({"observations": [
            {"entity": "svc:auth", "text": "Status: rollout pending"},
            {"entity": "svc:auth", "text": "Next: canary in staging"}
        ]}),
    );
    let (out, err) = c.call(
        "supersede",
        json!({"items": [
            {"fact_id": 3, "new_text": "Status: rolled out"},
            {"fact_id": 4},
            {"fact_id": 99}
        ]}),
    );
    assert!(
        !err && out.contains("#3 on `svc:auth` superseded by #5")
            && out.contains("#4 on `svc:auth` retired")
            && out.contains("Error: no current fact #99"),
        "{out}"
    );
    let (out, err) = c.call("supersede", json!({"items": [{"fact_id": 99}]}));
    assert!(
        err && out.contains("#99"),
        "all failing is a tool error: {out}"
    );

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
    cmd.env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("XDG_DATA_HOME", db.parent().unwrap())
        .env("CAIRN_DAEMON", "0");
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

/// A command for `cairn serve` with no location hints, started from `cwd`.
fn bare_command(cwd: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cairn"));
    cmd.env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("CAIRN_DAEMON", "0");
    cmd.current_dir(cwd)
        .env_remove("CAIRN_DB")
        .env_remove("CAIRN_PROJECT_DIR")
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("CAIRN_HOST")
        .env("XDG_DATA_HOME", cwd.parent().unwrap_or(cwd));
    cmd
}

fn fake_plugin_dir(base: &std::path::Path) -> std::path::PathBuf {
    let d = base.join(".codex/plugins/cache/cairn/cairn/local");
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn project_comes_from_client_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("my project");
    std::fs::create_dir_all(&project).unwrap();
    let plugin = fake_plugin_dir(tmp.path());
    let mut c = Client::spawn(bare_command(&plugin));

    c.request(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {"roots": {"listChanged": true}}}),
    );
    c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    // The server asks for the workspace...
    let req = c.read();
    assert_eq!(req["method"], "roots/list", "{req}");
    // ...and we answer with a percent-encoded file URI.
    let uri = format!("file://{}", project.display()).replace(' ', "%20");
    c.send(&json!({"jsonrpc": "2.0", "id": req["id"], "result": {"roots": [{"uri": uri, "name": "my project"}]}}));

    let (out, err) = c.call(
        "remember",
        json!({"observations": [{"entity": "note:x", "text": "stored in the project"}]}),
    );
    assert!(!err, "{out}");
    assert!(
        project.join(".cairn/graph.db").exists(),
        "graph lives in the reported project"
    );
    assert!(
        !plugin.join(".cairn").exists(),
        "nothing written inside the plugin"
    );
}

#[test]
fn no_roots_request_without_client_support_or_when_location_is_pinned() {
    let tmp = tempfile::tempdir().unwrap();
    let mut c = Client::start(&tmp.path().join("g.db"));
    c.request(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {"roots": {}}}),
    );
    c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    // CAIRN_DB pins the location: the next line must be the ping response, not a roots request.
    let pong = c.request("ping", json!({}));
    assert!(pong["result"].is_object(), "{pong}");
}

/// Start `cairn serve` the way Codex does: from inside the plugin directory, as the
/// child of a host process whose working directory is `host_cwd`.
fn hosted_command(host_cwd: &std::path::Path, plugin: &std::path::Path) -> Command {
    // The outer shell stays alive as the parent (cwd = host_cwd); the subshell moves into
    // the plugin and execs the server, like Codex's `cwd: "./"` launch.
    let mut sh = Command::new("sh");
    sh.current_dir(host_cwd)
        .arg("-c")
        .arg(r#"(cd "$CAIRN_PLUGIN_DIR" && exec "$CAIRN_EXE" serve) ; :"#)
        .env_remove("CAIRN_DB")
        .env_remove("CAIRN_PROJECT_DIR")
        .env_remove("CLAUDE_PROJECT_DIR")
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("CAIRN_DAEMON", "0")
        .env_remove("XDG_DATA_HOME")
        .env("CAIRN_PLUGIN_DIR", plugin)
        .env("CAIRN_EXE", env!("CARGO_BIN_EXE_cairn"))
        .env("CAIRN_HOST", "codex")
        .env("XDG_DATA_HOME", host_cwd.parent().unwrap_or(host_cwd));
    sh
}

#[test]
fn codex_launch_finds_project_from_host_process() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let plugin = fake_plugin_dir(tmp.path());
    let mut c = Client::spawn_raw(hosted_command(&project, &plugin));
    c.request(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {"elicitation": {}}}),
    );
    c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let (out, err) = c.call(
        "remember",
        json!({"observations": [{"entity": "note:x", "text": "found via the host process"}]}),
    );
    assert!(!err, "{out}");
    assert!(
        project.join(".cairn/graph.db").exists(),
        "graph lives in the host's project"
    );
    assert!(!plugin.join(".cairn").exists());
}

#[test]
fn never_stores_memory_inside_a_plugin_install() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let plugin = fake_plugin_dir(tmp.path());
    // Host and server both inside the plugin: no signal anywhere.
    let mut cmd = hosted_command(&plugin, &plugin);
    cmd.env("HOME", &home).env_remove("XDG_DATA_HOME");
    let mut c = Client::spawn_raw(cmd);
    c.request("initialize", json!({"protocolVersion": "2025-06-18"}));
    let (out, err) = c.call(
        "remember",
        json!({"observations": [{"entity": "note:x", "text": "nowhere else to go"}]}),
    );
    assert!(!err, "{out}");
    assert!(
        home.join(".local/share/cairn/global.db").exists(),
        "falls back to the global graph"
    );
    assert!(!plugin.join(".cairn").exists());
}

#[test]
fn survives_a_closed_stderr() {
    // Hosts may close the server's stderr. Logging must not take the server down
    // (println!/eprintln! panic on a broken pipe).
    let tmp = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_cairn"))
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("XDG_DATA_HOME", tmp.path())
        .env("CAIRN_DAEMON", "0")
        .arg("serve")
        .env("CAIRN_DB", tmp.path().join("g.db"))
        .env("CAIRN_EMBED", "local")
        .env("CAIRN_EMBED_MODEL", tmp.path().join("no-such-model")) // fails, and logs it
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stderr.take()); // close the read end: every stderr write now fails
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let mut c = Client {
        child,
        stdin,
        stdout,
        next_id: 1,
    };
    c.request("initialize", json!({"protocolVersion": "2025-06-18"}));
    c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})); // opens the store, logs
    let (out, err) = c.call(
        "remember",
        json!({"observations": [{"entity": "note:x", "text": "still here"}]}),
    );
    assert!(!err, "{out}");
    // Wait until the failing model load has been reported: by then it has written to the
    // closed stderr, which is exactly what used to kill the process.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let (out, _) = c.call("recall", json!({"query": "still here", "mode": "semantic"}));
        assert!(
            out.contains("still here"),
            "falls back to keyword search: {out}"
        );
        if out.contains("unavailable") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "model failure never reported: {out}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn sessions_share_one_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let start = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cairn"));
        cmd.env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
            .env("XDG_DATA_HOME", tmp.path())
            .env_remove("CAIRN_DAEMON")
            .env("CAIRN_MENUBAR", "0")
            .env("CAIRN_DB", tmp.path().join("g.db"));
        Client::spawn(cmd)
    };
    let (mut a, mut b) = (start(), start());
    let (msg, err) = a.call(
        "remember",
        json!({"observations": [{"entity": "svc:auth", "text": "Tokens are JWTs"}]}),
    );
    assert!(!err, "{msg}");
    let (out, err) = b.call("recall", json!({"query": "jwt"}));
    assert!(!err && out.contains("Tokens are JWTs"), "{out}");
    let socks: Vec<_> = std::fs::read_dir(tmp.path().join("cairn"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".sock"))
        .collect();
    assert_eq!(socks.len(), 1, "both sessions use one daemon");
    // The status file the menu bar reads: two sessions, one graph, one fact added today.
    let status = socks[0].path().with_extension("json");
    let mut st = Value::Null;
    for _ in 0..80 {
        st = std::fs::read_to_string(&status)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        if st["graphs"][0]["facts_today"] == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(st["sessions"], 2, "{st}");
    assert_eq!(st["graphs"][0]["name"], "g", "{st}");
    assert!(st["graphs"][0]["bytes"].as_u64().unwrap() > 0, "{st}");
}

#[test]
fn session_survives_daemon_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cairn"));
    cmd.env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("XDG_DATA_HOME", tmp.path())
        .env_remove("CAIRN_DAEMON")
        .env("CAIRN_MENUBAR", "0")
        .env("CAIRN_DB", tmp.path().join("g.db"));
    let mut c = Client::spawn(cmd);
    let init = c.request(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}),
    );
    assert!(init["result"].is_object(), "{init}");
    c.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let (msg, err) = c.call(
        "remember",
        json!({"observations": [{"entity": "svc:auth", "text": "Tokens are JWTs"}]}),
    );
    assert!(!err, "{msg}");
    // Kill the daemon, as a rebuild or a moved socket does.
    let status = std::fs::read_dir(tmp.path().join("cairn"))
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().ends_with(".sock"))
        .unwrap()
        .path()
        .with_extension("json");
    let mut pid = None;
    for _ in 0..80 {
        pid = std::fs::read_to_string(&status)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["pid"].as_u64());
        if pid.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let pid = pid.expect("daemon status file");
    assert!(
        Command::new("kill")
            .arg(pid.to_string())
            .status()
            .unwrap()
            .success()
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    let (out, err) = c.call("recall", json!({"query": "jwt"}));
    assert!(!err && out.contains("Tokens are JWTs"), "{out}");
}

#[cfg(unix)]
#[test]
fn refuses_in_process_fallback_while_an_older_daemon_is_active() {
    use std::os::unix::net::UnixListener;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("cairn");
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("daemon-old.sock");
    let _listener = UnixListener::bind(&old).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_cairn"))
        .arg("serve")
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("XDG_DATA_HOME", tmp.path())
        .env("CAIRN_MENUBAR", "0")
        .env("CAIRN_EMBED", "hash")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("older cairn daemon"), "{stderr}");
    assert!(stderr.contains("close sessions"), "{stderr}");
}
