//! Hybrid search: exact, fuzzy keyword, semantic (real Model2Vec loading path with a
//! tiny synthetic model), metadata filters, fusion, and index maintenance.

use cairn::db;
use cairn::embed::{EmbedHandle, Hash, Model2Vec};
use cairn::search::{Filter, Mode, OneOrMany};
use cairn::store::{RecallOpts, RememberIn, Store};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn remember(s: &mut Store, v: serde_json::Value) {
    let input: RememberIn = serde_json::from_value(v).unwrap();
    s.remember(&input).unwrap();
}

fn seed(s: &mut Store) {
    remember(
        s,
        json!({
          "entities": [
            {"id": "svc:auth", "name": "Auth service", "type": "service", "summary": "Issues and refreshes session tokens", "aliases": ["auth"]},
            {"id": "db:users", "name": "Users DB", "type": "database", "summary": "Postgres cluster for accounts"},
            {"id": "svc:billing", "name": "Billing", "type": "service", "summary": "Invoices and payments"},
            {"id": "convention:errors", "name": "Error handling", "type": "convention", "summary": "Use thiserror in libraries"}
          ],
          "observations": [
            {"entity": "svc:auth", "text": "Login is rate limited to 20 attempts per minute per IP via RATE_LIMIT_MAX", "source": "src/auth/limits.rs"},
            {"entity": "svc:auth", "text": "Refresh tokens rotate on every use", "source": "src/auth/refresh.rs:40"},
            {"entity": "svc:auth", "text": "Authentication uses Ed25519 signed JWTs", "source": "src/auth/jwt.rs"},
            {"entity": "db:users", "text": "Migrations run with sqlx at boot", "source": "migrations/README.md"},
            {"entity": "svc:billing", "text": "Invoices are generated nightly by the v2 scheduler", "source": "src/billing/jobs.rs"}
          ],
          "relations": [
            {"from": "svc:auth", "rel": "depends_on", "to": "db:users"},
            {"from": "svc:billing", "rel": "calls", "to": "svc:auth"}
          ]
        }),
    );
}

fn store() -> Store {
    Store::new(db::open_in_memory().unwrap(), PathBuf::from("/repo"))
}

fn opts(mode: Mode) -> RecallOpts {
    RecallOpts {
        mode,
        depth: 0,
        ..Default::default()
    }
}

