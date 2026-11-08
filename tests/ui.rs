//! `cairn ui` over real HTTP: pages, JSON API, and the localhost protections.

use cairn::store::Store;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};

struct Ui {
    child: Child,
    port: u16,
    _tmp: tempfile::TempDir,
}

impl Ui {
    /// Write the way an agent does: the MCP tool code on the same database file.
    /// The UI itself can't edit the graph.
    fn agent(&self, tool: &str, args: Value) -> Result<String, String> {
        let db = self._tmp.path().join("g.db");
        let mut store = Store::new(
            cairn::db::open(&db).unwrap(),
            self._tmp.path().to_path_buf(),
        );
        cairn::mcp::call_tool(&mut store, tool, &args)
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn start() -> Ui {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_cairn"))
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .args(["ui", "--port", "0"])
        .env("CAIRN_DB", tmp.path().join("g.db"))
        .env("CAIRN_FOCUS_EVERY", "off")
        .env("CAIRN_JOB_CMD", "sleep 30")
        .env("CAIRN_PROJECT_DIR", tmp.path())
        .env("CAIRN_EMBED", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port: u16 = line
        .trim()
        .rsplit(':')
        .next()
        .unwrap()
        .trim_end_matches('/')
        .parse()
        .unwrap();
    Ui {
        child,
        port,
        _tmp: tmp,
    }
}

struct Resp {
    status: u16,
    head: String,
    body: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
}

fn http(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    Resp {
        status,
        head: head.to_string(),
        body: body.to_string(),
    }
}

fn token(port: u16) -> String {
    let page = http(port, "GET", "/", &[], "").body;
    let start = page
        .find("name=\"cairn-token\" content=\"")
        .unwrap_or_else(|| panic!("no token in page: {page:?}"))
        + 28;
    page[start..start + 32].to_string()
}

#[test]
fn serves_page_and_assets_with_strict_headers() {
    let ui = start();
    let r = http(ui.port, "GET", "/", &[], "");
    assert_eq!(r.status, 200);
    assert!(r.body.contains("<div id=\"root\">"));
    assert!(!r.body.contains("{{TOKEN}}"), "token substituted");
    assert!(
        r.head
            .contains("Content-Security-Policy: default-src 'none'; script-src 'self'")
    );
    assert!(r.head.contains("X-Content-Type-Options: nosniff"));
    // The page loads exactly one bundle (the built React app).
    assert!(r.body.contains("src=\"/app.js\""));
    assert_eq!(http(ui.port, "GET", "/app.js", &[], "").status, 200);
    assert_eq!(http(ui.port, "GET", "/app.css", &[], "").status, 200);
    assert_eq!(http(ui.port, "GET", "/nope", &[], "").status, 404);
    assert_ne!(token(ui.port), token(ui.port).replace(|_: char| true, "0"));
}

#[test]
fn refuses_foreign_hosts_and_unauthenticated_writes() {
    let ui = start();
    let tok = token(ui.port);
    let body = json!({"job": 1}).to_string();
    let p = ui.port;

    // DNS rebinding: the request reaches us, but for another name.
    assert_eq!(
        http(
            p,
            "GET",
            "/api/graph",
            &[("Host", &format!("evil.example:{p}"))],
            ""
        )
        .status,
        403
    );
    // Writes need the token...
    assert_eq!(
        http(
            p,
            "POST",
            "/api/action/cancel",
            &[("Content-Type", "application/json")],
            &body
        )
        .status,
        403
    );
    assert_eq!(
        http(
            p,
            "POST",
            "/api/action/cancel",
            &[
                ("Content-Type", "application/json"),
                ("X-Cairn-Token", "0123")
            ],
            &body
        )
        .status,
        403
    );
    // ...a JSON body (a plain form post can't send one without a preflight)...
    assert_eq!(
        http(
            p,
            "POST",
            "/api/action/cancel",
            &[("Content-Type", "text/plain"), ("X-Cairn-Token", &tok)],
            &body
        )
        .status,
        415
    );
    // ...and no foreign Origin.
    assert_eq!(
        http(
            p,
            "POST",
            "/api/action/cancel",
            &[
                ("Content-Type", "application/json"),
                ("X-Cairn-Token", &tok),
                ("Origin", "https://evil.example")
            ],
            &body
        )
        .status,
        403
    );
    // GET can't write.
    assert_eq!(http(p, "GET", "/api/action/cancel", &[], "").status, 405);
    // The UI can't edit the graph at all.
    assert_eq!(
        http(
            p,
            "POST",
            "/api/tool/remember",
            &[
                ("Content-Type", "application/json"),
                ("X-Cairn-Token", &tok)
            ],
            &json!({"entities": [{"id": "svc:x"}]}).to_string()
        )
        .status,
        405
    );
    assert_eq!(http(p, "GET", "/api/stats", &[], "").json()["entities"], 0);

    // With all of it, the write reaches the action (no such job here).
    let ok = http(
        p,
        "POST",
        "/api/action/cancel",
        &[
            ("Content-Type", "application/json"),
            ("X-Cairn-Token", &tok),
            ("Origin", &format!("http://127.0.0.1:{p}")),
        ],
        &body,
    );
    assert_eq!(ok.status, 422, "{}", ok.body);
    assert!(ok.body.contains("isn't queued or running"), "{}", ok.body);
}

#[test]
fn api_round_trip() {
    let ui = start();
    let p = ui.port;
    let v0 = http(p, "GET", "/api/version", &[], "").json()["version"].clone();

    ui.agent(
        "remember",
        json!({
            "entities": [{"id": "svc:auth", "name": "Auth service", "type": "service", "summary": "Tokens"}],
            "observations": [{"entity": "svc:auth", "text": "Refresh tokens rotate on every use", "source": "src/auth.rs"}],
            "relations": [{"from": "svc:auth", "rel": "depends_on", "to": "db:users"}]
        }),
    ).unwrap();
    assert_ne!(
        http(p, "GET", "/api/version", &[], "").json()["version"],
        v0,
        "version moves on writes"
    );

    let g = http(p, "GET", "/api/graph", &[], "").json();
    assert_eq!(g["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(
        g["edges"][0],
        json!({"src": "svc:auth", "rel": "depends_on", "dst": "db:users", "stale": false})
    );

    let n = http(p, "GET", "/api/node?id=auth%20service", &[], "").json();
    assert_eq!(n["id"], "svc:auth");
    assert_eq!(n["fact_list"][0]["source"], "src/auth.rs");
    assert_eq!(n["outgoing"][0]["id"], "db:users");

    let s = http(
        p,
        "GET",
        "/api/search?q=rotate+tokens&mode=keyword",
        &[],
        "",
    )
    .json();
    assert_eq!(s["results"][0]["id"], "svc:auth");
    assert_eq!(
        s["results"][0]["via"],
        json!(["keyword"]),
        "results say how they were found"
    );
    assert_eq!(s["results"][0]["matched"][0]["via"], json!(["keyword"]));
    assert_eq!(
        s["results"][0]["matched"][0]["text"],
        "Refresh tokens rotate on every use"
    );

    // db:users was auto-created by the relation, with the default type.
    let filtered = http(p, "GET", "/api/graph?type=service", &[], "").json();
    assert_eq!(filtered["nodes"].as_array().unwrap().len(), 1);

    // An agent's forget shows up in the UI.
    ui.agent("forget", json!({"entity": "svc:auth"})).unwrap();
    assert_eq!(http(p, "GET", "/api/node?id=svc:auth", &[], "").status, 422);
}

#[test]
fn narrows_the_map_to_a_project() {
    let ui = start();
    let p = ui.port;
    let body = json!({
        "entities": [
            {"id": "project:a", "name": "Alpha", "type": "project"},
            {"id": "project:b", "name": "Beta", "type": "project"}
        ],
        "relations": [
            {"from": "svc:a1", "rel": "part_of", "to": "project:a"},
            // two hops away: not part of A's view
            {"from": "mod:a2", "rel": "part_of", "to": "svc:a1"},
            {"from": "svc:a1", "rel": "calls", "to": "mod:a2"},
            {"from": "svc:b1", "rel": "part_of", "to": "project:b"},
            // a person on both projects belongs to both...
            {"from": "person:ina", "rel": "works_on", "to": "project:a"},
            {"from": "person:ina", "rel": "works_on", "to": "project:b"},
            // ...but what Ina links to stays out of A
            {"from": "person:ina", "rel": "owns", "to": "svc:b1"},
            {"from": "concept:lonely", "rel": "relates_to", "to": "concept:other"}
        ]
    });
    ui.agent("remember", body).unwrap();

    let list = http(p, "GET", "/api/projects", &[], "").json();
    assert_eq!(list["projects"][0]["name"], "Alpha");
    assert_eq!(list["projects"][0]["entities"], 3, "{list}");
    assert_eq!(list["projects"][1]["entities"], 3, "{list}");
    assert_eq!(list["unassigned"], 3);

    let ids = |project: &str| -> Vec<String> {
        let g = http(p, "GET", &format!("/api/graph?project={project}"), &[], "").json();
        let mut v: Vec<String> = g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect();
        v.sort();
        assert_eq!(g["total"], v.len(), "{g}");
        v
    };
    assert_eq!(ids("project:a"), ["person:ina", "project:a", "svc:a1"]);
    assert_eq!(ids("project:b"), ["person:ina", "project:b", "svc:b1"]);
    assert_eq!(ids("-"), ["concept:lonely", "concept:other", "mod:a2"]);
    // Search results and selections outside the project stay off its map.
    let g = http(
        p,
        "GET",
        "/api/graph?project=project:a&include=svc:b1,mod:a2,svc:a1",
        &[],
        "",
    )
    .json();
    let mut shown: Vec<&str> = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    shown.sort();
    assert_eq!(shown, ["person:ina", "project:a", "svc:a1"]);
    // Relations among what's shown are kept: Ina works on A.
    let edges = g["edges"].as_array().unwrap();
    assert!(
        edges
            .iter()
            .any(|e| e["src"] == "person:ina" && e["dst"] == "project:a")
    );
    assert!(edges.iter().all(|e| e["dst"] != "svc:b1"));
    assert_eq!(
        http(p, "GET", "/api/graph?project=project:nope", &[], "").status,
        422
    );

    let ov = http(p, "GET", "/api/overview?project=project:b", &[], "").json();
    let recent: Vec<&str> = ov["recent"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert!(
        recent
            .iter()
            .all(|id| ["person:ina", "project:b", "svc:b1"].contains(id)),
        "{recent:?}"
    );
}

#[test]
fn timeline_lists_work_lanes_and_blockers_from_other_projects() {
    let ui = start();
    let p = ui.port;
    let body = json!({
        "entities": [
            {"id": "project:a", "name": "Alpha", "type": "project"},
            {"id": "task:a", "name": "Ship A", "type": "task"},
            {"id": "issue:a-1", "name": "A-1: first", "type": "issue", "summary": "Done · first",
             "aliases": ["https://tracker.example/A-1"]},
            {"id": "issue:a-2", "name": "A-2: second", "type": "issue", "summary": "In Progress"},
            {"id": "pr:sas-9", "name": "other team's PR", "type": "pr"},
            {"id": "issue:z-1", "name": "Z-1: unrelated", "type": "issue", "summary": "Todo"}
        ],
        "relations": [
            {"from": "task:a", "rel": "part_of", "to": "project:a"},
            {"from": "issue:a-1", "rel": "part_of", "to": "task:a"},
            {"from": "issue:a-2", "rel": "part_of", "to": "task:a"},
            {"from": "issue:a-1", "rel": "blocks", "to": "issue:a-2"},
            // a blocker from outside the project is still on the timeline
            {"from": "issue:a-2", "rel": "depends_on", "to": "pr:sas-9"}
        ]
    });
    ui.agent("remember", body).unwrap();

    let v = http(p, "GET", "/api/timeline?project=project:a", &[], "").json();
    let ids: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["issue:a-1", "issue:a-2", "pr:sas-9", "task:a"], "{v}");
    let item = |id: &str| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(item("issue:a-1")["state"], "Done");
    assert_eq!(item("issue:a-1")["url"], "https://tracker.example/a-1");
    assert_eq!(item("issue:a-2")["lane"], "task:a");
    assert_eq!(item("task:a")["lane"], "task:a");
    assert_eq!(item("pr:sas-9")["lane"], "~sas");
    let deps = v["deps"].as_array().unwrap();
    assert!(
        deps.contains(&json!({"src": "issue:a-1", "dst": "issue:a-2"})),
        "{v}"
    );
    assert!(
        deps.contains(&json!({"src": "pr:sas-9", "dst": "issue:a-2"})),
        "{v}"
    );
    assert_eq!(
        http(p, "GET", "/api/timeline?project=project:nope", &[], "").status,
        422
    );
    // Without a project: all work.
    let all = http(p, "GET", "/api/timeline", &[], "").json();
    assert_eq!(all["items"].as_array().unwrap().len(), 5, "{all}");
}

#[test]
fn my_view_is_me_my_team_and_what_it_works_on() {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_cairn"))
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .args(["ui", "--port", "0"])
        .env("CAIRN_DB", tmp.path().join("g.db"))
        .env("CAIRN_PROJECT_DIR", tmp.path())
        .env("CAIRN_EMBED", "off")
        .env("CAIRN_ME", "Ada Lovelace")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let p: u16 = line
        .trim()
        .rsplit(':')
        .next()
        .unwrap()
        .trim_end_matches('/')
        .parse()
        .unwrap();
    let ui = Ui {
        child,
        port: p,
        _tmp: tmp,
    };
    let body = json!({
        "entities": [
            {"id": "person:ada-lovelace", "name": "Ada Lovelace", "type": "person"},
            {"id": "team:core", "name": "Core", "type": "team"},
            {"id": "project:mig", "name": "Migration", "type": "project"},
            {"id": "project:other", "name": "Other", "type": "project"}
        ],
        "relations": [
            {"from": "person:ada-lovelace", "rel": "member_of", "to": "team:core"},
            {"from": "team:core", "rel": "owns", "to": "svc:api"},
            {"from": "team:core", "rel": "works_on", "to": "project:mig"},
            {"from": "issue:m-1", "rel": "part_of", "to": "project:mig"},
            // two hops from the team: out
            {"from": "svc:api", "rel": "calls", "to": "svc:far"},
            {"from": "svc:b", "rel": "part_of", "to": "project:other"}
        ]
    });
    ui.agent("remember", body).unwrap();

    let list = http(p, "GET", "/api/projects", &[], "").json();
    assert_eq!(list["me"]["id"], "person:ada-lovelace", "{list}");
    assert_eq!(list["me"]["teams"][0]["name"], "Core");
    let g = http(
        p,
        "GET",
        &format!("/api/graph?project={}", list["mine"].as_str().unwrap()),
        &[],
        "",
    )
    .json();
    let mut ids: Vec<&str> = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        [
            "issue:m-1",
            "person:ada-lovelace",
            "project:mig",
            "svc:api",
            "team:core"
        ]
    );
    assert_eq!(list["me"]["entities"], 5);
}

#[test]
fn focuses_boil_down_to_status_next_blockers_and_work() {
    let ui = start();
    let p = ui.port;
    let tok = token(p);
    let body = json!({
        "entities": [
            {"id": "focus:mem", "name": "Memory use", "type": "focus"},
            {"id": "pr:x-1", "name": "x#1 raise limit", "type": "pr"}
        ],
        "observations": [
            {"entity": "focus:mem", "text": "Status: limit raised, janitor drafted"},
            {"entity": "focus:mem", "text": "Next: roll the pods"},
            {"entity": "focus:mem", "text": "Blocked: ceremony (Secrets team)"},
            {"entity": "focus:mem", "text": "a plain finding"}
        ],
        "relations": [{"from": "pr:x-1", "rel": "part_of", "to": "focus:mem"}]
    });
    let hdr = [
        ("Content-Type", "application/json"),
        ("X-Cairn-Token", tok.as_str()),
    ];
    ui.agent("remember", body).unwrap();

    let v = http(p, "GET", "/api/focuses", &[], "").json();
    let f = &v["focuses"][0];
    assert_eq!(f["name"], "Memory use");
    assert_eq!(f["status"]["text"], "limit raised, janitor drafted");
    assert_eq!(f["next"]["text"], "roll the pods");
    assert_eq!(f["blocked"][0]["text"], "ceremony (Secrets team)");
    assert_eq!(f["notes"][0]["text"], "a plain finding");
    assert_eq!(f["work"][0]["id"], "pr:x-1");
    assert!(v["job"].is_null());

    // A manual refresh queues one agent job, and only one at a time.
    let r = http(p, "POST", "/api/action/refresh_focuses", &hdr, "{}");
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        http(p, "POST", "/api/action/refresh_focuses", &hdr, "{}").status,
        422
    );
    assert_eq!(
        http(p, "GET", "/api/focuses", &[], "").json()["job"]["kind"],
        "focus_refresh"
    );
}

#[test]
fn latent_space_places_every_embedding_in_2d() {
    let ui = start();
    let p = ui.port;
    assert_eq!(
        http(p, "GET", "/api/latent", &[], "").json()["points"],
        json!([]),
        "nothing embedded yet"
    );
    // An agent with an embedder writes and indexes three entities.
    let db = ui._tmp.path().join("g.db");
    let mut s = Store::new(cairn::db::open(&db).unwrap(), ui._tmp.path().to_path_buf())
        .with_embedder(cairn::embed::EmbedHandle::ready(std::sync::Arc::new(
            cairn::embed::Hash::new(64),
        )));
    cairn::mcp::call_tool(
        &mut s,
        "remember",
        &json!({"entities": [
            {"id": "svc:auth", "name": "Auth service", "type": "service"},
            {"id": "svc:authz", "name": "Auth policy service", "type": "service"},
            {"id": "team:core", "name": "Core team", "type": "team"}
        ]}),
    )
    .unwrap();
    s.embed_pending().unwrap();

    cairn::mcp::call_tool(
        &mut s,
        "remember",
        &json!({"observations": [{"entity": "svc:auth", "text": "Issues login tokens"}]}),
    )
    .unwrap();
    s.embed_pending().unwrap();

    let v = http(p, "GET", "/api/latent", &[], "").json();
    let pts = v["points"].as_array().unwrap();
    assert_eq!(pts.len(), 4, "three entities and one fact: {v}");
    let fact = pts
        .iter()
        .find(|p| p["kind"] == "fact")
        .expect("the fact is placed");
    assert_eq!(
        (fact["id"].as_str(), fact["name"].as_str()),
        (Some("svc:auth"), Some("Issues login tokens"))
    );
    assert_eq!(v["model"], "hash:64");
    for pt in pts {
        let (x, y) = (pt["x"].as_f64().unwrap(), pt["y"].as_f64().unwrap());
        assert!(x.abs() <= 1.0001 && y.abs() <= 1.0001, "{pt}");
    }
    assert!(v["explained"][0].as_f64().unwrap() > 0.0, "{v}");
}

#[test]
fn usage_reports_daily_activity_and_types() {
    let ui = start();
    ui.agent(
        "remember",
        json!({
            "entities": [{"id": "svc:a", "name": "A", "type": "service"}, {"id": "svc:b", "name": "B", "type": "service"},
                         {"id": "team:t", "name": "T", "type": "team"}],
            "observations": [{"entity": "svc:a", "text": "Old fact"}, {"entity": "svc:b", "text": "Other fact"}]
        }),
    )
    .unwrap();
    let n = http(ui.port, "GET", "/api/node?id=svc%3Aa", &[], "").json();
    let id = n["fact_list"][0]["id"].as_i64().unwrap();
    ui.agent("supersede", json!({"fact_id": id, "new_text": "New fact"}))
        .unwrap();
    let g = http(ui.port, "GET", "/api/usage", &[], "").json()["graph"].clone();
    let day = &g["per_day"][0];
    assert_eq!(
        (
            day["facts"].as_i64(),
            day["replaced"].as_i64(),
            day["entities"].as_i64()
        ),
        (Some(3), Some(1), Some(3))
    );
    assert_eq!(g["types"][0], json!({"type": "service", "count": 2}));
}

#[test]
fn activity_lists_every_change_newest_first_in_pages() {
    let ui = start();
    let p = ui.port;
    ui.agent(
        "remember",
        json!({
            "entities": [{"id": "svc:auth", "name": "Auth service", "type": "service"}],
            "observations": [{"entity": "svc:auth", "text": "Tokens last 1h"}],
            "relations": [{"from": "svc:auth", "rel": "depends_on", "to": "db:users"}]
        }),
    )
    .unwrap();
    let fact =
        http(p, "GET", "/api/node?id=svc:auth", &[], "").json()["fact_list"][0]["id"].clone();
    ui.agent(
        "supersede",
        json!({"fact_id": fact, "new_text": "Tokens last 15 min"}),
    )
    .unwrap();

    let all = http(p, "GET", "/api/activity", &[], "").json();
    let ev = all["events"].as_array().unwrap();
    let kinds: Vec<&str> = ev.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    for k in ["entity", "fact", "link"] {
        assert!(kinds.contains(&k), "{k} missing: {all}");
    }
    assert!(
        ev.windows(2)
            .all(|w| w[0]["ts"].as_i64() >= w[1]["ts"].as_i64()),
        "newest first"
    );
    let upd = ev
        .iter()
        .find(|e| e["replaces"] == "Tokens last 1h")
        .expect("the update names the old text");
    assert_eq!(upd["text"], "Tokens last 15 min");
    let link = ev.iter().find(|e| e["kind"] == "link").unwrap();
    assert_eq!(
        (link["rel"].as_str(), link["other"]["id"].as_str()),
        (Some("depends_on"), Some("db:users"))
    );

    // Paging with `before` walks the same events without gaps or repeats.
    let mut seen = Vec::new();
    let mut before = String::new();
    loop {
        let page = http(p, "GET", &format!("/api/activity?limit=2{before}"), &[], "").json();
        seen.extend(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["key"].clone()),
        );
        match page["next"].as_str() {
            Some(n) => before = format!("&before={n}"),
            None => break,
        }
    }
    let keys: Vec<Value> = ev.iter().map(|e| e["key"].clone()).collect();
    assert_eq!(seen, keys);
}

#[test]
fn prs_lists_state_by_repo_and_number() {
    let ui = start();
    ui.agent(
        "remember",
        json!({"entities": [{"id": "pr:dashboard-123", "type": "pr"}],
               "observations": [{"entity": "pr:dashboard-123", "text": "Merged on Monday."}]}),
    )
    .unwrap();
    let r = http(ui.port, "GET", "/api/prs", &[], "");
    let v: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(v["dashboard#123"], "merged", "{}", r.body);
}
