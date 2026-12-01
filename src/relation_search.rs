//! Direction-aware retrieval for queries that name a relation and one endpoint.
//!
//! This is deliberately separate from hybrid text search: callers can fuse these
//! candidates later without making ordinary free-text queries traverse the graph.

use crate::db::Result;
use crate::store::Store;
use std::collections::HashSet;

/// The stored edge direction relative to the entity named in the query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The named entity is `edges.src`; the candidate is `edges.dst`.
    Outgoing,
    /// The named entity is `edges.dst`; the candidate is `edges.src`.
    Incoming,
}

/// One relation-backed entity candidate and the live facts available for rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub entity_id: String,
    pub fact_ids: Vec<i64>,
    pub edge_id: i64,
    pub relation: String,
    pub anchor_id: String,
    pub direction: Direction,
    pub score: u16,
}

struct Word {
    stem: String,
    start: usize,
    end: usize,
}

struct RelationMatch {
    relation: String,
    start: usize,
    end: usize,
    score: u16,
    active_inverse: bool,
}

/// Return graph candidates only when the query names a relation already present in
/// the graph and exactly one resolvable endpoint.
pub fn search(store: &Store, query: &str, limit: usize) -> Result<Vec<Candidate>> {
    if query.trim().is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let query_words = words(query);
    if query_words.is_empty() {
        return Ok(Vec::new());
    }

    let relations: Vec<String> = store
        .conn
        .prepare_cached(
            "SELECT rel FROM edges WHERE valid_to IS NULL GROUP BY rel ORDER BY count(*) DESC, rel",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;

    let mut matches = Vec::new();
    for relation in relations {
        let parts: Vec<String> = relation.split('_').map(stem).collect();
        if let Some((start, end)) = find_phrase(&query_words, &parts) {
            matches.push(RelationMatch {
                relation,
                start,
                end,
                score: 100 + parts.len() as u16,
                active_inverse: false,
            });
            continue;
        }
        // `fixed_by` is stored incident -> PR, while people naturally ask
        // "which PR fixed the incident?". The `_by` suffix tells us to reverse
        // that active phrasing without maintaining a separate verb dictionary.
        if parts.last().is_some_and(|part| part == "by")
            && let Some((start, end)) = find_phrase(&query_words, &parts[..parts.len() - 1])
        {
            matches.push(RelationMatch {
                relation,
                start,
                end,
                score: 90 + parts.len() as u16,
                active_inverse: true,
            });
        }
    }

    let mut candidates = Vec::new();
    for matched in matches {
        let left = resolve_segment(store, &query[..matched.start])?;
        let right = resolve_segment(store, &query[matched.end..])?;
        let (anchor_id, direction, hint) = match (left, right) {
            // Both endpoints are already named: this is a relation check, not a
            // request for an unknown candidate.
            (Some(_), Some(_)) | (None, None) => continue,
            (Some(anchor), None) => (anchor, Direction::Outgoing, &query[matched.end..]),
            (None, Some(anchor)) if matched.active_inverse => {
                if resolve_direct_object(store, &query[matched.end..])?.as_ref() != Some(&anchor) {
                    continue;
                }
                (anchor, Direction::Outgoing, &query[..matched.start])
            }
            (None, Some(anchor)) => (anchor, Direction::Incoming, &query[..matched.start]),
        };
        let query_terms: HashSet<String> = words(hint).into_iter().map(|w| w.stem).collect();
        let sql = match direction {
            Direction::Outgoing => {
                "SELECT e.id, e.dst, n.type, e.stale
                 FROM edges e JOIN nodes n ON n.id = e.dst
                 WHERE e.src = ?1 AND e.rel = ?2 AND e.valid_to IS NULL"
            }
            Direction::Incoming => {
                "SELECT e.id, e.src, n.type, e.stale
                 FROM edges e JOIN nodes n ON n.id = e.src
                 WHERE e.dst = ?1 AND e.rel = ?2 AND e.valid_to IS NULL"
            }
        };
        let rows: Vec<(i64, String, String, bool)> = store
            .conn
            .prepare_cached(sql)?
            .query_map((&anchor_id, &matched.relation), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
            })?
            .collect::<std::result::Result<_, _>>()?;
        for (edge_id, entity_id, kind, stale) in rows {
            let mut score = matched.score;
            if kind_matches(&query_terms, &entity_id, &kind) {
                score += 10;
            }
            if stale {
                score = score.saturating_sub(5);
            }
            let fact_ids = store
                .conn
                .prepare_cached(
                    "SELECT id FROM observations
                     WHERE node_id = ?1 AND valid_to IS NULL
                     ORDER BY created_at DESC, id DESC LIMIT 3",
                )?
                .query_map([&entity_id], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            candidates.push(Candidate {
                entity_id,
                fact_ids,
                edge_id,
                relation: matched.relation.clone(),
                anchor_id: anchor_id.clone(),
                direction,
                score,
            });
        }
    }

    candidates.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.entity_id.cmp(&b.entity_id))
            .then_with(|| a.relation.cmp(&b.relation))
            .then_with(|| a.edge_id.cmp(&b.edge_id))
    });
    candidates.truncate(limit.min(25));
    Ok(candidates)
}