/// Entity headers in a recall result (relation lines also mention other entities).
fn entities(out: &str) -> String {
    out.lines()
        .filter(|l| l.starts_with("### "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn first_entity(out: &str) -> &str {
    out.lines().find(|l| l.starts_with("### ")).unwrap_or("")
}

// ---------------------------------------------------------------- exact

#[test]
fn exact_mode_matches_literals_only() {
    let mut s = store();
    seed(&mut s);

    // Identifier with underscores: literal substring, case-insensitive by default.
    let out = s.recall("rate_limit_max", opts(Mode::Exact)).unwrap();
    assert!(out.contains("RATE_LIMIT_MAX"), "{out}");
    assert_eq!(
        entities(&out),
        "### Auth service `svc:auth` · service",
        "{out}"
    );

    // Case-sensitive literal.
    let cs = RecallOpts {
        case_sensitive: true,
        ..opts(Mode::Exact)
    };
    assert!(
        s.recall("rate_limit_max", cs.clone())
            .unwrap()
            .starts_with("No exact match")
    );
    assert!(
        s.recall("RATE_LIMIT_MAX", cs)
            .unwrap()
            .contains("Auth service")
    );

    // Punctuation and paths are literal, not query syntax.
    assert!(
        s.recall("src/auth/refresh.rs", opts(Mode::Exact))
            .unwrap()
            .starts_with("No exact match"),
        "sources are metadata, not text: use filter.source"
    );
    assert!(
        s.recall("Ed25519", opts(Mode::Exact))
            .unwrap()
            .contains("Ed25519 signed JWTs")
    );

    // Two-character literal falls back to a scan.
    let v2 = s.recall("v2", opts(Mode::Exact)).unwrap();
    assert!(first_entity(&v2).contains("Billing"), "{v2}");

    // A stemmed keyword match is not an exact match.
    assert!(
        s.recall("rotating", opts(Mode::Exact))
            .unwrap()
            .starts_with("No exact match")
    );

    // Exact id lookup.
    assert!(first_entity(&s.recall("db:users", opts(Mode::Exact)).unwrap()).contains("Users DB"));
}

#[test]
fn exact_miss_suggests_spelling() {
    let mut s = store();
    seed(&mut s);
    let out = s.recall("postgress", opts(Mode::Exact)).unwrap();
    assert!(out.contains("Did you mean: postgress → postgres?"), "{out}");
}

#[test]
fn hybrid_quoted_phrase_and_identifiers_hit_literally() {
    let mut s = store();
    seed(&mut s);
    let out = s
        .recall("where is RATE_LIMIT_MAX defined", opts(Mode::Hybrid))
        .unwrap();
    assert!(first_entity(&out).contains("Auth service"), "{out}");
    let out = s.recall("\"every use\"", opts(Mode::Hybrid)).unwrap();
    assert!(first_entity(&out).contains("Auth service"), "{out}");
}

// ---------------------------------------------------------------- fuzzy

#[test]
fn keyword_search_corrects_typos() {
    let mut s = store();
    seed(&mut s);
    for (typo, fixed, expect) in [
        ("atuh", "auth", "Auth service"),      // transposition, short word
        ("postgress", "postgres", "Users DB"), // extra letter
        ("authentification", "authentication", "Auth service"), // two edits, long word
        ("invocies nightly", "invoices", "Billing"), // one word wrong, one right
        ("limt", "limit", "Auth service"),     // matches a stem: the text only says "limited"
    ] {
        let out = s.recall(typo, opts(Mode::Keyword)).unwrap();
        assert!(
            out.contains(&format!("{} → {fixed}", typo.split(' ').next().unwrap())),
            "{typo}: {out}"
        );
        assert!(first_entity(&out).contains(expect), "{typo}: {out}");
    }
}

#[test]
fn words_that_share_a_stem_are_not_corrected() {
    let mut s = store();
    seed(&mut s);
    remember(
        &mut s,
        json!({"observations": [{"entity": "svc:billing", "text": "Failed payments are retried with retries capped at 3"}]}),
    );
    // "retry" isn't spelled that way anywhere, but stems like "retried": it finds results as is.
    let out = s.recall("retry payments", opts(Mode::Keyword)).unwrap();
    assert!(!out.contains("corrected"), "{out}");
    assert!(first_entity(&out).contains("Billing"), "{out}");
}

#[test]
fn correct_words_and_partial_last_words_are_left_alone() {
    let mut s = store();
    seed(&mut s);
    let out = s.recall("refresh tokens", opts(Mode::Keyword)).unwrap();
    assert!(!out.contains("corrected"), "{out}");
    // "authen" is a prefix of "authentication": still being typed, not a typo.
    let out = s.recall("ed25519 authen", opts(Mode::Keyword)).unwrap();
    assert!(
        !out.contains("corrected") && out.contains("Ed25519"),
        "{out}"
    );
}

// ---------------------------------------------------------------- metadata

#[test]
fn filters_without_a_query_list_matching_entities() {
    let mut s = store();
    seed(&mut s);
    let f = |filter: Filter| RecallOpts {
        filter,
        depth: 0,
        ..Default::default()
    };

    let out = s
        .recall(
            "",
            f(Filter {
                types: OneOrMany::One("service".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    let e = entities(&out);
    assert!(
        e.contains("Auth service") && e.contains("Billing") && !e.contains("Users DB"),
        "{out}"
    );

    let out = s
        .recall(
            "",
            f(Filter {
                namespace: Some("db".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    assert_eq!(
        entities(&out),
        "### Users DB `db:users` · database",
        "{out}"
    );

    // Source prefix selects facts; only the matching facts are shown.
    let out = s
        .recall(
            "",
            f(Filter {
                source: Some("src/auth/".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    assert!(
        out.contains("rate limited") && out.contains("Ed25519"),
        "{out}"
    );
    assert_eq!(
        entities(&out),
        "### Auth service `svc:auth` · service",
        "{out}"
    );
    assert!(
        !out.contains("Migrations") && !out.contains("Invoices are"),
        "{out}"
    );
    let out = s
        .recall(
            "",
            f(Filter {
                source: Some("src/auth/jwt.rs".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    assert!(out.contains("Ed25519") && !out.contains("rotate"), "{out}");

    let out = s
        .recall(
            "",
            f(Filter {
                related_to: Some("auth".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    let e = entities(&out);
    assert!(
        e.contains("Auth service")
            && e.contains("Users DB")
            && e.contains("Billing")
            && !e.contains("Error handling"),
        "{out}"
    );

    let out = s
        .recall(
            "",
            f(Filter {
                since: Some("1h".into()),
                types: OneOrMany::Many(vec!["convention".into()]),
                ..Default::default()
            }),
        )
        .unwrap();
    assert_eq!(
        entities(&out),
        "### Error handling `convention:errors` · convention",
        "{out}"
    );

    let out = s
        .recall(
            "",
            f(Filter {
                stale: Some(true),
                ..Default::default()
            }),
        )
        .unwrap();
    assert!(
        out.starts_with("> filter stale=true") && out.contains("No match"),
        "{out}"
    );

    assert!(
        s.recall(
            "",
            f(Filter {
                since: Some("whenever".into()),
                ..Default::default()
            })
        )
        .is_err()
    );
    assert!(
        s.recall(
            "",
            f(Filter {
                related_to: Some("nope".into()),
                ..Default::default()
            })
        )
        .is_err()
    );
}

#[test]
fn filters_constrain_every_channel() {
    let mut s = store();
    seed(&mut s);
    // "invoices" matches Billing by keyword, but the filter only admits databases.
    let o = RecallOpts {
        filter: Filter {
            types: OneOrMany::One("database".into()),
            ..Default::default()
        },
        depth: 0,
        ..Default::default()
    };
    let out = s.recall("invoices", o.clone()).unwrap();
    assert!(out.contains("No match"), "{out}");
    let out = s.recall("migrations", o).unwrap();
    assert!(first_entity(&out).contains("Users DB"), "{out}");
}

// ---------------------------------------------------------------- semantic

/// A tiny Model2Vec model on disk: WordLevel tokenizer, an embeddings matrix where
/// synonyms share a concept direction, and a config. Exercises the real loader.
fn toy_model(dir: &Path) {
    let concepts: &[(&[&str], usize)] = &[
        (
            &[
                "rate",
                "limited",
                "limit",
                "throttling",
                "throttle",
                "attempts",
                "brute",
                "force",
            ],
            0,
        ),
        (
            &[
                "refresh",
                "tokens",
                "token",
                "rotate",
                "session",
                "jwts",
                "credentials",
            ],
            1,
        ),
        (
            &[
                "postgres",
                "database",
                "migrations",
                "sqlx",
                "accounts",
                "storage",
            ],
            2,
        ),
        (
            &["invoices", "billing", "payments", "nightly", "scheduler"],
            3,
        ),
    ];
    let dim = 12;
    let mut vocab = serde_json::Map::new();
    vocab.insert("[UNK]".into(), json!(0));
    let mut rows: Vec<Vec<f32>> = vec![vec![0.0; dim]];
    for (words, c) in concepts {
        for (i, w) in words.iter().enumerate() {
            vocab.insert(w.to_string(), json!(rows.len()));
            let mut v = vec![0.0f32; dim];
            v[*c] = 1.0;
            v[4 + (rows.len() % 8)] = 0.15 + 0.01 * i as f32; // a little individuality
            rows.push(v);
        }
    }
    let tokenizer = json!({
        "version": "1.0", "truncation": null, "padding": null, "added_tokens": [],
        "normalizer": {"type": "Lowercase"},
        "pre_tokenizer": {"type": "Whitespace"},
        "post_processor": null, "decoder": null,
        "model": {"type": "WordLevel", "vocab": vocab, "unk_token": "[UNK]"}
    });
    std::fs::write(dir.join("tokenizer.json"), tokenizer.to_string()).unwrap();
    std::fs::write(dir.join("config.json"), r#"{"normalize": true}"#).unwrap();
    let bytes: Vec<u8> = rows
        .iter()
        .flatten()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let view = safetensors::tensor::TensorView::new(
        safetensors::Dtype::F32,
        vec![rows.len(), dim],
        &bytes,
    )
    .unwrap();
    let st = safetensors::serialize([("embeddings", view)], &None).unwrap();
    std::fs::write(dir.join("model.safetensors"), st).unwrap();
}

fn semantic_store() -> (Store, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    toy_model(tmp.path());
    let model = Model2Vec::load(tmp.path().to_str().unwrap()).unwrap();
    let s = store().with_embedder(EmbedHandle::ready(Arc::new(model)));
    (s, tmp)
}

#[test]
fn semantic_finds_paraphrases_keyword_cannot() {
    let (mut s, _model) = semantic_store();
    seed(&mut s);
    assert!(
        s.embed_pending().unwrap() >= 9,
        "4 entities + 5 facts embedded"
    );

    // No word in common with the stored fact: "throttling" vs "rate limited".
    let kw = s
        .recall("throttling brute force", opts(Mode::Keyword))
        .unwrap();
    assert!(kw.contains("No match"), "{kw}");
    let sem = s
        .recall("throttling brute force", opts(Mode::Semantic))
        .unwrap();
    assert!(first_entity(&sem).contains("Auth service"), "{sem}");
    assert!(
        sem.contains("rate limited"),
        "the matching fact is listed first: {sem}"
    );

    // Hybrid fuses: semantic carries this query alone.
    let hy = s
        .recall("where is credentials storage", opts(Mode::Hybrid))
        .unwrap();
    assert!(
        hy.contains("Auth service") || hy.contains("Users DB"),
        "{hy}"
    );
}

#[test]
fn vectors_follow_writes() {
    let (mut s, _model) = semantic_store();
    seed(&mut s);
    s.embed_pending().unwrap();
    // Load the in-memory index.
    assert!(
        s.recall("throttling", opts(Mode::Semantic))
            .unwrap()
            .contains("rate limited")
    );

    // Supersede: the old fact's vector leaves the index immediately.
    let id: i64 = s
        .conn
        .query_row(
            "SELECT id FROM observations WHERE text LIKE 'Login is rate%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    s.supersede_observation(id, Some("Login allows 50 attempts per minute"), None)
        .unwrap();
    let before = s.recall("throttling", opts(Mode::Semantic)).unwrap();
    assert!(!before.contains("rate limited"), "{before}");
    // New fact becomes searchable once embedded (the server's worker does this in the background).
    s.embed_pending().unwrap();
    let after = s.recall("throttling", opts(Mode::Semantic)).unwrap();
    assert!(after.contains("50 attempts"), "{after}");

    // Forget removes everything.
    s.forget_entity("svc:auth").unwrap();
    let gone = s.recall("throttling", opts(Mode::Semantic)).unwrap();
    assert!(!gone.contains("50 attempts"), "{gone}");
    let leftover: i64 = s.conn.query_row("SELECT count(*) FROM vecs v WHERE NOT EXISTS (SELECT 1 FROM fts f WHERE f.rowid = v.rowid)", [], |r| r.get(0)).unwrap();
    assert_eq!(leftover, 0, "no orphaned vectors");
}

#[test]
fn semantic_mode_degrades_gracefully_without_embeddings() {
    let mut s = store(); // embeddings off
    seed(&mut s);
    let out = s.recall("rate limited", opts(Mode::Semantic)).unwrap();
    assert!(
        out.contains("using keyword search instead") && out.contains("Auth service"),
        "{out}"
    );
    // Hybrid without embeddings just works, silently.
    let out = s.recall("rate limited", opts(Mode::Hybrid)).unwrap();
    assert!(!out.starts_with('>'), "{out}");
}

#[test]
fn changing_model_reembeds_everything() {
    let mut s = store().with_embedder(EmbedHandle::ready(Arc::new(Hash::new(64))));
    seed(&mut s);
    assert_eq!(s.embed_pending().unwrap(), 9);
    assert_eq!(s.embed_pending().unwrap(), 0, "nothing left");
    let s = s.with_embedder(EmbedHandle::ready(Arc::new(Hash::new(32))));
    assert_eq!(
        s.embed_pending().unwrap(),
        9,
        "new model id: all rows re-embedded"
    );
    let dim: i64 = s
        .conn
        .query_row("SELECT DISTINCT length(data) FROM vecs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dim, 32);
}

// ---------------------------------------------------------------- maintenance

#[test]
fn vocabulary_tracks_live_text() {
    let mut s = store();
    seed(&mut s);
    let df = |s: &Store, t: &str| cairn::index::df(&s.conn, t).unwrap();
    assert_eq!(df(&s, "invoices"), 2, "billing summary + billing fact");
    let id: i64 = s
        .conn
        .query_row(
            "SELECT id FROM observations WHERE text LIKE 'Invoices%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    s.forget_observation(id).unwrap();
    assert_eq!(df(&s, "invoices"), 1);
    assert_eq!(
        df(&s, "nightly"),
        0,
        "words that vanish leave the vocabulary"
    );
}

#[test]
fn v1_databases_are_migrated() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("g.db");
    {
        let mut s = Store::new(db::open(&path).unwrap(), tmp.path().to_path_buf());
        seed(&mut s);
        // Turn it back into a v1 database: only the keyword index existed then.
        s.conn
            .execute_batch(
                "DROP TABLE tri; DROP TABLE vocab; DROP TABLE vocab_tri; DROP TABLE vecs; DROP TABLE pending;
                 PRAGMA user_version = 1;",
            )
            .unwrap();
    }
    let s = Store::new(db::open(&path).unwrap(), tmp.path().to_path_buf());
    assert!(
        s.recall("RATE_LIMIT_MAX", opts(Mode::Exact))
            .unwrap()
            .contains("Auth service")
    );
    assert!(
        s.recall("atuh", opts(Mode::Keyword))
            .unwrap()
            .contains("atuh → auth")
    );
    let pending: i64 = s
        .conn
        .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pending, 9, "everything queued for embedding");
}

#[test]
fn semantic_respects_filters() {
    let (mut s, _model) = semantic_store();
    seed(&mut s);
    s.embed_pending().unwrap();
    let with = |filter: Filter| RecallOpts {
        mode: Mode::Semantic,
        depth: 0,
        filter,
        ..Default::default()
    };
    // Entity-level filter (vector scan over-fetches, fusion filters exactly).
    let out = s
        .recall(
            "throttling and storage",
            with(Filter {
                types: OneOrMany::One("database".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    assert_eq!(
        entities(&out),
        "### Users DB `db:users` · database",
        "{out}"
    );
    // Fact-level filter (checked inside the vector scan).
    let out = s
        .recall(
            "throttling and storage",
            with(Filter {
                source: Some("src/auth/".into()),
                ..Default::default()
            }),
        )
        .unwrap();
    assert_eq!(
        entities(&out),
        "### Auth service `svc:auth` · service",
        "{out}"
    );
    assert!(
        out.contains("rate limited") && !out.contains("Migrations"),
        "{out}"
    );
}

#[test]
fn concurrent_worker_and_writes_never_lock_out() {
    // The server's real setup: main connection writes and searches while the background
    // worker (its own connection) embeds. Deferred transactions used to fail here with
    // "database is locked"; writes now take the lock up front and wait instead.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("g.db");
    let handle = EmbedHandle::ready(Arc::new(Hash::new(128)));
    let tx = cairn::embed::spawn_worker(path.clone(), tmp.path().to_path_buf(), handle.clone());
    let mut s = Store::new(db::open(&path).unwrap(), tmp.path().to_path_buf())
        .with_embedder(handle)
        .with_notify(tx);
    for i in 0..150 {
        remember(
            &mut s,
            json!({"observations": [{"entity": format!("mod:m{}", i % 20), "text": format!("module fact number {i} about caching")}]}),
        );
        if i % 10 == 9 {
            let id: i64 = s
                .conn
                .query_row(
                    "SELECT max(id) FROM observations WHERE valid_to IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            s.supersede_observation(id, Some(&format!("revised fact {i} about caching")), None)
                .unwrap();
            s.recall("caching", RecallOpts::default()).unwrap();
        }
    }
    // The worker drains the queue on its own.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let pending: i64 = s
            .conn
            .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
            .unwrap();
        if pending == 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "worker never caught up ({pending} pending)"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = s
        .recall(
            "revised caching",
            RecallOpts {
                mode: Mode::Semantic,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(out.contains("revised fact"), "{out}");
}

#[test]
fn results_record_how_they_were_found() {
    use cairn::search::{SearchOpts, search};
    let (mut s, _model) = semantic_store();
    seed(&mut s);
    s.embed_pending().unwrap();
    let f = Filter::default();
    let run = |q: &str| {
        search(
            &s,
            q,
            &SearchOpts {
                mode: Mode::Hybrid,
                limit: 6,
                filter: &f,
                case_sensitive: false,
            },
        )
        .unwrap()
    };

    // A bare id is a lookup.
    let h = run("svc:auth");
    assert_eq!(h.via["svc:auth"], vec!["id"]);

    // An identifier-like token matches literally, and as words.
    let h = run("RATE_LIMIT_MAX");
    let via = &h.via["svc:auth"];
    assert!(via.contains(&"exact"), "{via:?}");
    let fact = h.matched["svc:auth"][0];
    assert!(h.fact_via[&fact].contains(&"exact"));

    // Shared words.
    let h = run("refresh tokens rotate");
    assert!(h.via["svc:auth"].contains(&"keyword"));

    // Different words, same meaning: only the semantic channel can find it.
    let h = run("throttling brute force");
    assert_eq!(h.via["svc:auth"], vec!["semantic"]);

    // Labels come out in a stable display order.
    for list in h.via.values().chain(h.fact_via.values()) {
        let pos: Vec<usize> = list
            .iter()
            .map(|c| cairn::search::CHANNELS.iter().position(|x| x == c).unwrap())
            .collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{list:?}");
    }
}

#[test]
fn a_repeated_query_does_not_run_the_model_again() {
    struct Counting(Hash, std::sync::atomic::AtomicUsize);
    impl cairn::embed::Embedder for Counting {
        fn id(&self) -> &str {
            self.0.id()
        }
        fn embed(&self, texts: &[String]) -> cairn::db::Result<Vec<Vec<f32>>> {
            self.0.embed(texts)
        }
        fn embed_query(&self, query: &str) -> cairn::db::Result<Vec<f32>> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.0.embed(&[query.to_string()])?.remove(0))
        }
    }
    let model = Arc::new(Counting(Hash::new(256), Default::default()));
    let mut s = store().with_embedder(EmbedHandle::ready(model.clone()));
    seed(&mut s);
    s.embed_pending().unwrap();
    let calls = || model.1.load(std::sync::atomic::Ordering::SeqCst);

    let first = s.recall("token rotation", opts(Mode::Semantic)).unwrap();
    assert_eq!(calls(), 1);
    assert_eq!(
        s.recall("token rotation", opts(Mode::Semantic)).unwrap(),
        first
    );
    assert_eq!(calls(), 1, "answered from the cache");
    s.recall("invoice schedule", opts(Mode::Semantic)).unwrap();
    assert_eq!(calls(), 2, "a new query runs the model");
}

/// Embeds by meaning for one concept, rate limiting, whatever the wording. Every other
/// text is somewhat similar (cosine 0.7, inside both semantic cutoffs), as with a real model.
struct Throttling;
impl cairn::embed::Embedder for Throttling {
    fn id(&self) -> &str {
        "test:throttling"
    }
    fn embed(&self, texts: &[String]) -> cairn::db::Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                let t = t.to_lowercase();
                if t.contains("rate limited") || t.contains("throttling") {
                    vec![1.0, 0.0]
                } else {
                    vec![0.7, 0.51f32.sqrt()]
                }
            })
            .collect())
    }
}

#[test]
fn one_word_keyword_matches_do_not_crowd_out_semantic_hits() {
    let mut s = store().with_embedder(EmbedHandle::ready(Arc::new(Throttling)));
    seed(&mut s);
    s.embed_pending().unwrap();
    let top = RecallOpts {
        limit: 1,
        ..opts(Mode::Hybrid)
    };
    let out = entities(&s.recall("throttling nightly", top).unwrap());
    assert!(
        out.contains("svc:auth"),
        "billing matched only the stray word: {out}"
    );
}

#[test]
fn one_word_keyword_matches_still_answer_without_semantic_search() {
    let mut s = store().with_embedder(EmbedHandle::off());
    seed(&mut s);
    let out = entities(&s.recall("throttling nightly", opts(Mode::Hybrid)).unwrap());
    assert!(out.contains("svc:billing"), "{out}");
}
