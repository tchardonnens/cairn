//! Backups: change detection, snapshots, retention folder, restore, JSONL history in git.

use cairn::backup::{self, Outcome, Settings};
use cairn::store::{RecallOpts, Store};
use serde_json::json;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;

fn remember(s: &mut Store, v: serde_json::Value) {
    s.remember(&serde_json::from_value(v).unwrap()).unwrap();
}

fn settings(dir: &Path, every: i64, git: Option<&Path>) -> Settings {
    Settings {
        dir: dir.join("backups"),
        every,
        git: git.map(Path::to_path_buf),
    }
}

fn nodes(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn write_counter_moves_on_changes_only() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Store::new(
        cairn::db::open(&tmp.path().join("g.db")).unwrap(),
        tmp.path().into(),
    );
    let a = backup::write_seq(&s.conn);
    remember(
        &mut s,
        json!({"observations": [{"entity": "svc:auth", "text": "Tokens last 15 minutes"}]}),
    );
    let b = backup::write_seq(&s.conn);
    assert!(b > a);
    // Reading (which bumps access counts) is not a change.
    s.recall("auth tokens", RecallOpts::default()).unwrap();
    assert_eq!(backup::write_seq(&s.conn), b);
    // Re-saving a known fact re-confirms it; superseding is a change.
    let id: i64 = s
        .conn
        .query_row("SELECT id FROM observations", [], |r| r.get(0))
        .unwrap();
    s.supersede_observation(id, Some("Tokens last 10 minutes"), None)
        .unwrap();
    assert!(backup::write_seq(&s.conn) > b);
}

#[test]
fn snapshots_only_when_due_and_changed_and_restores() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("g.db");
    let root = tmp.path();
    let mut s = Store::new(cairn::db::open(&db).unwrap(), root.into());
    remember(
        &mut s,
        json!({"entities": [{"id": "svc:auth", "name": "Auth", "type": "service"}]}),
    );
    let set = settings(tmp.path(), 0, None);

    let first = match backup::run(&s.conn, &db, root, &set, false).unwrap() {
        Outcome::Saved(p) => p,
        other => panic!("{other:?}"),
    };
    assert_eq!(nodes(&first), 1, "a usable SQLite file with the graph");
    assert_eq!(
        backup::run(&s.conn, &db, root, &set, false).unwrap(),
        Outcome::Unchanged
    );
    // Not due yet with a 1 hour interval, even after a change.
    remember(
        &mut s,
        json!({"entities": [{"id": "svc:billing", "name": "Billing", "type": "service"}]}),
    );
    assert_eq!(
        backup::run(&s.conn, &db, root, &settings(tmp.path(), 3600, None), false).unwrap(),
        Outcome::NotDue
    );
    std::thread::sleep(std::time::Duration::from_millis(1100)); // distinct file name
    let second = match backup::run(&s.conn, &db, root, &set, false).unwrap() {
        Outcome::Saved(p) => p,
        other => panic!("{other:?}"),
    };
    assert_eq!(nodes(&second), 2);
    let dir = backup::folder(&set, &db, root);
    let listed: Vec<_> = backup::list(&dir).into_iter().map(|(p, _, _)| p).collect();
    assert_eq!(listed, [second.clone(), first.clone()], "newest first");

    // Restore the first snapshot into the live graph.
    s.forget_entity("svc:auth").unwrap();
    let before = backup::restore(&mut s.conn, &db, root, &set, &first).unwrap();
    assert_eq!(
        nodes(&before),
        1,
        "the pre-restore graph (billing only) was saved"
    );
    let ids: Vec<String> = s
        .conn
        .prepare("SELECT id FROM nodes ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(ids, ["svc:auth"]);
    // Search indexes came back with it.
    assert!(
        s.recall("auth", RecallOpts::default())
            .unwrap()
            .contains("svc:auth")
    );
    // The restore counts as a change for the next backup.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert!(matches!(
        backup::run(&s.conn, &db, root, &set, false).unwrap(),
        Outcome::Saved(_)
    ));
    // Garbage is refused.
    std::fs::write(tmp.path().join("junk.db"), b"not a database").unwrap();
    assert!(backup::restore(&mut s.conn, &db, root, &set, &tmp.path().join("junk.db")).is_err());
}

