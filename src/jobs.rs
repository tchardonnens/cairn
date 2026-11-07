//! Agent jobs: run an attention item's prompt through a coding agent, in the background.
//!
//! A job is a row in `jobs` (SQLite), so the queue survives restarts. The runner is a
//! thread in `cairn ui` (or `cairn jobs work` in the foreground). It starts queued jobs
//! with `$CAIRN_JOB_CMD`, keeps their output in a log file, and when one ends, records a
//! dated fact on the entity, so the graph remembers what was tried.
//!
//! `CAIRN_JOB_CMD` is a shell command; `{cwd}` is replaced by the job's directory and the
//! prompt arrives on stdin. Default: `codex exec --skip-git-repo-check --cd {cwd} -`.
//! `CAIRN_JOBS_MAX` (default 1) caps concurrent jobs. `CAIRN_REPOS` lists folders
//! (colon-separated, default `~/Dev:~/src:~/code`) holding repository clones, used to pick
//! the directory a PR's job starts in.

use crate::attention::Item;
use crate::db::{Result, data_dir};
use crate::store::{ObservationIn, RememberIn, Store};
use crate::util::now;
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const DEFAULT_CMD: &str = "codex exec --skip-git-repo-check --cd {cwd} -";
const TICK: Duration = Duration::from_secs(3);
/// Outcome text kept from the end of a job's log.
const OUTCOME_CHARS: usize = 1200;

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub id: i64,
    pub key: String,
    pub kind: String,
    pub entity: String,
    pub state: String,
    pub cwd: String,
    pub log_path: Option<String>,
    pub outcome: Option<String>,
    pub exit_code: Option<i64>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

fn job_from_row(r: &rusqlite::Row) -> rusqlite::Result<Job> {
    Ok(Job {
        id: r.get(0)?,
        key: r.get(1)?,
        kind: r.get(2)?,
        entity: r.get(3)?,
        state: r.get(4)?,
        cwd: r.get(5)?,
        log_path: r.get(6)?,
        outcome: r.get(7)?,
        exit_code: r.get(8)?,
        created_at: r.get(9)?,
        started_at: r.get(10)?,
        finished_at: r.get(11)?,
    })
}

const COLS: &str = "id, key, kind, entity, state, cwd, log_path, outcome, exit_code, created_at, started_at, finished_at";

/// Recent jobs, newest first.
pub fn list(store: &Store, limit: usize) -> Result<Vec<Job>> {
    Ok(store
        .conn
        .prepare_cached(&format!(
            "SELECT {COLS} FROM jobs ORDER BY id DESC LIMIT ?1"
        ))?
        .query_map([limit as i64], job_from_row)?
        .collect::<std::result::Result<_, _>>()?)
}

pub fn get(store: &Store, id: i64) -> Result<Option<Job>> {
    Ok(store
        .conn
        .query_row(
            &format!("SELECT {COLS} FROM jobs WHERE id = ?1"),
            [id],
            job_from_row,
        )
        .optional()?)
}

