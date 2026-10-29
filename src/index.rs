//! The single place where searchable text enters or leaves the graph.
//!
//! Every searchable row (an entity description or a fact) has one rowid in the FTS
//! scheme: `2 * nodes.rowid` for entities, `2 * observations.id + 1` for facts. Setting
//! or clearing a row's text here keeps all four search structures consistent:
//! keyword index (`fts`), substring index (`tri`), typo vocabulary (`vocab`), and the
//! embedding queue (`pending` / `vecs`).

use crate::db::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// Lowercased words worth typo-correcting: 3 to 32 chars, containing a letter, unique.
pub fn words(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in body.split(|c: char| !c.is_alphanumeric()) {
        let n = raw.chars().count();
        if !(3..=32).contains(&n) || !raw.chars().any(char::is_alphabetic) {
            continue;
        }
        let w = raw.to_lowercase();
        if !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

/// Set (`Some`) or clear (`None`) the searchable text of `rowid`.
/// Returns true when a previous version existed (its embedding was dropped).
pub fn index_row(conn: &Connection, rowid: i64, body: Option<&str>) -> Result<bool> {
    let old: Option<String> = conn
        .prepare_cached("SELECT body FROM fts WHERE rowid = ?1")?
        .query_row([rowid], |r| r.get(0))
        .optional()?;
    if old.as_deref() == body {
        return Ok(false); // unchanged: keep the existing embedding
    }
    let existed = old.is_some();
    if let Some(old) = old {
        for w in words(&old) {
            vocab_dec(conn, &w)?;
        }
        for table in ["fts", "tri", "vecs", "pending"] {
            conn.prepare_cached(&format!("DELETE FROM {table} WHERE rowid = ?1"))?
                .execute([rowid])?;
        }
    }
    if let Some(body) = body {
        conn.prepare_cached("INSERT INTO fts(rowid, body) VALUES (?1, ?2)")?
            .execute(params![rowid, body])?;
        conn.prepare_cached("INSERT INTO tri(rowid, body) VALUES (?1, ?2)")?
            .execute(params![rowid, body])?;
        for w in words(body) {
            vocab_inc(conn, &w)?;
        }
        conn.prepare_cached("INSERT OR IGNORE INTO pending(rowid) VALUES (?1)")?
            .execute([rowid])?;
    }
    Ok(existed)
}

fn vocab_inc(conn: &Connection, term: &str) -> Result<()> {
    let (id, df): (i64, i64) = conn
        .prepare_cached(
            "INSERT INTO vocab(term, df) VALUES (?1, 1)
             ON CONFLICT(term) DO UPDATE SET df = df + 1 RETURNING id, df",
        )?
        .query_row([term], |r| Ok((r.get(0)?, r.get(1)?)))?;
    if df == 1 {
        conn.prepare_cached("INSERT INTO vocab_tri(rowid, term) VALUES (?1, ?2)")?
            .execute(params![id, term])?;
    }
    Ok(())
}

fn vocab_dec(conn: &Connection, term: &str) -> Result<()> {
    let row: Option<(i64, i64)> = conn
        .prepare_cached("UPDATE vocab SET df = df - 1 WHERE term = ?1 RETURNING id, df")?
        .query_row([term], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((id, _)) = row.filter(|(_, df)| *df <= 0) {
        conn.prepare_cached("DELETE FROM vocab WHERE id = ?1")?
            .execute([id])?;
        conn.prepare_cached("DELETE FROM vocab_tri WHERE rowid = ?1")?
            .execute([id])?;
    }
    Ok(())
}

/// Document frequency of a word (0 when the graph never uses it).
pub fn df(conn: &Connection, term: &str) -> Result<i64> {
    Ok(conn
        .prepare_cached("SELECT df FROM vocab WHERE term = ?1")?
        .query_row([term], |r| r.get(0))
        .optional()?
        .unwrap_or(0))
}

/// Migration from schema v1: derive the substring index, vocabulary and embedding
/// queue from the existing keyword index.
pub fn backfill(conn: &Connection) -> Result<()> {
    let rows: Vec<(i64, String)> = conn
        .prepare("SELECT rowid, body FROM fts")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    for (rowid, body) in rows {
        conn.execute(
            "INSERT INTO tri(rowid, body) VALUES (?1, ?2)",
            params![rowid, body],
        )?;
        for w in words(&body) {
            vocab_inc(conn, &w)?;
        }
        conn.execute("INSERT OR IGNORE INTO pending(rowid) VALUES (?1)", [rowid])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_filtered_and_unique() {
        assert_eq!(
            words("Auth: auth tokens, v2 & 429 rotate_on_use"),
            ["auth", "tokens", "rotate", "use"]
        );
    }
}
