//! Backups: consistent snapshots of a graph, taken only when memory changed.
//!
//! - **When:** the MCP server checks every few minutes and snapshots once the
//!   interval (default 1 hour) has passed *and* the write counter moved. Every change
//!   to the graph goes through some cairn process, so no separate daemon is needed:
//!   nothing can change while no cairn process runs.
//! - **How:** `VACUUM INTO`, SQLite's own online copy: consistent while agents write,
//!   compacted, including the WAL. A plain file copy of a WAL database is not.
//! - **Which:** the write counter (see `db::SCHEMA_V3`) counts changes to entities,
//!   aliases, facts and relations. Recalls and embeddings don't count.
//! - **Kept:** the newest 24 snapshots, plus the newest of each of the last 7 days and
//!   of the last 4 weeks.
//! - **History (optional):** with `CAIRN_BACKUP_GIT=<dir>`, each backup also writes a
//!   readable JSONL export of the graph to that git repository and commits it if it
//!   changed (and pushes, when the repository has a remote).

use crate::db::{Result, meta_get, meta_set};
use crate::util::now;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const KEEP_RECENT: usize = 24;
const KEEP_DAILY: usize = 7;
const KEEP_WEEKLY: usize = 4;
/// How often a running server checks whether a backup is due.
const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(300);

pub struct Settings {
    /// Root folder; each graph gets a subfolder.
    pub dir: PathBuf,
    /// Minimum seconds between automatic snapshots.
    pub every: i64,
    /// Git repository for JSONL history, if any.
    pub git: Option<PathBuf>,
}

fn env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && !v.contains("${"))
}

/// `90`, `90s`, `30m`, `1h`, `1d` -> seconds.
pub fn parse_interval(s: &str) -> Option<i64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last()? {
        's' => (&s[..s.len() - 1], 1),
        'm' => (&s[..s.len() - 1], 60),
        'h' => (&s[..s.len() - 1], 3600),
        'd' => (&s[..s.len() - 1], 86400),
        _ => (s, 1),
    };
    num.trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0)
        .map(|n| n * mult)
}

impl Settings {
    /// From the environment: `CAIRN_BACKUP` (`off` disables automatic backups),
    /// `CAIRN_BACKUP_DIR`, `CAIRN_BACKUP_EVERY`, `CAIRN_BACKUP_GIT`.
    pub fn from_env() -> Self {
        Self {
            dir: env("CAIRN_BACKUP_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| crate::db::data_dir().join("backups")),
            every: env("CAIRN_BACKUP_EVERY")
                .and_then(|v| parse_interval(&v))
                .unwrap_or(3600),
            git: env("CAIRN_BACKUP_GIT").map(PathBuf::from),
        }
    }

    /// Whether running servers should back this graph up on their own. Off with
    /// `CAIRN_BACKUP=off`, and for scratch graphs under the temp directory (test runs)
    /// unless a backup folder was chosen explicitly.
    pub fn automatic_for(db_path: &Path) -> bool {
        if env("CAIRN_BACKUP")
            .is_some_and(|v| matches!(v.to_lowercase().as_str(), "off" | "0" | "false" | "no"))
        {
            return false;
        }
        env("CAIRN_BACKUP_DIR").is_some() || !db_path.starts_with(std::env::temp_dir())
    }
}

/// Where one graph's snapshots go: `<dir>/<name>-<8 hex of the db path>`, so two
/// projects with the same folder name never share a folder.
pub fn folder(settings: &Settings, db_path: &Path, _root: &Path) -> PathBuf {
    settings.dir.join(slug(db_path))
}

/// Named from the graph's own path, never from where the process runs: one graph opened
/// from different directories must keep a single folder, pruned once.
fn slug(db_path: &Path) -> String {
    let name = if db_path == crate::db::global_db() {
        "global".to_string()
    } else {
        // `<project>/.cairn/graph.db` -> `<project>`; any other file -> its stem.
        let dir = db_path.parent();
        let named = match dir {
            Some(d) if d.file_name().is_some_and(|n| n == ".cairn") => {
                d.parent().and_then(Path::file_name)
            }
            _ => db_path.file_stem(),
        };
        named
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "graph".into())
    };
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let mut h: u32 = 2166136261;
    for b in db_path.to_string_lossy().bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    format!("{clean}-{h:08x}")
}

