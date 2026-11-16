//! Pull request tracking end to end: the PostToolUse hook, `cairn pr`, with a fake `gh`.

use cairn::pr::{PrState, current_state};
use cairn::store::{RememberIn, Store};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Env {
    tmp: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // A fake gh that answers `gh pr view … --json …` with whatever pr.json holds.
        let gh = tmp.path().join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\n[ \"$1 $2\" = \"pr view\" ] || exit 1\necho \"$@\" >> '{log}'\ncat '{json}'\n",
                log = tmp.path().join("gh.log").display(),
                json = tmp.path().join("pr.json").display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { tmp }
    }
    fn db(&self) -> PathBuf {
        self.tmp.path().join("g.db")
    }
    fn gh_says(&self, v: Value) {
        std::fs::write(self.tmp.path().join("pr.json"), v.to_string()).unwrap();
    }
    fn cairn(&self, args: &[&str], stdin: &str, gh: bool) -> String {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cairn"));
        c.env("XDG_CONFIG_HOME", "/nonexistent-cairn-test-config")
            .env("CAIRN_DAEMON", "0");
        c.args(args)
            .current_dir(self.tmp.path())
            .env("CAIRN_DB", self.db())
            .env("CAIRN_PROJECT_DIR", self.tmp.path())
            .env("CAIRN_EMBED", "off")
            .env(
                "CAIRN_GH",
                if gh {
                    self.tmp.path().join("gh")
                } else {
                    self.tmp.path().join("no-gh")
                },
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
    fn bash(&self, command: &str, stdout: &str, gh: bool) {
        let payload = json!({
            "hook_event_name": "PostToolUse", "cwd": self.tmp.path(),
            "tool_name": "Bash", "tool_input": {"command": command},
            "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false}
        });
        assert_eq!(
            self.cairn(&["hook", "post-tool-use"], &payload.to_string(), gh),
            ""
        );
    }
    fn store(&self) -> Store {
        Store::new(
            cairn::db::open(&self.db()).unwrap(),
            self.tmp.path().to_path_buf(),
        )
    }
}

fn gh_pr(n: u64, extra: Value) -> Value {
    let mut v = json!({
        "number": n, "url": format!("https://github.com/acme/shop/pull/{n}"), "title": "Retry card declines",
        "state": "OPEN", "isDraft": false, "author": {"login": "ina"},
        "headRefName": "retry-declines", "baseRefName": "main",
        "reviewDecision": "", "reviewRequests": [], "latestReviews": [],
        "files": [{"path": "src/checkout.rs"}, {"path": "README.md"}]
    });
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

fn facts(s: &Store, id: &str, current: bool) -> Vec<String> {
    let sql = if current {
        "SELECT text FROM observations WHERE node_id = ?1 AND valid_to IS NULL ORDER BY id"
    } else {
        "SELECT text FROM observations WHERE node_id = ?1 AND valid_to IS NOT NULL ORDER BY id"
    };
    s.conn
        .prepare(sql)
        .unwrap()
        .query_map([id], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn edges(s: &Store, id: &str) -> Vec<(String, String)> {
    s.conn
        .prepare("SELECT rel, dst FROM edges WHERE src = ?1 AND valid_to IS NULL ORDER BY rel, dst")
        .unwrap()
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn seed(path: &Path) {
    let mut s = Store::new(
        cairn::db::open(path).unwrap(),
        path.parent().unwrap().to_path_buf(),
    );
    let input: RememberIn = serde_json::from_value(json!({
        "entities": [
            {"id": "svc:checkout", "name": "Checkout", "type": "service"},
            {"id": "person:ina", "name": "Ina", "type": "person", "aliases": ["ina"]}
        ],
        "observations": [{"entity": "svc:checkout", "text": "Declines are retried once", "source": "src/checkout.rs"}]
    }))
    .unwrap();
    s.remember(&input).unwrap();
}

#[test]
fn tracks_a_pr_through_its_life() {
    let env = Env::new();
    seed(&env.db());
    let id = "pr:acme/shop#7";

    // Opened as a draft: gh pr create prints the URL.
    env.gh_says(gh_pr(7, json!({"isDraft": true})));
    env.bash(
        "git push -u origin retry-declines && gh pr create --draft --title 'Retry card declines'",
        "https://github.com/acme/shop/pull/7\n",
        true,
    );
    let s = env.store();
    assert_eq!(current_state(&s, id).unwrap(), Some(PrState::Draft));
    let (name, ty, summary): (String, String, String) = s
        .conn
        .query_row(
            "SELECT name, type, summary FROM nodes WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (name.as_str(), ty.as_str()),
        ("#7 Retry card declines", "pull_request")
    );
    assert_eq!(summary, "draft · Retry card declines");
    assert_eq!(
        edges(&s, id),
        [
            ("authored_by".into(), "person:ina".into()),
            ("part_of".into(), "project:shop".into()),
            ("touches".into(), "svc:checkout".into()),
        ]
    );
    assert!(facts(&s, id, true).contains(&"Branch retry-declines into main".to_string()));
    // The URL resolves to the PR.
    assert_eq!(
        s.resolve("https://github.com/acme/shop/pull/7")
            .unwrap()
            .as_deref(),
        Some(id)
    );
    drop(s);

    // Reviewers asked, then approved: any interaction refreshes the state.
    env.gh_says(gh_pr(7, json!({"reviewRequests": [{"login": "jules"}]})));
    env.bash("gh pr edit 7 --add-reviewer jules", "", true);
    env.gh_says(gh_pr(
        7,
        json!({"reviewDecision": "APPROVED", "latestReviews": [{"state": "APPROVED"}]}),
    ));
    env.bash("gh pr view 7 --comments", "", true);
    let s = env.store();
    assert_eq!(current_state(&s, id).unwrap(), Some(PrState::InReview));
    assert!(facts(&s, id, true).contains(&"State: in review (approved)".to_string()));
    // Earlier states stay as history.
    assert_eq!(facts(&s, id, false), ["State: draft", "State: in review"]);
    drop(s);

    // Merged on GitHub, outside any session: the sync catches it.
    assert!(env.cairn(&["pr", "list"], "", true).contains("in review"));
    env.gh_says(gh_pr(7, json!({"state": "MERGED"})));
    let out = env.cairn(&["pr", "sync"], "", true);
    assert!(out.contains("in review (approved) → merged"), "{out}");
    assert!(
        env.cairn(&["pr", "list"], "", true)
            .contains("no open pull requests")
    );
    assert!(
        env.cairn(&["pr", "list", "--all"], "", true)
            .contains("merged")
    );
    // Nothing active left: a later sync asks gh nothing.
    std::fs::remove_file(env.tmp.path().join("gh.log")).unwrap();
    env.cairn(&["pr", "sync"], "", true);
    assert!(!env.tmp.path().join("gh.log").exists());
}

#[test]
fn links_to_an_existing_project_and_works_without_gh() {
    let env = Env::new();
    let mut s = Store::new(
        cairn::db::open(&env.db()).unwrap(),
        env.tmp.path().to_path_buf(),
    );
    s.remember(
        &serde_json::from_value(json!({"entities": [
            {"id": "project:storefront", "name": "Storefront", "type": "project", "aliases": ["acme/shop"]}
        ]}))
        .unwrap(),
    )
    .unwrap();
    drop(s);

    // No gh: the action itself says what happened.
    env.bash(
        "gh pr close 8 -R acme/shop --comment 'superseded by #9'",
        "",
        false,
    );
    // GitHub MCP tools too.
    let payload = json!({
        "tool_name": "mcp__github__merge_pull_request", "cwd": env.tmp.path(),
        "tool_input": {"owner": "acme", "repo": "shop", "pullNumber": 9, "merge_method": "squash"},
        "tool_response": {"merged": true}
    });
    env.cairn(&["hook", "post-tool-use"], &payload.to_string(), false);
    // Unrelated commands are ignored, fast.
    env.bash("gh pr list --state open", "", false);
    env.bash("cargo test", "", false);

    let s = env.store();
    assert_eq!(
        current_state(&s, "pr:acme/shop#8").unwrap(),
        Some(PrState::Closed)
    );
    assert_eq!(
        current_state(&s, "pr:acme/shop#9").unwrap(),
        Some(PrState::Merged)
    );
    for pr in ["pr:acme/shop#8", "pr:acme/shop#9"] {
        assert_eq!(
            edges(&s, pr),
            [("part_of".into(), "project:storefront".into())]
        );
    }
    let n: i64 = s
        .conn
        .query_row(
            "SELECT count(*) FROM nodes WHERE type = 'project'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1, "no duplicate project");
    let prs: i64 = s
        .conn
        .query_row(
            "SELECT count(*) FROM nodes WHERE type = 'pull_request'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(prs, 2);
}

#[test]
fn sync_checks_hand_saved_prs_without_a_url() {
    let env = Env::new();
    let mut s = env.store();
    s.remember(
        &serde_json::from_value(json!({
            "entities": [
                {"id": "pr:shop-12", "name": "shop#12 retry declines", "type": "pr"},
                {"id": "pr:acme/shop#3", "type": "pull_request", "aliases": ["https://github.com/acme/shop/pull/3"]}
            ],
            "observations": [{"entity": "pr:shop-12", "text": "Merged soon, hopefully."}]
        }))
        .unwrap(),
    )
    .unwrap();
    drop(s);

    // The owner comes from the other shop PR; GitHub's answer wins over the note.
    env.gh_says(gh_pr(12, json!({"state": "CLOSED"})));
    env.cairn(&["pr", "sync"], "", true);

    let s = env.store();
    assert_eq!(
        current_state(&s, "pr:shop-12").unwrap(),
        Some(PrState::Closed)
    );
    let twin: i64 = s
        .conn
        .query_row(
            "SELECT count(*) FROM nodes WHERE id = 'pr:acme/shop#12'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(twin, 0, "sync updates the hand-saved entity, no duplicate");
}
