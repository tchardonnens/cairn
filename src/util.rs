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

/// Source text safe to put in local search indexes and send to an embedding provider.
/// File citations stay repo-relative; URLs omit credentials, query strings and fragments.
pub fn retrieval_source(source: Option<&str>, source_path: Option<&str>) -> Option<String> {
    if let Some(path) = source_path {
        let suffix = source
            .and_then(|source| citation_suffix(source, path))
            .unwrap_or("");
        return Some(format!("{path}{suffix}"));
    }
    let source = source?.trim();
    if source.is_empty() {
        return None;
    }
    match url::Url::parse(source) {
        Ok(mut url) => {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
            Some(url.to_string())
        }
        // A malformed URL may still contain credentials. Keep it out rather than
        // guessing which part is safe to send to a remote embedder.
        Err(_) if source.contains("://") => None,
        Err(_) => Some(source.to_string()),
    }
}

fn citation_suffix<'a>(source: &'a str, path: &str) -> Option<&'a str> {
    let source = source.trim().trim_start_matches("./");
    let start = source.rfind(path)? + path.len();
    let suffix = &source[start..];
    if suffix.is_empty()
        || suffix.strip_prefix(':').is_some_and(|s| {
            !s.is_empty() && s.split(':').all(|n| n.chars().all(|c| c.is_ascii_digit()))
        })
        || suffix.strip_prefix('#').is_some_and(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':'))
        })
    {
        Some(suffix)
    } else {
        None
    }
}

/// FTS5 queries for free text: `(all, any)`. `all` ANDs the terms (precise and cheap
/// to rank), `any` ORs them (the fallback when too few entries contain every term).
pub fn fts_queries(q: &str) -> Option<(String, String)> {
    let toks = quote_terms(&terms(q));
    if toks.is_empty() {
        return None;
    }
    Some((toks.join(" AND "), toks.join(" OR ")))
}

/// Lowercased search terms from free text: stopwords dropped, deduplicated, max 16.
pub fn terms(q: &str) -> Vec<String> {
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
    toks
}

/// Quote terms for FTS5. Porter stemming already folds inflections ("rotating" ~
/// "rotate"), so prefix matching, which costs several times more per term, is kept
/// for the last term only: the one most likely to be a partial word or id fragment.
pub fn quote_terms(toks: &[String]) -> Vec<String> {
    let last = toks.len().saturating_sub(1);
    toks.iter()
        .enumerate()
        .map(|(i, t)| {
            let t = t.replace('"', "");
            if i == last && t.chars().count() >= 3 {
                format!("\"{t}\"*")
            } else {
                format!("\"{t}\"")
            }
        })
        .collect()
}

/// Quote an arbitrary string as one FTS5 phrase (for the trigram substring index).
pub fn quote_phrase(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Parse a time filter: "30m", "12h", "7d", "2w", a date "2026-10-01", or unix seconds.
/// Returns the unix timestamp it denotes (for durations: now minus the duration).
pub fn parse_since(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Ok(ts) = s.parse::<i64>() {
        return Some(ts);
    }
    if let Some((num, unit)) = s.char_indices().last().map(|(i, c)| (&s[..i], c))
        && let Ok(n) = num.trim().parse::<i64>()
    {
        let secs = match unit {
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            'w' => 7 * 86_400,
            _ => 0,
        };
        if secs > 0 {
            return Some(now() - n * secs);
        }
    }
    let parts: Vec<i64> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    if let [y, m, d] = parts[..]
        && (1..=12).contains(&m)
        && (1..=31).contains(&d)
    {
        return Some(days_from_civil(y, m, d) * 86_400);
    }
    None
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Optimal string alignment distance (Levenshtein plus adjacent transpositions),
/// giving up early once it exceeds `max`.
pub fn osa_distance(a: &str, b: &str, max: usize) -> Option<usize> {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > max {
        return None;
    }
    let w = b.len() + 1;
    let mut prev2 = vec![0usize; w];
    let mut prev: Vec<usize> = (0..w).collect();
    let mut cur = vec![0usize; w];
    for i in 1..=a.len() {
        cur[0] = i;
        let mut row_min = cur[0];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(prev2[j - 2] + 1);
            }
            cur[j] = v;
            row_min = row_min.min(v);
        }
        if row_min > max {
            return None;
        }
        std::mem::swap(&mut prev2, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
    }
    let d = prev[b.len()];
    (d <= max).then_some(d)
}

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "what", "how", "does", "is", "are", "was", "of", "to", "in", "on",
    "an", "it", "its", "this", "that", "do", "we", "our", "my", "about", "from", "by", "as", "at",
];

/// Decode `%XX` escapes (and `+` as space when `plus_as_space`, for query strings).
/// Invalid escapes are kept literally; invalid UTF-8 is replaced.
pub fn percent_decode(s: &str, plus_as_space: bool) -> String {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(if plus_as_space && b[i] == b'+' {
            b' '
        } else {
            b[i]
        });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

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
    fn retrieval_sources_drop_secrets_and_keep_safe_citations() {
        assert_eq!(
            retrieval_source(Some("/repo/src/a.rs:3:4"), Some("src/a.rs")).as_deref(),
            Some("src/a.rs:3:4")
        );
        assert_eq!(
            retrieval_source(Some("./src/a.rs#L1-L9"), Some("src/a.rs")).as_deref(),
            Some("src/a.rs#L1-L9")
        );
        assert_eq!(
            retrieval_source(
                Some("https://user:pass@example.com/a?token=secret#private"),
                None
            )
            .as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            retrieval_source(Some("https://[bad]?token=secret"), None),
            None
        );
        assert_eq!(
            retrieval_source(Some("user said so"), None).as_deref(),
            Some("user said so")
        );
    }

    #[test]
    fn fts() {
        let (all, any) = fts_queries("how does the auth flow work?").unwrap();
        assert_eq!(all, "\"auth\" AND \"flow\" AND \"work\"*");
        assert_eq!(any, "\"auth\" OR \"flow\" OR \"work\"*");
        assert_eq!(fts_queries("??"), None);
        assert_eq!(quote_phrase("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn since() {
        assert_eq!(parse_since("2026-10-01"), Some(1_790_812_800));
        assert_eq!(parse_since("1700000000"), Some(1_700_000_000));
        let d = parse_since("7d").unwrap();
        assert!((now() - 7 * 86_400 - d).abs() <= 1);
        assert_eq!(parse_since("soon"), None);
    }

    #[test]
    fn distance() {
        assert_eq!(osa_distance("auth", "atuh", 2), Some(1)); // transposition
        assert_eq!(osa_distance("postgress", "postgres", 2), Some(1));
        assert_eq!(
            osa_distance("authentification", "authentication", 2),
            Some(2)
        );
        assert_eq!(osa_distance("kubernetes", "postgres", 2), None);
    }
}
