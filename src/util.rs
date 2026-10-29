//! Small helpers: time, normalization, source paths, FTS query building.

use std::path::Path;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Canonical entity id: trimmed, lowercased, inner whitespace collapsed to `-`.
/// `"Auth Service"` -> `"auth-service"`, `"svc:Auth"` -> `"svc:auth"`.
pub fn slug_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            pending_dash = !out.is_empty();
            continue;
        }
        if pending_dash {
            out.push('-');
            pending_dash = false;
        }
        out.extend(ch.to_lowercase());
    }
    out
}

/// Relation names: lowercase snake_case. `"Depends On"` -> `"depends_on"`.
pub fn slug_rel(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// Normalized form of a fact, used to detect duplicates.
pub fn norm_text(text: &str) -> String {
    let collapsed: Vec<String> = text.split_whitespace().map(|w| w.to_lowercase()).collect();
    let mut s = collapsed.join(" ");
    while s.ends_with(['.', '!', ';', ',']) {
        s.pop();
    }
    s
}

/// Extract a repo-relative file path from a free-form `source` string, if it names one.
///
/// Accepts `src/auth.rs`, `./src/auth.rs:42`, `src/auth.rs#L10-20`, or an absolute
/// path inside `root`. URLs, commit refs and prose return `None`.
pub fn source_path(source: &str, root: &Path) -> Option<String> {
    let s = source.trim();
    if s.is_empty() || s.contains("://") || s.chars().any(char::is_whitespace) {
        return None;
    }
    // Drop "#L10-20" anchors and ":42" / ":42:7" line suffixes.
    let mut p = s.split('#').next().unwrap_or(s);
    loop {
        match p.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => {
                p = head
            }
            _ => break,
        }
    }
    if !(p.contains('/') || p.contains('.')) {
        return None;
    }
    let path = Path::new(p);
    let rel = if path.is_absolute() {
        path.strip_prefix(root).ok()?.to_string_lossy().into_owned()
    } else {
        p.trim_start_matches("./").to_string()
    };
    if rel.is_empty() || rel.starts_with("..") {
        return None;
    }
    Some(rel)
}

/// FTS5 queries for free text: `(all, any)`. Tokens are quoted, with prefix matching
/// on tokens of 3+ characters. `all` ANDs them (precise and cheap to rank), `any`
/// ORs them (the fallback when too few entries contain every term).
pub fn fts_queries(q: &str) -> Option<(String, String)> {
    let toks = fts_tokens(q)?;
    Some((toks.join(" AND "), toks.join(" OR ")))
}

/// Quoted FTS5 terms extracted from free text (stopwords dropped, max 16).
pub fn fts_tokens(q: &str) -> Option<Vec<String>> {
    let mut toks: Vec<String> = Vec::new();
    for raw in q.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if raw.is_empty() || (raw.chars().count() < 2 && !raw.chars().all(|c| c.is_ascii_digit())) {
            continue;
        }
        let t = raw.to_lowercase();
        if STOPWORDS.contains(&t.as_str()) || toks.contains(&t) {
            continue;
        }
        toks.push(t);
        if toks.len() == 16 {
            break;
        }
    }
    if toks.is_empty() {
        return None;
    }
    // Porter stemming already folds inflections ("rotating" ~ "rotate"), so prefix
    // matching, which costs several times more per term, is kept for the last term
    // only: the one most likely to be a partial word or an id fragment.
    let last = toks.len() - 1;
    Some(
        toks.iter()
            .enumerate()
            .map(|(i, t)| {
                if i == last && t.chars().count() >= 3 {
                    format!("\"{t}\"*")
                } else {
                    format!("\"{t}\"")
                }
            })
            .collect(),
    )
}

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "what", "how", "does", "is", "are", "was", "of", "to", "in", "on",
    "an", "it", "its", "this", "that", "do", "we", "our", "my", "about", "from", "by", "as", "at",
];

/// Rough token estimate used for context budgets.
pub fn est_tokens(chars: usize) -> usize {
    chars.div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn slugs() {
        assert_eq!(slug_id("  Auth   Service "), "auth-service");
        assert_eq!(slug_id("svc:Auth"), "svc:auth");
        assert_eq!(slug_rel("Depends On"), "depends_on");
        assert_eq!(slug_rel("calls->"), "calls");
    }

    #[test]
    fn norm() {
        assert_eq!(norm_text("Uses  Postgres 16."), "uses postgres 16");
    }

    #[test]
    fn source_paths() {
        let root = PathBuf::from("/repo");
        assert_eq!(
            source_path("src/auth.rs:42", &root).as_deref(),
            Some("src/auth.rs")
        );
        assert_eq!(
            source_path("./src/a.rs#L1-9", &root).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(
            source_path("/repo/src/a.rs:3:4", &root).as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(source_path("/elsewhere/a.rs", &root), None);
        assert_eq!(source_path("https://x.dev/a.rs", &root), None);
        assert_eq!(source_path("user said so", &root), None);
        assert_eq!(
            source_path("Cargo.toml", &root).as_deref(),
            Some("Cargo.toml")
        );
    }

    #[test]
    fn fts() {
        let (all, any) = fts_queries("how does the auth flow work?").unwrap();
        assert_eq!(all, "\"auth\" AND \"flow\" AND \"work\"*");
        assert_eq!(any, "\"auth\" OR \"flow\" OR \"work\"*");
        assert_eq!(fts_queries("??"), None);
    }
}
