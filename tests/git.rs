use cairn::db;
use cairn::git::refresh_staleness;
use cairn::store::{RecallOpts, RememberIn, Store};
use cairn::util::now;
use serde_json::json;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str], commit_time: Option<i64>) {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args);
    c.env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t");
    if let Some(t) = commit_time {
        c.env("GIT_COMMITTER_DATE", format!("@{t} +0000"))
            .env("GIT_AUTHOR_DATE", format!("@{t} +0000"));
    }
    assert!(c.status().unwrap().success(), "git {args:?}");
}

#[test]
fn changed_source_files_flag_facts_stale() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "fn a() {}").unwrap();
    std::fs::write(root.join("src/b.rs"), "fn b() {}").unwrap();
    git(root, &["init", "-q"], None);
    git(root, &["add", "."], None);
    git(root, &["commit", "-qm", "init"], Some(now() - 100));

    let mut s = Store::new(
        db::open(&root.join(".cairn/graph.db")).unwrap(),
        root.to_path_buf(),
    );
    let input: RememberIn = serde_json::from_value(json!({"observations": [
        {"entity": "mod:a", "text": "a() is a no-op", "source": "src/a.rs:1"},
        {"entity": "mod:b", "text": "b() is a no-op", "source": root.join("src/b.rs").to_string_lossy()},
        {"entity": "mod:a", "text": "a is documented in the wiki", "source": "https://wiki.example/a"}
    ]}))
    .unwrap();
    s.remember(&input).unwrap();

    // First run only anchors the current HEAD.
    assert_eq!(refresh_staleness(&s.conn, &s.root).unwrap(), 0);

    std::fs::write(
        root.join("src/a.rs"),
        "fn a() { println!(\"now it prints\"); }",
    )
    .unwrap();
    git(root, &["commit", "-qam", "change a"], Some(now() + 10));

    assert_eq!(
        refresh_staleness(&s.conn, &s.root).unwrap(),
        1,
        "only the fact sourced from src/a.rs"
    );
    assert_eq!(
        refresh_staleness(&s.conn, &s.root).unwrap(),
        0,
        "idempotent for the same HEAD"
    );
    assert_eq!(s.stats().unwrap().stale, 1);

    let out = s.recall("mod:a", RecallOpts::default()).unwrap();
    assert!(
        out.contains("a() is a no-op (#1, ") && out.contains(", src/a.rs:1) ⚠ stale"),
        "{out}"
    );

    // Re-asserting the same fact re-confirms it.
    s.remember(
        &serde_json::from_value(
            json!({"observations": [{"entity": "mod:a", "text": "a() is a no-op"}]}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(s.stats().unwrap().stale, 0);
}

#[test]
fn dated_snapshots_go_stale_after_a_week() {
    let mut s = Store::new(db::open_in_memory().unwrap(), "/nonexistent".into());
    let input: RememberIn = serde_json::from_value(json!({"observations": [
        {"entity": "svc:a", "text": "2026-11-01: rollout at 10%"},
        {"entity": "svc:a", "text": "As of Monday the canary is green"},
        {"entity": "svc:a", "text": "Retries are capped at 3"}
    ]}))
    .unwrap();
    s.remember(&input).unwrap();
    assert_eq!(refresh_staleness(&s.conn, &s.root).unwrap(), 0, "fresh");
    s.conn
        .execute(
            "UPDATE observations SET created_at = ?1",
            [now() - 8 * 86_400],
        )
        .unwrap();
    assert_eq!(refresh_staleness(&s.conn, &s.root).unwrap(), 2);
    assert_eq!(
        refresh_staleness(&s.conn, &s.root).unwrap(),
        0,
        "idempotent"
    );
}
