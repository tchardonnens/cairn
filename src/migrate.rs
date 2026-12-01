//! Re-embed a graph with another model while the live vectors keep serving search.
//!
//! Shaped after the kazekit backfill framework: progress lives in a `backfill_status`
//! row, batches walk `fts` by rowid with a keyset cursor, each batch is idempotent
//! (upserts into `vecs_next`), and nothing the running daemon reads changes until
//! [`cutover`], one transaction that swaps the new vectors in. Rows written or edited
//! during the backfill are re-queued in `pending` at cutover, so the daemon (now on the
//! new model) embeds them as usual.

use crate::db::{Result, meta_set, write_tx};
use crate::embed::{EMBED_TEXT_VERSION, Embedder, embed_text};
use crate::vector::quantize;
use rusqlite::{Connection, OptionalExtension, params};

/// kazekit's `BackfillStatus` values (1 is pending, the column default).
pub const RUNNING: i64 = 2;
pub const COMPLETED: i64 = 3;
pub const FAILED: i64 = 4;
pub const CANCELLED: i64 = 5;
/// Ours: the new vectors are live.
pub const CUT_OVER: i64 = 6;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS backfill_status (
  name TEXT PRIMARY KEY,
  model TEXT NOT NULL,
  status INTEGER NOT NULL DEFAULT 1,
  cursor INTEGER NOT NULL DEFAULT 0,
  metrics_rows_processed INTEGER NOT NULL DEFAULT 0,
  metrics_batches_processed INTEGER NOT NULL DEFAULT 0,
  metrics_estimated_total_rows INTEGER,
  metrics_last_batch_duration_seconds REAL,
  metrics_completed_at INTEGER,
  metrics_last_error TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS vecs_next (
  rowid INTEGER PRIMARY KEY,
  text_hash TEXT NOT NULL,
  data BLOB NOT NULL,
  scale REAL NOT NULL
);";

#[derive(Debug, serde::Serialize)]
pub struct Batch {
    pub rows: usize,
    pub next_cursor: i64,
    pub done: bool,
    pub cancelled: bool,
}

fn hash(text: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, text.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Register a backfill (idempotent: an existing row is left as it is).
pub fn enqueue(conn: &Connection, name: &str, model_id: &str) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    let now = crate::util::now();
    let total: i64 = conn.query_row("SELECT count(*) FROM fts", [], |r| r.get(0))?;
    conn.execute(
        "INSERT OR IGNORE INTO backfill_status(name, model, metrics_estimated_total_rows, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4)",
        params![name, model_id, total, now],
    )?;
    Ok(())
}

pub fn status(conn: &Connection, name: &str) -> Result<Option<serde_json::Value>> {
    conn.execute_batch(SCHEMA)?;
    Ok(conn
        .query_row(
            "SELECT model, status, cursor, metrics_rows_processed, metrics_batches_processed,
                    metrics_estimated_total_rows, metrics_last_error FROM backfill_status WHERE name = ?1",
            [name],
            |r| {
                Ok(serde_json::json!({
                    "name": name, "model": r.get::<_, String>(0)?, "status": r.get::<_, i64>(1)?,
                    "cursor": r.get::<_, i64>(2)?, "rows_processed": r.get::<_, i64>(3)?,
                    "batches_processed": r.get::<_, i64>(4)?, "estimated_total_rows": r.get::<_, Option<i64>>(5)?,
                    "last_error": r.get::<_, Option<String>>(6)?,
                }))
            },
        )
        .optional()?)
}

/// Embed the next `limit` rows after `after` into `vecs_next`. Safe to retry: a batch
/// replayed after a crash rewrites the same rows.
pub fn batch(
    conn: &Connection,
    name: &str,
    e: &dyn Embedder,
    after: i64,
    limit: usize,
) -> Result<Batch> {
    let started = std::time::Instant::now();
    let (model, st): (String, i64) = conn
        .query_row(
            "SELECT model, status FROM backfill_status WHERE name = ?1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| format!("no backfill `{name}`: enqueue it first"))?;
    if model != e.id() {
        return Err(format!("backfill `{name}` is for {model}, not {}", e.id()).into());
    }
    if st == CANCELLED || st == CUT_OVER {
        return Ok(Batch {
            rows: 0,
            next_cursor: after,
            done: st == CUT_OVER,
            cancelled: st == CANCELLED,
        });
    }
    // Keyset over the rowid alone, so the SELECT stays an index range scan.
    let ids: Vec<i64> = conn
        .prepare_cached("SELECT rowid FROM fts WHERE rowid > ?1 ORDER BY rowid LIMIT ?2")?
        .query_map(params![after, limit as i64], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let mut rows = Vec::new();
    for id in &ids {
        if let Some(t) = embed_text(conn, *id)? {
            rows.push((*id, t));
        }
    }
    let texts: Vec<String> = rows.iter().map(|(_, t)| t.clone()).collect();
    // The model runs outside any transaction, so the daemon's writers never wait on it.
    let vecs = if texts.is_empty() {
        vec![]
    } else {
        e.embed(&texts)?
    };
    let next_cursor = ids.last().copied().unwrap_or(after);
    let done = ids.len() < limit;
    let tx = write_tx(conn)?;
    for ((id, text), v) in rows.iter().zip(&vecs) {
        let (q, scale) = quantize(v);
        let bytes: Vec<u8> = q.iter().map(|x| *x as u8).collect();
        tx.execute(
            "INSERT OR REPLACE INTO vecs_next(rowid, text_hash, data, scale) VALUES (?1, ?2, ?3, ?4)",
            params![id, hash(text), bytes, scale],
        )?;
    }
    tx.execute(
        "UPDATE backfill_status SET status = ?2, cursor = ?3,
           metrics_rows_processed = metrics_rows_processed + ?4,
           metrics_batches_processed = metrics_batches_processed + 1,
           metrics_last_batch_duration_seconds = ?5,
           metrics_completed_at = CASE WHEN ?2 = ?7 THEN ?6 END, updated_at = ?6
         WHERE name = ?1",
        params![
            name,
            if done { COMPLETED } else { RUNNING },
            next_cursor,
            rows.len() as i64,
            started.elapsed().as_secs_f64(),
            crate::util::now(),
            COMPLETED
        ],
    )?;
    tx.commit()?;
    Ok(Batch {
        rows: rows.len(),
        next_cursor,
        done,
        cancelled: false,
    })
}

pub fn mark_failed(conn: &Connection, name: &str, error: &str) -> Result<()> {
    conn.execute(
        "UPDATE backfill_status SET status = ?2, metrics_last_error = ?3, updated_at = ?4 WHERE name = ?1",
        params![name, FAILED, error, crate::util::now()],
    )?;
    Ok(())
}

/// Swap `vecs_next` in, in one transaction. Rows added or edited since they were
/// backfilled go to `pending`. Stop every process serving this graph with the old
/// model first: it would see the new `embed_model` and drop the vectors again.
/// Returns how many rows were re-queued.
pub fn cutover(conn: &Connection, name: &str) -> Result<usize> {
    let (model, st): (String, i64) = conn.query_row(
        "SELECT model, status FROM backfill_status WHERE name = ?1",
        [name],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if st == CUT_OVER {
        return Ok(0);
    }
    if st != COMPLETED {
        return Err(format!("backfill `{name}` is not completed (status {st})").into());
    }
    let tx = write_tx(conn)?;
    let ids: Vec<i64> = tx
        .prepare("SELECT rowid FROM fts")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let seq: i64 = tx.query_row("SELECT coalesce(max(seq), 0) + 1 FROM vecs", [], |r| {
        r.get(0)
    })?;
    tx.execute("DELETE FROM vecs", [])?;
    tx.execute("DELETE FROM pending", [])?;
    let mut requeued = 0;
    for id in ids {
        let Some(text) = embed_text(&tx, id)? else {
            continue;
        };
        let fresh: bool = tx
            .query_row(
                "SELECT text_hash = ?2 FROM vecs_next WHERE rowid = ?1",
                params![id, hash(&text)],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if fresh {
            tx.execute(
                "INSERT INTO vecs(rowid, seq, data, scale) SELECT rowid, ?2, data, scale FROM vecs_next WHERE rowid = ?1",
                params![id, seq],
            )?;
        } else {
            tx.execute("INSERT INTO pending(rowid) VALUES (?1)", [id])?;
            requeued += 1;
        }
    }
    meta_set(&tx, "embed_model", &model)?;
    meta_set(&tx, "embed_text_version", EMBED_TEXT_VERSION)?;
    tx.execute("DELETE FROM vecs_next", [])?;
    tx.execute(
        "UPDATE backfill_status SET status = ?2, updated_at = ?3 WHERE name = ?1",
        params![name, CUT_OVER, crate::util::now()],
    )?;
    tx.commit()?;
    Ok(requeued)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::Hash;
    use crate::store::{RememberIn, Store};

    #[test]
    fn backfill_then_cutover_keeps_live_vectors_until_swap() {
        let mut s = Store::new(crate::db::open_in_memory().unwrap(), ".".into()).with_embedder(
            crate::embed::EmbedHandle::ready(std::sync::Arc::new(Hash::new(8))),
        );
        let input: RememberIn = serde_json::from_value(serde_json::json!({
            "entities": [{"id": "svc:a", "name": "A"}, {"id": "svc:b", "name": "B"}],
            "observations": [{"entity": "svc:a", "text": "uses redis"}, {"entity": "svc:b", "text": "uses kafka"}]
        }))
        .unwrap();
        s.remember(&input).unwrap();
        s.embed_pending().unwrap();
        let live = |c: &Connection| {
            c.query_row("SELECT count(*), max(length(data)) FROM vecs", [], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .unwrap()
        };
        let before = live(&s.conn);
        assert_eq!(before.1, 8);

        let next = Hash::new(16);
        enqueue(&s.conn, "m", next.id()).unwrap();
        let mut cursor = 0;
        loop {
            let b = batch(&s.conn, "m", &next, cursor, 2).unwrap();
            cursor = b.next_cursor;
            if b.done {
                break;
            }
        }
        assert_eq!(
            live(&s.conn),
            before,
            "live vectors untouched before cutover"
        );
        // A replayed batch is harmless.
        batch(&s.conn, "m", &next, 0, 2).unwrap();
        assert!(
            cutover(&s.conn, "m").is_err(),
            "a replay reopened the backfill"
        );
        while !batch(&s.conn, "m", &next, cursor, 2).unwrap().done {}

        // Edited during the backfill: re-queued, not swapped in stale.
        s.conn
            .execute(
                "UPDATE nodes SET summary = 'changed' WHERE id = 'svc:a'",
                [],
            )
            .unwrap();
        s.reindex_node("svc:a", true).unwrap();
        let requeued = cutover(&s.conn, "m").unwrap();
        assert_eq!(requeued, 2, "entity and contextual observation changed");
        let (n, width) = live(&s.conn);
        assert_eq!(width, 16);
        assert_eq!(
            n + requeued as i64,
            s.conn
                .query_row("SELECT count(*) FROM fts", [], |r| r.get::<_, i64>(0))
                .unwrap()
        );
        assert_eq!(
            crate::db::meta_get(&s.conn, "embed_model").as_deref(),
            Some(next.id())
        );
        assert_eq!(
            crate::db::meta_get(&s.conn, "embed_text_version").as_deref(),
            Some(EMBED_TEXT_VERSION)
        );
        let before_ensure = (
            live(&s.conn),
            s.conn
                .query_row("SELECT count(*) FROM pending", [], |r| r.get::<_, i64>(0))
                .unwrap(),
        );
        crate::embed::ensure_model(&s.conn, &next).unwrap();
        assert_eq!(
            (
                live(&s.conn),
                s.conn
                    .query_row("SELECT count(*) FROM pending", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
            ),
            before_ensure,
            "ensure_model keeps cutover vectors"
        );
        assert_eq!(cutover(&s.conn, "m").unwrap(), 0, "idempotent");
    }
}
