//! Session history: indexes fake Codex and Claude Code logs and searches them via the CLI.

use std::process::Command;

fn cairn(home: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_cairn"))
        .args(args)
        .env("CODEX_HOME", home.join("codex"))
        .env("CLAUDE_CONFIG_DIR", home.join("claude"))
        .env("CAIRN_HISTORY_DB", home.join("history.db"))
        .env("XDG_DATA_HOME", home)
        .env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
        .env("CAIRN_DAEMON", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn indexes_appended_codex_and_claude_events() {
    let tmp = tempfile::tempdir().unwrap();
    let codex = tmp.path().join("codex/sessions/2026/12/01");
    let claude = tmp.path().join("claude/projects/-repo");
    std::fs::create_dir_all(&codex).unwrap();
    std::fs::create_dir_all(&claude).unwrap();
    let rollout = codex.join("rollout.jsonl");
    std::fs::write(
        &rollout,
        concat!(
            r#"{"timestamp":"2026-12-01T10:00:00Z","type":"session_meta","payload":{"id":"codex-1","cwd":"/repo"}}"#, "\n",
            r#"{"timestamp":"2026-12-01T10:00:01Z","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"system prompt flamingo"}]}}"#, "\n",
            r#"{"timestamp":"2026-12-01T10:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"why is the flamingo deploy failing"}]}}"#, "\n",
            r#"{"timestamp":"2026-12-01T10:00:03Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"kubectl logs flamingo\"}"}}"#, "\n",
        ),
    )
    .unwrap();
    std::fs::write(
        claude.join("s.jsonl"),
        concat!(
            r#"{"type":"assistant","sessionId":"claude-1","cwd":"/repo","timestamp":"2026-12-02T09:00:00Z","message":{"content":[{"type":"text","text":"The pelican cache expires after 30s"}]}}"#, "\n",
        ),
    )
    .unwrap();

    let out = cairn(tmp.path(), &["history", "flamingo"]);
    assert!(out.contains("user: why is the «flamingo» deploy"), "{out}");
    assert!(out.contains("tool_call: exec_command"), "{out}");
    assert!(
        !out.contains("system prompt"),
        "developer prompts are skipped: {out}"
    );
    let out = cairn(tmp.path(), &["history", "pelican"]);
    assert!(out.contains("claude claude-1 assistant"), "{out}");

    // Appended lines are picked up; earlier ones are not indexed twice.
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&rollout)
        .unwrap();
    writeln!(f, r#"{{"timestamp":"2026-12-01T10:00:04Z","type":"response_item","payload":{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"flamingo needs a bigger memory limit"}}]}}}}"#).unwrap();
    let out = cairn(tmp.path(), &["history", "flamingo", "--limit", "10"]);
    assert_eq!(
        out.lines().filter(|l| l.starts_with("#")).count(),
        3,
        "{out}"
    );
    let id = out
        .split_whitespace()
        .next()
        .unwrap()
        .trim_start_matches('#');
    let ctx = cairn(tmp.path(), &["history", "--around", id]);
    assert!(ctx.starts_with("Session codex-1"), "{ctx}");
}

#[test]
fn scopes_to_repo_across_worktrees_and_collapses_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("main");
    let wt = tmp.path().join("wt");
    let git = |dir: &std::path::Path, args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q"]);
    git(
        &main,
        &["remote", "add", "origin", "git@github.com:me/app.git"],
    );
    git(
        &main,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    );
    git(&main, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();

    let dir = tmp.path().join("codex/sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let session = |name: &str, cwd: &std::path::Path, text: &str| {
        let line = |ts: &str, payload: serde_json::Value| {
            serde_json::json!({"timestamp": ts, "type": "response_item", "payload": payload})
                .to_string()
        };
        let meta = serde_json::json!({"timestamp": "2026-12-01T10:00:00Z", "type": "session_meta", "payload": {"id": name, "cwd": cwd}});
        let msg = serde_json::json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]});
        std::fs::write(
            dir.join(format!("{name}.jsonl")),
            format!(
                "{meta}
{}
{}
",
                line("2026-12-01T10:00:01Z", msg.clone()),
                line("2026-12-01T10:00:02Z", msg)
            ),
        )
        .unwrap();
    };
    session("in-worktree", &wt, "the walrus migration");
    session("elsewhere", &other, "the walrus migration elsewhere");

    unsafe {
        std::env::set_var("CODEX_HOME", tmp.path().join("codex"));
        std::env::set_var("CLAUDE_CONFIG_DIR", tmp.path().join("claude"));
    }
    let conn = cairn::history::open(&tmp.path().join("h.db")).unwrap();
    let out = cairn::history::query(
        &conn,
        &cairn::history::Query {
            text: Some("walrus"),
            around: None,
            project: Some(&main),
            since: None,
            limit: 10,
        },
    )
    .unwrap();
    let hits: Vec<_> = out.lines().filter(|l| l.starts_with('#')).collect();
    assert_eq!(
        hits.len(),
        1,
        "worktree session only, duplicate collapsed: {out}"
    );
    assert!(hits[0].contains("in-workt"), "{out}");
}