#[test]
fn readable_history_in_git() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("g.db");
    let repo = tmp.path().join("history");
    let mut s = Store::new(cairn::db::open(&db).unwrap(), tmp.path().into());
    remember(
        &mut s,
        json!({
            "entities": [{"id": "svc:auth", "name": "Auth", "type": "service", "aliases": ["login"]}],
            "observations": [{"entity": "svc:auth", "text": "Tokens last 15 minutes", "source": "src/auth.rs"}],
            "relations": [{"from": "svc:auth", "rel": "depends_on", "to": "db:users"}]
        }),
    );
    let mut a = Vec::new();
    backup::export(&s.conn, &mut a).unwrap();
    let mut b = Vec::new();
    backup::export(&s.conn, &mut b).unwrap();
    assert_eq!(a, b, "deterministic");
    let text = String::from_utf8(a).unwrap();
    let kinds: Vec<String> = text
        .lines()
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(kinds, ["entity", "entity", "fact", "relation"]);
    assert!(text.contains("\"login\""), "{text}");

    let commits = || {
        String::from_utf8(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["log", "--oneline"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .lines()
        .count()
    };
    assert!(backup::commit_export(&s.conn, &repo, "shop").unwrap());
    assert!(
        !backup::commit_export(&s.conn, &repo, "shop").unwrap(),
        "no change, no commit"
    );
    s.recall("auth", RecallOpts::default()).unwrap();
    assert!(
        !backup::commit_export(&s.conn, &repo, "shop").unwrap(),
        "reads don't make commits"
    );
    let id: i64 = s
        .conn
        .query_row("SELECT id FROM observations", [], |r| r.get(0))
        .unwrap();
    s.supersede_observation(id, Some("Tokens last 10 minutes"), None)
        .unwrap();
    assert!(backup::commit_export(&s.conn, &repo, "shop").unwrap());
    assert_eq!(commits(), 2);
    let diff = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["show", "--format=", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        diff.lines()
            .any(|l| l.starts_with("+{") && l.contains("Tokens last 10 minutes")),
        "{diff}"
    );
}

#[test]
fn a_running_server_backs_up_on_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("g.db");
    {
        let mut s = Store::new(cairn::db::open(&db).unwrap(), tmp.path().into());
        remember(&mut s, json!({"entities": [{"id": "svc:auth"}]}));
    }
    let backups = tmp.path().join("bk");
    let mut child = Command::new(env!("CARGO_BIN_EXE_cairn"))
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("XDG_DATA_HOME", tmp.path())
        .env("CAIRN_DAEMON", "0")
        .arg("serve")
        .env("CAIRN_DB", &db)
        .env("CAIRN_PROJECT_DIR", tmp.path())
        .env("CAIRN_EMBED", "off")
        .env("CAIRN_BACKUP_DIR", &backups)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // The server opens the graph (and starts backing it up) on the first tool call.
    let mut stdin = child.stdin.take().unwrap();
    for msg in [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "recall", "arguments": {"query": "auth"}}}),
    ] {
        writeln!(stdin, "{msg}").unwrap();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let found = loop {
        let n = std::fs::read_dir(&backups)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten())
            .filter(|f| f.path().extension().is_some_and(|e| e == "db"))
            .count();
        if n > 0 || std::time::Instant::now() > deadline {
            break n;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(found, 1, "first check on start saves a snapshot");
}

#[test]
fn export_zip_holds_a_restorable_db_and_jsonl() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Store::new(
        cairn::db::open(&tmp.path().join("g.db")).unwrap(),
        tmp.path().into(),
    );
    remember(
        &mut s,
        json!({"observations": [{"entity": "svc:auth", "text": "Tokens are JWTs"}]}),
    );
    let zip = tmp.path().join("out.zip");
    assert!(backup::export_zip(&s.conn, &zip).unwrap() > 0);
    let out = tmp.path().join("x");
    assert!(
        Command::new("unzip")
            .arg("-q")
            .arg(&zip)
            .arg("-d")
            .arg(&out)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::fs::read_to_string(out.join("graph.jsonl"))
            .unwrap()
            .contains("Tokens are JWTs")
    );
    let copy = Store::new(
        cairn::db::open(&out.join("graph.db")).unwrap(),
        tmp.path().into(),
    );
    assert_eq!(copy.stats().unwrap().observations, 1);
}

#[test]
fn one_graph_keeps_one_folder_wherever_it_is_opened_from() {
    let set = settings(Path::new("/b"), 3600, None);
    let db = Path::new("/work/shop/.cairn/graph.db");
    let a = backup::folder(&set, db, Path::new("/work/shop"));
    assert_eq!(a, backup::folder(&set, db, Path::new("/home/me")));
    let name = a.file_name().unwrap().to_string_lossy();
    assert!(name.starts_with("shop-"), "{name}");
}