/// The write counter: moves on every change to what memory says.
pub fn write_seq(conn: &Connection) -> i64 {
    meta_get(conn, "write_seq")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Saved(PathBuf),
    /// Nothing changed since the last snapshot.
    Unchanged,
    /// The last snapshot is more recent than the interval.
    NotDue,
}

/// Snapshot the graph if due and changed (or always, with `force`).
pub fn run(
    conn: &Connection,
    db_path: &Path,
    root: &Path,
    s: &Settings,
    force: bool,
) -> Result<Outcome> {
    let dir = folder(s, db_path, root);
    let latest = list(&dir).into_iter().next();
    // Claim the slot under the write lock, so two servers on one graph don't both save.
    let tx = crate::db::write_tx(conn)?;
    let seq = write_seq(conn);
    let saved_seq: Option<i64> = meta_get(conn, "backup_seq").and_then(|v| v.parse().ok());
    let last_at: i64 = meta_get(conn, "backup_at")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if !force {
        if now() - last_at < s.every {
            return Ok(Outcome::NotDue);
        }
        if saved_seq == Some(seq) && latest.is_some() {
            return Ok(Outcome::Unchanged);
        }
    }
    meta_set(conn, "backup_at", &now().to_string())?;
    tx.commit()?;

    std::fs::create_dir_all(&dir)?;
    let t = now();
    let mut path = dir.join(format!("graph-{}.db", stamp(t)));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = dir.join(format!("graph-{}-{n}.db", stamp(t)));
    }
    let part = path.with_extension("db.part");
    let _ = std::fs::remove_file(&part);
    conn.execute("VACUUM INTO ?1", [part.to_string_lossy()])?;
    std::fs::rename(&part, &path)?;
    meta_set(conn, "backup_seq", &seq.to_string())?;
    prune(&dir)?;
    if let Some(repo) = &s.git
        && let Err(e) = commit_export(conn, repo, &slug(db_path))
    {
        crate::log(format_args!(
            "backup history in {} failed: {e}",
            repo.display()
        ));
    }
    Ok(Outcome::Saved(path))
}

/// A portable copy of the graph: a zip with `graph.db` (a consistent snapshot that
/// `cairn backup restore` accepts) and `graph.jsonl` (the readable export).
pub fn export_zip(conn: &Connection, out: &Path) -> Result<usize> {
    let tmp = std::env::temp_dir().join(format!("cairn-export-{}-{}", std::process::id(), now()));
    std::fs::create_dir_all(&tmp)?;
    let res = (|| -> Result<usize> {
        conn.execute("VACUUM INTO ?1", [tmp.join("graph.db").to_string_lossy()])?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(tmp.join("graph.jsonl"))?);
        let n = export(conn, &mut f)?;
        std::io::Write::flush(&mut f)?;
        let out = std::path::absolute(out)?;
        let _ = std::fs::remove_file(&out); // zip would add to an existing archive
        let ok = Command::new("zip")
            .args(["-q", "-X"])
            .arg(&out)
            .args(["graph.db", "graph.jsonl"])
            .current_dir(&tmp)
            .status()?
            .success();
        if !ok {
            return Err(format!("zip failed writing {}", out.display()).into());
        }
        Ok(n)
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    res
}

/// Snapshots in a folder, newest first: `(path, unix time, bytes)`.
pub fn list(dir: &Path) -> Vec<(PathBuf, i64, u64)> {
    let mut out: Vec<(PathBuf, i64, u64)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_str()?.to_string();
            let t = parse_stamp(name.strip_prefix("graph-")?.strip_suffix(".db")?)?;
            Some((p, t, e.metadata().ok()?.len()))
        })
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    out
}

/// Which snapshot times to keep: newest `KEEP_RECENT`, plus the newest per day for the
/// last `KEEP_DAILY` days and per week for the last `KEEP_WEEKLY` weeks that have one.
pub fn keep(times_newest_first: &[i64]) -> HashSet<usize> {
    let mut keep: HashSet<usize> = (0..times_newest_first.len().min(KEEP_RECENT)).collect();
    let mut days = Vec::new();
    let mut weeks = Vec::new();
    for (i, t) in times_newest_first.iter().enumerate() {
        let day = t.div_euclid(86400);
        let week = (day + 3).div_euclid(7); // weeks start on Monday (1970-01-01 was a Thursday)
        if !days.contains(&day) && days.len() < KEEP_DAILY {
            days.push(day);
            keep.insert(i);
        }
        if !weeks.contains(&week) && weeks.len() < KEEP_WEEKLY {
            weeks.push(week);
            keep.insert(i);
        }
    }
    keep
}

