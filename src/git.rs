//! Git-aware staleness: facts whose source file changed in commits since the last
//! session are flagged stale, so the agent re-verifies them instead of trusting them.

use crate::db::{Result, meta_get, meta_set};
use rusqlite::{Connection, params};
use std::path::Path;
use std::process::Command;

pub(crate) fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Flag facts and relations sourced from files changed between the last recorded
/// HEAD and the current one. Only facts recorded before the newest commit are
/// flagged, so knowledge written after the change isn't marked stale.
///
/// Returns the number of newly flagged items.
pub fn refresh_staleness(conn: &Connection, root: &Path) -> Result<usize> {
    if !root.join(".git").exists() {
        return Ok(0);
    }
    let Some(head) = git(root, &["rev-parse", "HEAD"]) else {
        return Ok(0);
    };
    let last = meta_get(conn, "git_head");
    if last.as_deref() == Some(head.as_str()) {
        return Ok(0);
    }
    let mut flagged = 0;
    if let Some(last) = last {
        let range = format!("{last}..{head}");
        // `last` may be gone after a rebase or shallow fetch; then just re-anchor.
        if let Some(files) = git(root, &["diff", "--name-only", "--no-renames", &range]) {
            let commit_time: i64 = git(root, &["log", "-1", "--format=%ct", &head])
                .and_then(|s| s.parse().ok())
                .unwrap_or(i64::MAX);
            let tx = crate::db::write_tx(conn)?;
            {
                let mut obs = conn.prepare_cached(
                    "UPDATE observations SET stale = 1
                     WHERE source_path = ?1 AND valid_to IS NULL AND stale = 0 AND created_at <= ?2",
                )?;
                let mut edg = conn.prepare_cached(
                    "UPDATE edges SET stale = 1
                     WHERE source_path = ?1 AND valid_to IS NULL AND stale = 0 AND created_at <= ?2",
                )?;
                for f in files.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    flagged += obs.execute(params![f, commit_time])?;
                    flagged += edg.execute(params![f, commit_time])?;
                }
            }
            tx.commit()?;
        }
    }
    meta_set(conn, "git_head", &head)?;
    Ok(flagged)
}