/// Queue an agent run on an attention item. Errors when one is already queued or running.
pub fn enqueue(store: &Store, item: &Item) -> Result<i64> {
    if !item.runnable {
        return Err(format!("`{}` is for you, not an agent", item.label).into());
    }
    let busy: Option<i64> = store
        .conn
        .query_row(
            "SELECT id FROM jobs WHERE key = ?1 AND state IN ('queued', 'running')",
            [&item.key],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = busy {
        return Err(format!("job #{id} is already on it").into());
    }
    let cwd = workdir(store, item);
    store.conn.execute(
        "INSERT INTO jobs(key, fingerprint, kind, entity, prompt, cwd, state, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7)",
        params![
            item.key,
            item.fingerprint(),
            item.kind,
            item.entity,
            item.prompt,
            cwd.display().to_string(),
            now()
        ],
    )?;
    Ok(store.conn.last_insert_rowid())
}

/// Cancel a queued job, or stop a running one (its process group gets SIGTERM).
pub fn cancel(store: &Store, id: i64) -> Result<bool> {
    let row: Option<(String, Option<i64>)> = store
        .conn
        .query_row("SELECT state, pid FROM jobs WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    match row {
        Some((s, pid)) if s == "queued" || s == "running" => {
            if let Some(pid) = pid.filter(|_| s == "running") {
                let _ = Command::new("kill")
                    .args(["-TERM", &format!("-{pid}")])
                    .status();
            }
            store.conn.execute(
                "UPDATE jobs SET state = 'canceled', finished_at = ?2 WHERE id = ?1",
                params![id, now()],
            )?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Where the agent starts: a local clone of the PR's repository when one is found
/// (the prompt tells the agent to move to a worktree on the branch), else the project.
fn workdir(store: &Store, item: &Item) -> PathBuf {
    let repo = item
        .url
        .as_deref()
        .and_then(crate::pr::PrRef::parse_url)
        .map(|r| r.repo);
    if let Some(repo) = repo {
        for dir in repo_dirs() {
            let p = dir.join(&repo);
            if p.join(".git").exists() {
                return p;
            }
        }
    }
    store.root.clone()
}

fn repo_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let raw = std::env::var("CAIRN_REPOS").unwrap_or_else(|_| "~/Dev:~/src:~/code".into());
    raw.split(':')
        .filter(|s| !s.is_empty())
        .map(|s| match s.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(s),
        })
        .collect()
}

// ---------------------------------------------------------------- runner

/// Runs jobs. Owns the child processes it started; anything else marked `running`
/// (a previous runner that died) is failed on start.
pub struct Runner {
    store: Store,
    children: HashMap<i64, Child>,
    max: usize,
}

impl Runner {
    pub fn new(store: Store) -> Result<Self> {
        let orphans = store.conn.execute(
            "UPDATE jobs SET state = 'failed', outcome = 'cairn stopped while the job ran', finished_at = ?1
             WHERE state = 'running'",
            [now()],
        )?;
        if orphans > 0 {
            crate::log(format_args!(
                "jobs: marked {orphans} interrupted job(s) failed"
            ));
        }
        let max = std::env::var("CAIRN_JOBS_MAX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1usize)
            .max(1);
        Ok(Self {
            store,
            children: HashMap::new(),
            max,
        })
    }

    /// One pass: reap finished jobs, then start queued ones up to the limit.
    pub fn tick(&mut self) -> Result<()> {
        let mut done = Vec::new();
        for (id, child) in self.children.iter_mut() {
            if let Some(status) = child.try_wait()? {
                done.push((*id, status.code()));
            }
        }
        for (id, code) in done {
            self.children.remove(&id);
            self.finish(id, code)?;
        }
        while self.children.len() < self.max {
            let next: Option<(i64, String, String)> = self
                .store
                .conn
                .query_row(
                    "SELECT id, prompt, cwd FROM jobs WHERE state = 'queued' ORDER BY id LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((id, prompt, cwd)) = next else { break };
            self.start(id, &prompt, Path::new(&cwd))?;
        }
        Ok(())
    }

    /// Run until every job has ended (for `cairn jobs work`).
    pub fn drain(&mut self) -> Result<()> {
        loop {
            self.tick()?;
            let queued: i64 = self.store.conn.query_row(
                "SELECT count(*) FROM jobs WHERE state = 'queued'",
                [],
                |r| r.get(0),
            )?;
            if self.children.is_empty() && queued == 0 {
                return Ok(());
            }
            std::thread::sleep(TICK);
        }
    }

    fn start(&mut self, id: i64, prompt: &str, cwd: &Path) -> Result<()> {
        // Next to the graph: job ids are per graph, so a shared folder would mix projects.
        let dir = match self.store.conn.path().filter(|p| !p.is_empty()) {
            Some(db) => Path::new(db).with_file_name("jobs"),
            None => data_dir().join("jobs"),
        };
        std::fs::create_dir_all(&dir)?;
        let log_path = dir.join(format!("{id}.log"));
        let template = std::env::var("CAIRN_JOB_CMD").unwrap_or_else(|_| DEFAULT_CMD.into());
        let cmdline = template.replace("{cwd}", &shell_quote(&cwd.display().to_string()));
        let spawned = (|| -> std::io::Result<Child> {
            let log = std::fs::File::create(&log_path)?;
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", &cmdline])
                .current_dir(if cwd.is_dir() { cwd } else { Path::new("/") })
                .env("CAIRN_JOB_ID", id.to_string())
                .stdin(Stdio::piped())
                .stdout(log.try_clone()?)
                .stderr(log);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt as _;
                cmd.process_group(0); // so cancel can stop the agent and everything it started
            }
            let mut child = cmd.spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write as _;
                let _ = stdin.write_all(prompt.as_bytes());
            }
            Ok(child)
        })();
        let log_str = log_path.display().to_string();
        match spawned {
            Ok(child) => {
                self.store.conn.execute(
                    "UPDATE jobs SET state = 'running', pid = ?2, log_path = ?3, started_at = ?4 WHERE id = ?1",
                    params![id, child.id(), log_str, now()],
                )?;
                self.children.insert(id, child);
            }
            Err(e) => {
                self.store.conn.execute(
                    "UPDATE jobs SET state = 'failed', outcome = ?2, log_path = ?3, finished_at = ?4 WHERE id = ?1",
                    params![id, format!("couldn't start `{cmdline}`: {e}"), log_str, now()],
                )?;
            }
        }
        Ok(())
    }

    fn finish(&mut self, id: i64, code: Option<i32>) -> Result<()> {
        let Some(job) = get(&self.store, id)? else {
            return Ok(());
        };
        if job.state == "canceled" {
            return Ok(());
        }
        let outcome = job.log_path.as_deref().map(log_tail).unwrap_or_default();
        let state = if code == Some(0) { "done" } else { "failed" };
        self.store.conn.execute(
            "UPDATE jobs SET state = ?2, exit_code = ?3, outcome = ?4, finished_at = ?5 WHERE id = ?1",
            params![id, state, code, outcome, now()],
        )?;
        if job.entity.is_empty() {
            return Ok(()); // focus refreshes write their own facts
        }
        // A dated note on the entity, so the next look at it knows this was tried.
        let day = crate::backup::day_string(now());
        let text = format!(
            "Agent job #{id} ({}) {} on {day}{}",
            job.kind.replace('_', " "),
            if state == "done" {
                "finished"
            } else {
                "failed"
            },
            code.filter(|c| *c != 0)
                .map(|c| format!(", exit {c}"))
                .unwrap_or_default()
        );
        let _ = self.store.remember(&RememberIn {
            observations: vec![ObservationIn {
                entity: job.entity.clone(),
                text,
                source: job.log_path.clone(),
            }],
            ..Default::default()
        });
        Ok(())
    }
}

// ---------------------------------------------------------------- focuses

/// Key of the agent job that keeps focuses current.
pub const FOCUS_KEY: &str = "focus_refresh";

/// What the focus job does: group recent memories into focuses and check each one's
/// real state in GitHub, Linear and Slack, read-only, writing only to cairn.
const FOCUS_PROMPT: &str =
    "You keep cairn's *focuses* current. A focus is an entity of type `focus` \
(id `focus:<slug>`, a short human name): one thread of work the user is driving right now, \
like \"OpenBao eager memory use\" or \"Credentials backfill worker\". The user's board shows only \
each focus's facts starting with `Status:`, `Next:` and `Blocked:`, plus the work linked to it \
with `part_of`. The goal is the bare essential: where each thread stands, what to do next, \
what holds it.

1. `recall` with filter {\"type\": \"focus\"} (budget 4000), then with filter {\"since\": \"3d\"} \
   to see what was remembered lately.
2. Group recent work (tasks, PRs, issues, findings) into focuses. Reuse an existing focus when \
   the work belongs to it. Create a focus only for a distinct thread with at least two recent \
   memories; never one for a whole project. Link each task, PR or issue with \
   `part_of` -> the focus. When a finding sits on a project entity, add a short copy on the focus.
3. For each focus that isn't done, check where it really stands: `gh pr view` for its PRs \
   (state, review, checks), Linear for its issues and the owning team's related tickets, and \
   Slack (search the last 3 days for its key terms; read threads the user started for replies). \
   Note who else is working on it, and blockers owned by other teams.
4. On each focus keep exactly one `Status:` fact, one `Next:` fact and one \
   `Blocked: <what> (<person>)` fact per open blocker. The board is read at a glance, so keep \
   them short and plain, no dates or ids: Status at most 12 words (\"waiting on review, backfill \
   by Tue\"), Next at most 10 words, a verb first (\"ask Maya to approve the PR\"), Blocked at \
   most 8 words plus one person's name (\"prod service identity (Quentin Verlhac)\"). Details and \
   PR numbers go on the member entities. Change them with `supersede` by fact id; never leave two `Status:` or two \
   `Next:` facts. Delete a resolved blocker by superseding it without new text.
5. When all of a focus's work is merged or done, supersede its status with \
   `Status: done, <outcome in a few words>`.

Rules: outside cairn you are read-only. Never post, comment, react, approve, merge, close or \
edit anything in GitHub, Linear or Slack. If a source isn't available, say so and continue \
with the others. End with one line per focus: name, status.";

/// How often the UI refreshes focuses on its own: `CAIRN_FOCUS_EVERY` (default off; e.g. `4h`).
/// Off by default because each run is an agent job that can use a lot of tokens.
fn focus_every() -> Option<i64> {
    match std::env::var("CAIRN_FOCUS_EVERY")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("off" | "0" | "false" | "no") => None,
        Some(v) if !v.is_empty() => crate::backup::parse_interval(v).filter(|s| *s > 0),
        _ => None,
    }
}

/// Queue the focus job now. Errors when one is already queued or running.
pub fn queue_focus_refresh(store: &Store) -> Result<i64> {
    enqueue(
        store,
        &Item {
            key: FOCUS_KEY.into(),
            kind: FOCUS_KEY,
            label: "Refresh focuses",
            severity: 2,
            entity: String::new(),
            name: "Focuses".into(),
            reason: "scheduled".into(),
            url: None,
            prompt: FOCUS_PROMPT.into(),
            runnable: true,
        },
    )
}

/// The latest focus job, if any.
pub fn last_focus_job(store: &Store) -> Result<Option<Job>> {
    Ok(store
        .conn
        .query_row(
            &format!("SELECT {COLS} FROM jobs WHERE key = ?1 ORDER BY id DESC LIMIT 1"),
            [FOCUS_KEY],
            job_from_row,
        )
        .optional()?)
}

/// Queue the focus job when the last one is older than the interval and memory changed since.
fn queue_focus_refresh_if_due(store: &Store) -> Result<()> {
    let Some(every) = focus_every() else {
        return Ok(());
    };
    let last = last_focus_job(store)?;
    if let Some(j) = &last {
        if matches!(j.state.as_str(), "queued" | "running") || now() - j.created_at < every {
            return Ok(());
        }
        let changed: i64 = store.conn.query_row(
            "SELECT count(*) FROM observations WHERE created_at > ?1",
            [j.created_at],
            |r| r.get(0),
        )?;
        if changed == 0 {
            return Ok(()); // nothing new to fold in; a manual refresh still works
        }
    }
    queue_focus_refresh(store)?;
    Ok(())
}

/// Live progress of a job, read from the agent's own session log: Codex prints
/// `session id: <uuid>` at the top of the job log, and its rollout file
/// (`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*-<uuid>.jsonl`) records every step.
pub fn progress(job: &Job) -> serde_json::Value {
    let session = job.log_path.as_deref().and_then(|p| {
        let log = std::fs::read_to_string(p).ok()?;
        let sid = log
            .lines()
            .take(40)
            .find_map(|l| l.strip_prefix("session id: "))?
            .trim()
            .to_string();
        let root = crate::usage::home("CODEX_HOME", ".codex")?.join("sessions");
        let start = job.started_at.unwrap_or(job.created_at);
        // Day folders are local dates; a day either side covers any time zone.
        (-1..=1).find_map(|d| {
            let day = crate::backup::day_string(start + d * 86400).replace('-', "/");
            std::fs::read_dir(root.join(day))
                .ok()?
                .flatten()
                .map(|e| e.path())
                .find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(&format!("{sid}.jsonl")))
                })
        })
    });
    let mut v = session
        .as_deref()
        .map(session_progress)
        .unwrap_or_else(|| serde_json::json!({}));
    let end = job.finished_at.unwrap_or_else(now);
    v["elapsed"] = (end - job.started_at.unwrap_or(end)).into();
    // Phase: 0 queued, 1 started, 2 prompt sent, 3 reading memory, 4 checking sources, 5 writing, 6 finished.
    let flag = |k: &str| v[k].as_bool().unwrap_or(false);
    let phase = match job.state.as_str() {
        "queued" => 0,
        "running" if flag("wrote") => 5,
        "running" if flag("external") => 4,
        "running" if flag("recalled") => 3,
        "running" if flag("prompt_sent") => 2,
        "running" => 1,
        _ => 6,
    };
    v["phase"] = phase.into();
    v["job"] = serde_json::json!(job);
    v
}