fn prune(dir: &Path) -> Result<()> {
    let all = list(dir);
    let times: Vec<i64> = all.iter().map(|(_, t, _)| *t).collect();
    let keep = keep(&times);
    for (i, (p, _, _)) in all.iter().enumerate() {
        if !keep.contains(&i) {
            std::fs::remove_file(p)?;
        }
    }
    Ok(())
}

/// Replace the live graph's content with a snapshot's, in place. The current content
/// is snapshotted first, so a restore can itself be undone.
pub fn restore(
    conn: &mut Connection,
    db_path: &Path,
    root: &Path,
    s: &Settings,
    from: &Path,
) -> Result<PathBuf> {
    let src = Connection::open_with_flags(from, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let ok: String = src.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if ok != "ok" {
        return Err(format!("{} failed its integrity check: {ok}", from.display()).into());
    }
    src.query_row("SELECT count(*) FROM nodes", [], |r| r.get::<_, i64>(0))
        .map_err(|_| format!("{} is not a cairn graph", from.display()))?;
    let before = match run(conn, db_path, root, s, true)? {
        Outcome::Saved(p) => p,
        _ => unreachable!("forced backups always save"),
    };
    {
        let backup = rusqlite::backup::Backup::new(&src, conn)?;
        backup.run_to_completion(256, std::time::Duration::from_millis(5), None)?;
    }
    // Restored content is a change in its own right: let the next backup see it.
    conn.execute(
        "UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'write_seq'",
        [],
    )?;
    meta_set(conn, "backup_seq", "-1")?;
    Ok(before)
}

/// Check every few minutes, on a thread with its own connection, and back up when due.
pub fn spawn_automatic(db_path: PathBuf, root: PathBuf) {
    if !Settings::automatic_for(&db_path) {
        return;
    }
    std::thread::spawn(move || {
        let settings = Settings::from_env();
        let Ok(conn) = crate::db::open(&db_path) else {
            return;
        };
        loop {
            match run(&conn, &db_path, &root, &settings, false) {
                Ok(Outcome::Saved(p)) => crate::log(format_args!("backed up to {}", p.display())),
                Ok(_) => {}
                Err(e) => crate::log(format_args!("backup failed: {e}")),
            }
            std::thread::sleep(CHECK_EVERY);
        }
    });
}

// ---------------------------------------------------------------- readable export

/// The graph as JSON lines, in a stable order: entities, then facts, then relations,
/// each by id. Current and superseded rows alike, so history survives. Access
/// statistics, embeddings and indexes are left out: they are derived or noisy.
pub fn export(conn: &Connection, out: &mut dyn std::io::Write) -> Result<usize> {
    let mut n = 0;
    let mut aliases =
        conn.prepare_cached("SELECT alias FROM aliases WHERE node_id = ?1 ORDER BY alias")?;
    let mut stmt = conn.prepare_cached(
        "SELECT id, name, type, summary, pinned, created_at, updated_at FROM nodes ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, i64>(4)? != 0,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
        ))
    })?;
    for row in rows {
        let (id, name, ty, summary, pinned, created, updated) = row?;
        let al: Vec<String> = aliases
            .query_map([&id], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        line(
            out,
            json!({"kind": "entity", "id": id, "name": name, "type": ty, "summary": summary,
                         "aliases": al, "pinned": pinned, "created_at": created, "updated_at": updated}),
        )?;
        n += 1;
    }
    let mut stmt = conn.prepare_cached(
        "SELECT id, node_id, text, source, created_at, valid_to, superseded_by, stale FROM observations ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(
            json!({"kind": "fact", "id": r.get::<_, i64>(0)?, "entity": r.get::<_, String>(1)?,
                  "text": r.get::<_, String>(2)?, "source": r.get::<_, Option<String>>(3)?,
                  "created_at": r.get::<_, i64>(4)?, "valid_to": r.get::<_, Option<i64>>(5)?,
                  "superseded_by": r.get::<_, Option<i64>>(6)?, "stale": r.get::<_, i64>(7)? != 0}),
        )
    })?;
    for row in rows {
        line(out, row?)?;
        n += 1;
    }
    let mut stmt = conn.prepare_cached(
        "SELECT id, src, rel, dst, source, created_at, valid_to, stale FROM edges ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(
            json!({"kind": "relation", "id": r.get::<_, i64>(0)?, "from": r.get::<_, String>(1)?,
                  "rel": r.get::<_, String>(2)?, "to": r.get::<_, String>(3)?,
                  "source": r.get::<_, Option<String>>(4)?, "created_at": r.get::<_, i64>(5)?,
                  "valid_to": r.get::<_, Option<i64>>(6)?, "stale": r.get::<_, i64>(7)? != 0}),
        )
    })?;
    for row in rows {
        line(out, row?)?;
        n += 1;
    }
    Ok(n)
}