fn words(text: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, ch) in text.char_indices() {
        if ch.is_alphanumeric() {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            out.push(Word {
                stem: stem(&text[s..i]),
                start: s,
                end: i,
            });
        }
    }
    if let Some(s) = start {
        out.push(Word {
            stem: stem(&text[s..]),
            start: s,
            end: text.len(),
        });
    }
    out
}

fn find_phrase(words: &[Word], phrase: &[String]) -> Option<(usize, usize)> {
    if phrase.is_empty() {
        return None;
    }
    words.windows(phrase.len()).find_map(|window| {
        window
            .iter()
            .map(|word| &word.stem)
            .eq(phrase.iter())
            .then(|| (window[0].start, window.last().unwrap().end))
    })
}

fn stem(word: &str) -> String {
    let mut word = word.to_lowercase();
    for suffix in ["ied", "ed", "es", "s"] {
        if word.len() > suffix.len() + 2 && word.ends_with(suffix) {
            word.truncate(word.len() - suffix.len());
            if suffix == "ied" {
                word.push('y');
            }
            break;
        }
    }
    word
}

fn reference_tokens(segment: &str) -> Vec<&str> {
    segment
        .split_whitespace()
        .map(|token| {
            token.trim_matches(|c: char| {
                matches!(
                    c,
                    '?' | '!' | ',' | ';' | '"' | '\'' | '(' | ')' | '[' | ']'
                )
            })
        })
        .filter(|token| !token.is_empty())
        .collect()
}

fn resolve_segment(store: &Store, segment: &str) -> Result<Option<String>> {
    let tokens = reference_tokens(segment);
    for len in (1..=tokens.len()).rev() {
        for start in 0..=tokens.len() - len {
            let reference = tokens[start..start + len].join(" ");
            if let Some(id) = store.resolve(&reference)? {
                return Ok(Some(id));
            }
        }
    }
    Ok(None)
}

fn resolve_direct_object(store: &Store, segment: &str) -> Result<Option<String>> {
    let tokens = reference_tokens(segment);
    let start = tokens
        .iter()
        .position(|token| {
            !matches!(
                token.to_lowercase().as_str(),
                "a" | "an" | "the" | "this" | "that"
            )
        })
        .unwrap_or(tokens.len());
    for end in (start + 1..=tokens.len()).rev() {
        if let Some(id) = store.resolve(&tokens[start..end].join(" "))? {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn kind_matches(query: &HashSet<String>, entity_id: &str, kind: &str) -> bool {
    let namespace = entity_id.split_once(':').map(|(ns, _)| ns).unwrap_or("");
    let kind_words: Vec<String> = kind
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(stem)
        .collect();
    let acronym: String = kind_words
        .iter()
        .filter_map(|word| word.chars().next())
        .collect();
    query.contains(namespace)
        || (!acronym.is_empty() && query.contains(&acronym))
        || kind_words.iter().any(|word| query.contains(word))
}
