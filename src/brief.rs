//! The session brief: a token-budgeted summary of the most useful knowledge,
//! injected into context at session start so the agent begins warm.

use crate::db::Result;
use crate::store::Store;
use crate::util::{est_tokens, now};
use rusqlite::params;
use std::fmt::Write as _;

pub const DEFAULT_BUDGET_TOKENS: usize = 2000;

struct Cand {
    id: String,
    name: String,
    kind: String,
    summary: Option<String>,
    pinned: bool,
    access: i64,
    updated: i64,
    degree: i64,
}

impl Cand {
    /// Pinned first, then a blend of usage, recency (14-day half-life) and connectivity.
    fn score(&self, t: i64) -> f64 {
        let age_days = ((t - self.updated).max(0) as f64) / 86_400.0;
        let recency = 0.5f64.powf(age_days / 14.0);
        (if self.pinned { 1000.0 } else { 0.0 })
            + 2.0 * (1.0 + self.access as f64).ln()
            + 3.0 * recency
            + 1.0 * (1.0 + self.degree as f64).ln()
    }
}

pub fn brief(store: &Store, budget_tokens: usize) -> Result<String> {
    let conn = &store.conn;
    let st = store.stats()?;
    let budget = budget_tokens.clamp(300, 20_000) * 4;
    let mut out = String::new();

    if st.nodes == 0 {
        out.push_str(
            "# Project memory (cairn)\nThe knowledge graph for this project is empty. As you learn durable facts \
             (architecture, decisions, conventions, gotchas, where things live), save them with `remember` in one \
             batched call so future sessions start with them.\n",
        );
        return Ok(out);
    }

    let _ = writeln!(
        out,
        "# Project memory (cairn): {} entities, {} facts, {} relations\n\
         Cached from earlier sessions: prefer it over re-deriving. `recall` gives detail on anything here or not shown; \
         `remember` saves new findings (batch them); `supersede` a fact (#id) when it changes.",
        st.nodes, st.observations, st.edges
    );

    // Stale facts first: they are the ones most likely to mislead.
    if st.stale > 0 {
        let mut stmt = conn.prepare_cached(
            "SELECT o.id, o.node_id, o.text, o.source_path FROM observations o INDEXED BY obs_stale
             WHERE o.valid_to IS NULL AND o.stale = 1 ORDER BY o.created_at DESC LIMIT 8",
        )?;
        let rows: Vec<(i64, String, String, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let _ = writeln!(
            out,
            "\n⚠ {} facts may be stale (their source changed). Verify before relying on them, then re-save it with `remember` (still true) or `supersede` it:",
            st.stale
        );
        for (id, node, text, path) in rows {
            let _ = writeln!(
                out,
                "- #{id} `{node}`: {text}{}",
                path.map(|p| format!(" ({p})")).unwrap_or_default()
            );
        }
    }

    // What needs doing, so a session can offer to pick it up.
    if let Ok(items) = crate::attention::items(store)
        && !items.is_empty()
    {
        let _ = writeln!(
            out,
            "\n## Needs attention ({}; `next` lists them with prompts)",
            items.len()
        );
        for i in items.iter().take(5) {
            let _ = writeln!(
                out,
                "- {} · {} `{}`: {}",
                i.label,
                i.name,
                i.entity,
                i.reason.chars().take(160).collect::<String>()
            );
        }
    }

    // Candidate set stays bounded however large the graph gets.
    let mut stmt = conn.prepare_cached(
        "SELECT id, name, type, summary, pinned, access_count, updated_at,
                (SELECT count(*) FROM edges WHERE src = n.id AND valid_to IS NULL)
              + (SELECT count(*) FROM edges WHERE dst = n.id AND valid_to IS NULL)
         FROM nodes n WHERE n.rowid IN (
           SELECT rowid FROM (SELECT rowid FROM nodes WHERE pinned = 1)
           UNION SELECT rowid FROM (SELECT rowid FROM nodes ORDER BY updated_at DESC LIMIT 300)
           UNION SELECT rowid FROM (SELECT rowid FROM nodes ORDER BY access_count DESC LIMIT 300))",
    )?;
    let mut cands: Vec<Cand> = stmt
        .query_map([], |r| {
            Ok(Cand {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                summary: r.get(3)?,
                pinned: r.get::<_, i64>(4)? != 0,
                access: r.get(5)?,
                updated: r.get(6)?,
                degree: r.get(7)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    let t = now();
    cands.sort_by(|a, b| b.score(t).total_cmp(&a.score(t)));

    out.push_str("\n## Key entities\n");
    let mut facts = conn.prepare_cached(
        "SELECT id, text, stale FROM observations WHERE node_id = ?1 AND valid_to IS NULL
         ORDER BY created_at DESC LIMIT ?2",
    )?;
    let mut rels = conn.prepare_cached(
        "SELECT rel, dst FROM edges WHERE src = ?1 AND valid_to IS NULL ORDER BY created_at DESC LIMIT 5",
    )?;
    let mut shown = 0usize;
    for (i, c) in cands.iter().enumerate() {
        // Top entities get more facts; the tail is a one-line index.
        let n_facts: i64 = if c.pinned || i < 5 {
            4
        } else if i < 15 {
            2
        } else {
            0
        };
        let mut block = if c.name == c.id {
            format!("- `{}` ({})", c.id, c.kind)
        } else {
            format!("- **{}** `{}` ({})", c.name, c.id, c.kind)
        };
        if let Some(s) = c.summary.as_deref().filter(|s| !s.is_empty()) {
            let _ = write!(block, ": {s}");
        }
        block.push('\n');
        if n_facts > 0 {
            let fs: Vec<(i64, String, bool)> = facts
                .query_map(params![c.id, n_facts], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))
                })?
                .collect::<std::result::Result<_, _>>()?;
            for (id, text, stale) in fs {
                let _ = writeln!(block, "  - {text} (#{id}){}", if stale { " ⚠" } else { "" });
            }
            let rs: Vec<(String, String)> = rels
                .query_map([&c.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            if !rs.is_empty() {
                let joined: Vec<String> = rs.iter().map(|(r, d)| format!("{r} `{d}`")).collect();
                let _ = writeln!(block, "  ↳ {}", joined.join(", "));
            }
        }
        if out.len() + block.len() > budget {
            break;
        }
        out.push_str(&block);
        shown += 1;
    }
    let hidden = st.nodes as usize - shown;
    if hidden > 0 {
        let _ = writeln!(
            out,
            "(+{hidden} more entities: `recall` a topic to load them)"
        );
    }
    let _ = write!(out, "[brief ~{} tokens]", est_tokens(out.len()));
    Ok(out)
}

/// Only the stale-facts warning, or `None` when nothing is stale.
pub fn stale_notice(store: &Store) -> Result<Option<String>> {
    let st = store.stats()?;
    if st.stale == 0 {
        return Ok(None);
    }
    let mut stmt = store.conn.prepare_cached(
        "SELECT o.id, o.node_id, o.text, o.source_path FROM observations o INDEXED BY obs_stale
         WHERE o.valid_to IS NULL AND o.stale = 1 ORDER BY o.created_at DESC LIMIT 8",
    )?;
    let rows: Vec<(i64, String, String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out = format!(
        "cairn: {} remembered facts may be stale (their source files changed). Verify before relying on them, then re-save it with `remember` (still true) or `supersede` it:\n",
        st.stale
    );
    for (id, node, text, path) in rows {
        let _ = writeln!(
            out,
            "- #{id} `{node}`: {text}{}",
            path.map(|p| format!(" ({p})")).unwrap_or_default()
        );
    }
    Ok(Some(out))
}
