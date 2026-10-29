//! Claude Code hook entry points. Hooks must never break a session: every failure
//! degrades to printing nothing and exiting 0.

use crate::brief::{DEFAULT_BUDGET_TOKENS, brief, stale_notice};
use crate::db::{self, meta_get, meta_set};
use crate::git::refresh_staleness;
use crate::store::Store;
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

fn read_input() -> Value {
    let mut s = String::new();
    let _ = std::io::stdin().read_to_string(&mut s);
    serde_json::from_str(&s).unwrap_or(Value::Null)
}

fn project_dir(input: &Value) -> Option<PathBuf> {
    std::env::var_os("CLAUDE_PROJECT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| input.get("cwd").and_then(Value::as_str).map(PathBuf::from))
}

fn env_usize(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

pub fn open_store(project: Option<&Path>) -> db::Result<Store> {
    let root = db::project_root(project);
    let path = db::resolve_db_path(project);
    let conn = db::open(&path)?;
    db::ensure_gitignore(&path);
    Ok(Store::new(conn, root))
}

/// SessionStart: refresh git staleness, then inject context only if configured to.
///
/// `CAIRN_BRIEF`: `off` (default, inject nothing; the agent pulls with `recall`),
/// `stale` (inject only when facts went stale, which is when silence would mislead),
/// `full` (the token-budgeted brief).
pub fn session_start() -> Option<String> {
    let input = read_input();
    let project = project_dir(&input);
    let store = open_store(project.as_deref()).ok()?;
    let _ = refresh_staleness(&store.conn, &store.root);
    if crate::pr::sync_due(&store) {
        spawn_pr_sync(&db::resolve_db_path(project.as_deref()), &store.root);
    }
    let text = match std::env::var("CAIRN_BRIEF").unwrap_or_default().as_str() {
        "full" | "1" => brief(
            &store,
            env_usize("CAIRN_BRIEF_TOKENS", DEFAULT_BUDGET_TOKENS),
        )
        .ok()?,
        "stale" => stale_notice(&store).ok().flatten()?,
        _ => return None,
    };
    Some(
        json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": text}})
            .to_string(),
    )
}

/// Re-check open pull requests in a detached `cairn pr sync`, so PRs merged or closed
/// outside a session are caught up without delaying the session start.
fn spawn_pr_sync(db_path: &Path, root: &Path) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["pr", "sync"])
        .env("CAIRN_DB", db_path)
        .env("CAIRN_PROJECT_DIR", root)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0); // outlive the hook, and the host's process group
    }
    let _ = cmd.spawn();
}

/// PostToolUse: when the agent just acted on a pull request (`gh pr …` or a GitHub MCP
/// tool), record the PR and its current state. Silent; it never adds to the context.
pub fn post_tool_use() -> Option<String> {
    let input = read_input();
    let actions = crate::pr::actions_in_hook(&input);
    if actions.is_empty() {
        return None;
    }
    let project = project_dir(&input);
    let cwd = input
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| project.clone())
        .unwrap_or_else(|| PathBuf::from("."));
    let mut store = open_store(project.as_deref()).ok()?;
    for a in &actions {
        if let Some(info) = crate::pr::resolve(a, &cwd) {
            let _ = crate::pr::record(&mut store, &info);
        }
    }
    None
}

/// Stop (opt-in with CAIRN_NUDGE=1): after a stretch of work with no `remember`
/// call, ask the agent once to save what it learned before ending its turn.
pub fn stop() -> Option<String> {
    if std::env::var("CAIRN_NUDGE").ok().as_deref() != Some("1") {
        return None;
    }
    let input = read_input();
    if input
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None; // we already blocked once for this stop; let it end
    }
    let session = input.get("session_id").and_then(Value::as_str)?;
    let transcript = input.get("transcript_path").and_then(Value::as_str)?;
    let store = open_store(project_dir(&input).as_deref()).ok()?;
    let key = format!("nudge:{session}");
    let offset: u64 = meta_get(&store.conn, &key)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let mut f = std::fs::File::open(transcript).ok()?;
    let len = f.metadata().ok()?.len();
    let offset = if offset > len { 0 } else { offset };
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut tail = String::new();
    f.read_to_string(&mut tail).ok()?;

    let mut tool_uses = 0usize;
    let mut remembered = false;
    for line in tail.lines() {
        let n = line.matches("\"type\":\"tool_use\"").count()
            + line.matches("\"type\": \"tool_use\"").count();
        if n > 0 {
            tool_uses += n;
            if line.contains("cairn") && line.contains("__remember") {
                remembered = true;
            }
        }
    }
    let min_tools = env_usize("CAIRN_NUDGE_MIN_TOOLS", 15);
    if remembered {
        let _ = meta_set(&store.conn, &key, &len.to_string());
        return None;
    }
    if tool_uses < min_tools {
        return None; // keep accumulating from the same offset
    }
    let _ = meta_set(&store.conn, &key, &len.to_string());
    Some(
        json!({
            "decision": "block",
            "reason": "cairn: you did substantial work this turn without saving to project memory. If you learned anything durable (architecture, decisions, conventions, gotchas, where things live), save it now in ONE batched `remember` call with sources. If nothing is worth keeping, just finish."
        })
        .to_string(),
    )
}