/// Tokens, tool calls and recent activity from a Codex rollout file.
fn session_progress(path: &Path) -> serde_json::Value {
    use serde_json::{Value, json};
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let (mut prompt_sent, mut done, mut recalled, mut external, mut wrote) =
        (false, false, false, false, false);
    let (mut tokens, mut context, mut window, mut calls) = (0u64, 0u64, 0u64, 0u64);
    let mut activity: Vec<Value> = Vec::new();
    for e in text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        let p = &e["payload"];
        let at = &e["timestamp"];
        match p["type"].as_str().unwrap_or("") {
            "task_started" => prompt_sent = true,
            "task_complete" => done = true,
            "token_count" => {
                let i = &p["info"];
                tokens = i["total_token_usage"]["total_tokens"]
                    .as_u64()
                    .unwrap_or(tokens);
                context = i["last_token_usage"]["input_tokens"]
                    .as_u64()
                    .unwrap_or(context);
                window = i["model_context_window"].as_u64().unwrap_or(window);
            }
            "function_call" => {
                calls += 1;
                let name = p["name"].as_str().unwrap_or("tool");
                let ns = p["namespace"].as_str().unwrap_or("");
                let server = ns.strip_prefix("mcp__").or_else(|| {
                    name.strip_prefix("mcp__")
                        .and_then(|r| r.split_once("__").map(|x| x.0))
                });
                let tool = name.rsplit("__").next().unwrap_or(name);
                let args: Value = serde_json::from_str(p["arguments"].as_str().unwrap_or("{}"))
                    .unwrap_or_default();
                let (kind, label) = match server {
                    Some(s) if s == "cairn" || s.ends_with("_cairn") => {
                        if tool == "recall" {
                            recalled = true
                        } else if matches!(tool, "remember" | "supersede" | "forget" | "confirm") {
                            wrote = true
                        }
                        ("memory", format!("cairn {tool}"))
                    }
                    Some(s) => {
                        external = true;
                        (
                            "tool",
                            format!(
                                "{} {tool}",
                                s.trim_start_matches("mistral_")
                                    .split('_')
                                    .next()
                                    .unwrap_or(s)
                            ),
                        )
                    }
                    None => {
                        external = true;
                        let cmd = args["cmd"].as_str().unwrap_or(tool);
                        (
                            "shell",
                            cmd.lines().next().unwrap_or("").chars().take(90).collect(),
                        )
                    }
                };
                activity.push(json!({"kind": kind, "text": label, "at": at}));
            }
            "reasoning" => {
                for s in p["summary"].as_array().into_iter().flatten() {
                    if let Some(t) = s["text"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                        activity.push(json!({"kind": "note", "text": t, "at": at}));
                    }
                }
            }
            _ => {}
        }
    }
    let skip = activity.len().saturating_sub(12);
    json!({"session": path.display().to_string(), "prompt_sent": prompt_sent, "done": done,
        "recalled": recalled, "external": external, "wrote": wrote,
        "tokens": tokens, "context": context, "context_window": window, "tool_calls": calls,
        "activity": activity.split_off(skip)})
}

