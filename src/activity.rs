//! The Activity feed: every change to memory, newest first. Entities created, facts
//! added, replaced or retired, links added or removed, read from the timestamps the
//! graph already keeps (nothing is logged separately).

use crate::db::Result;
use crate::store::Store;
use serde_json::{Value, json};
use std::collections::HashSet;

/// One page of events older than `before` (a cursor from the previous page), at most
/// `limit` long. `only` keeps events touching those entity ids.
pub fn activity(
    store: &Store,
    only: Option<&[String]>,
    before: Option<&str>,
    limit: usize,
) -> Result<Value> {
    // `k` breaks ties between events of the same second, so the cursor is exact.
    let mut stmt = store.conn.prepare_cached(
        "SELECT * FROM (
           SELECT created_at AS ts, printf('a%012d', rowid) AS k, 'entity' AS kind,
                  id AS node, NULL AS text, NULL AS old, NULL AS rel, NULL AS other
             FROM nodes
           UNION ALL
           SELECT o.created_at, printf('b%012d', o.id), 'fact', o.node_id, o.text,
                  (SELECT p.text FROM observations p WHERE p.superseded_by = o.id ORDER BY p.id DESC LIMIT 1),
                  NULL, NULL
             FROM observations o
           UNION ALL
           SELECT valid_to, printf('c%012d', id), 'retired', node_id, text, NULL, NULL, NULL
             FROM observations WHERE valid_to IS NOT NULL AND superseded_by IS NULL
           UNION ALL
           SELECT created_at, printf('d%012d', id), 'link', src, NULL, NULL, rel, dst FROM edges
           UNION ALL
           SELECT valid_to, printf('e%012d', id), 'unlink', src, NULL, NULL, rel, dst
             FROM edges WHERE valid_to IS NOT NULL
         )
         WHERE ?1 IS NULL OR ts < ?1 OR (ts = ?1 AND k < ?2)
         ORDER BY ts DESC, k DESC",
    )?;
    let (bts, bk) = match before.and_then(|b| b.split_once('.')) {
        Some((t, k)) => (t.parse::<i64>().ok(), Some(k.to_string())),
        None => (None, None),
    };
    let keep: Option<HashSet<&str>> = only.map(|ids| ids.iter().map(String::as_str).collect());
    let mut name = store
        .conn
        .prepare_cached("SELECT name, lower(type) FROM nodes WHERE id = ?1")?;
    let mut entity = |id: &str| -> Value {
        match name.query_row([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        }) {
            Ok((n, t)) => json!({"id": id, "name": n, "type": t}),
            Err(_) => json!({"id": id, "name": id, "type": "thing"}), // since forgotten
        }
    };
    let mut events: Vec<Value> = Vec::new();
    let mut more = false;
    let mut rows = stmt.query(rusqlite::params![bts, bk])?;
    while let Some(r) = rows.next()? {
        let (ts, k, kind, node): (i64, String, String, String) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        let other: Option<String> = r.get(7)?;
        if let Some(keep) = &keep
            && !keep.contains(node.as_str())
            && !other.as_deref().is_some_and(|o| keep.contains(o))
        {
            continue;
        }
        if events.len() == limit {
            more = true;
            break;
        }
        let mut e = json!({"ts": ts, "key": k, "kind": kind, "entity": entity(&node)});
        if let Some(t) = r.get::<_, Option<String>>(4)? {
            e["text"] = json!(t);
        }
        if let Some(t) = r.get::<_, Option<String>>(5)? {
            e["replaces"] = json!(t);
        }
        if let Some(rel) = r.get::<_, Option<String>>(6)? {
            e["rel"] = json!(rel);
        }
        if let Some(o) = other {
            e["other"] = entity(&o);
        }
        events.push(e);
    }
    // The next page starts after the last event shown.
    let next = events
        .last()
        .filter(|_| more)
        .map(|e| format!("{}.{}", e["ts"], e["key"].as_str().unwrap_or("")));
    Ok(json!({"events": events, "next": next}))
}