fn line(out: &mut dyn std::io::Write, v: Value) -> Result<()> {
    serde_json::to_writer(&mut *out, &v)?;
    out.write_all(b"\n")?;
    Ok(())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo);
    // Work even where no git identity is configured.
    let has_identity = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["config", "user.email"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_identity {
        cmd.args(["-c", "user.name=cairn", "-c", "user.email=cairn@localhost"]);
    }
    let out = cmd.args(args).output()?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Write `<repo>/<name>.jsonl` and commit it if it changed; push if there's a remote.
/// Returns whether a commit was made.
pub fn commit_export(conn: &Connection, repo: &Path, name: &str) -> Result<bool> {
    std::fs::create_dir_all(repo)?;
    if !repo.join(".git").exists() {
        git(repo, &["init", "-q"])?;
    }
    let file = format!("{name}.jsonl");
    let mut buf = Vec::new();
    export(conn, &mut buf)?;
    std::fs::write(repo.join(&file), buf)?;
    git(repo, &["add", "--", &file])?;
    if git(repo, &["status", "--porcelain", "--", &file])?.is_empty() {
        return Ok(false);
    }
    git(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("cairn: {name} at {}", stamp(now())),
            "--",
            &file,
        ],
    )?;
    if !git(repo, &["remote"])?.is_empty() {
        let _ = git(repo, &["push", "-q"]);
    }
    Ok(true)
}

// ---------------------------------------------------------------- time stamps

/// Unix seconds -> `20261029T143700Z`.
pub fn stamp(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86400), t.rem_euclid(86400));
    let (y, m, d) = civil(days);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn parse_stamp(s: &str) -> Option<i64> {
    let s = s.split('-').next()?; // drop a `-2` collision suffix
    if s.len() != 16 || &s[8..9] != "T" || !s.ends_with('Z') {
        return None;
    }
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let days = days_from_civil(n(0, 4)?, n(4, 6)?, n(6, 8)?);
    Some(days * 86400 + n(9, 11)? * 3600 + n(11, 13)? * 60 + n(13, 15)?)
}

/// `2026-11-02` for a Unix time (UTC).
pub fn day_string(t: i64) -> String {
    let (y, m, d) = civil(t.div_euclid(86400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 -> (year, month, day). Howard Hinnant's algorithm.
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_round_trip() {
        assert_eq!(stamp(0), "19700101T000000Z");
        assert_eq!(stamp(1793284620), "20261029T143700Z");
        for t in [0, 951782400, 1793284620, 4102444799] {
            assert_eq!(parse_stamp(&stamp(t)), Some(t));
        }
        assert_eq!(parse_stamp("20261029T143700Z-2"), Some(1793284620));
        assert_eq!(parse_stamp("nonsense"), None);
    }

    #[test]
    fn intervals() {
        assert_eq!(parse_interval("1h"), Some(3600));
        assert_eq!(parse_interval("30m"), Some(1800));
        assert_eq!(parse_interval("90"), Some(90));
        assert_eq!(parse_interval("2d"), Some(172800));
        assert_eq!(parse_interval("soon"), None);
    }

    #[test]
    fn retention_keeps_recent_daily_and_weekly() {
        // One snapshot an hour for 60 days, newest first.
        let newest = 1793284620;
        let times: Vec<i64> = (0..60 * 24).map(|i| newest - i * 3600).collect();
        let k = keep(&times);
        assert!((0..24).all(|i| k.contains(&i)), "the last 24 hours");
        let days: HashSet<i64> = k.iter().map(|i| times[*i].div_euclid(86400)).collect();
        assert!(days.len() >= 7);
        let oldest = k.iter().map(|i| times[*i]).min().unwrap();
        assert!(
            newest - oldest >= 14 * 86400,
            "reaches back into the 4th week"
        );
        assert!(k.len() <= 24 + 7 + 4);
        // Sparse history: everything is kept.
        assert_eq!(keep(&[newest, newest - 86400 * 30]).len(), 2);
    }
}
