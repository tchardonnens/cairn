//! Agent jobs: run an attention item's prompt through a coding agent.
//!
//! A job is a row in `jobs` (SQLite), so the queue survives restarts. `cairn jobs work`
//! runs the queue in the foreground. It starts queued jobs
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
            return Ok(());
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