fn log_tail(path: &str) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let t = text.trim_end();
    let start = t
        .char_indices()
        .rev()
        .nth(OUTCOME_CHARS.saturating_sub(1))
        .map_or(0, |(i, _)| i);
    t[start..].to_string()
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Background threads for `cairn ui`: the job runner (every few seconds), and the PR
/// sync when it's due, in its own thread so slow `gh` calls never hold up jobs.
pub fn spawn_runner(db_path: PathBuf, root: PathBuf) {
    let open = {
        let (db_path, root) = (db_path.clone(), root.clone());
        move || -> Result<Store> { Ok(Store::new(crate::db::open(&db_path)?, root.clone())) }
    };
    let open2 = open.clone();
    std::thread::spawn(move || {
        let mut runner = match open().and_then(Runner::new) {
            Ok(r) => r,
            Err(e) => {
                crate::log(format_args!("jobs: runner not started: {e}"));
                return;
            }
        };
        loop {
            if let Err(e) = runner.tick() {
                crate::log(format_args!("jobs: {e}"));
            }
            std::thread::sleep(TICK);
        }
    });
    std::thread::spawn(move || {
        let Ok(mut store) = open2() else { return };
        loop {
            if crate::pr::sync_due(&store) {
                let _ = crate::pr::sync(&mut store, &root);
            }
            if let Err(e) = queue_focus_refresh_if_due(&store) {
                crate::log(format_args!("focuses: {e}"));
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str) -> Item {
        Item {
            key: key.into(),
            kind: "fix_ci",
            label: "Fix CI",
            severity: 0,
            entity: "pr:a".into(),
            name: "#1".into(),
            reason: "CI failing (lint)".into(),
            url: None,
            prompt: "say hi".into(),
            runnable: true,
        }
    }

    #[test]
    fn reads_progress_from_a_codex_session() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("rollout-x-sid.jsonl");
        std::fs::write(&f, [
            r#"{"timestamp":"t0","payload":{"type":"task_started"}}"#,
            r#"{"timestamp":"t1","payload":{"type":"function_call","name":"recall","namespace":"mcp__cairn","arguments":"{}"}}"#,
            r#"{"timestamp":"t2","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"Checking PRs"}]}}"#,
            r#"{"timestamp":"t3","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"gh pr view 1\"}"}}"#,
            r#"{"timestamp":"t4","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":42},"last_token_usage":{"input_tokens":30},"model_context_window":100}}}"#,
        ].join("\n")).unwrap();
        let v = session_progress(&f);
        assert_eq!(v["tokens"], 42);
        assert_eq!(v["context"], 30);
        assert_eq!(v["tool_calls"], 2);
        assert_eq!(
            (
                v["prompt_sent"].as_bool(),
                v["recalled"].as_bool(),
                v["external"].as_bool(),
                v["wrote"].as_bool()
            ),
            (Some(true), Some(true), Some(true), Some(false))
        );
        let texts: Vec<&str> = v["activity"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["cairn recall", "Checking PRs", "gh pr view 1"]);
    }

    #[test]
    fn runs_a_job_and_records_the_outcome() {
        let tmp = tempfile::tempdir().unwrap();
        // SAFETY: tests in this module are the only ones touching these variables.
        unsafe {
            std::env::set_var("CAIRN_JOB_CMD", "cat; echo done-ok");
        }
        let store = Store::new(
            crate::db::open(&tmp.path().join("g.db")).unwrap(),
            tmp.path().into(),
        );
        let id = enqueue(&store, &item("fix_ci:pr:a")).unwrap();
        assert!(
            enqueue(&store, &item("fix_ci:pr:a")).is_err(),
            "one job per item at a time"
        );
        let mut r = Runner::new(store).unwrap();
        r.drain().unwrap();
        let j = get(&r.store, id).unwrap().unwrap();
        assert_eq!(j.state, "done");
        assert_eq!(j.outcome.as_deref(), Some("say hidone-ok"));
        let fact: String = r
            .store
            .conn
            .query_row(
                "SELECT text FROM observations WHERE node_id = 'pr:a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            fact.starts_with(&format!("Agent job #{id} (fix ci) finished on ")),
            "{fact}"
        );
        let mut not_runnable = item("merge:pr:a");
        not_runnable.runnable = false;
        assert!(enqueue(&r.store, &not_runnable).is_err());
    }
}
