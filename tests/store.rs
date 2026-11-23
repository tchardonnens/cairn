use cairn::brief::brief;
use cairn::db;
use cairn::store::{RecallOpts, RememberIn, Store};
use serde_json::json;
use std::path::PathBuf;

fn store() -> Store {
    Store::new(db::open_in_memory().unwrap(), PathBuf::from("/repo"))
}

fn remember(s: &mut Store, v: serde_json::Value) -> cairn::store::RememberReport {
    let input: RememberIn = serde_json::from_value(v).unwrap();
    s.remember(&input).unwrap()
}

fn seed(s: &mut Store) {
    remember(
        s,
        json!({
          "entities": [
            {"id": "svc:auth", "name": "Auth service", "type": "service", "summary": "Issues and refreshes session tokens", "aliases": ["auth"]},
            {"id": "db:users", "name": "Users DB", "type": "database", "summary": "Postgres 16 cluster for accounts"},
            {"id": "svc:billing", "name": "Billing", "type": "service"}
          ],
          "observations": [
            {"entity": "svc:auth", "text": "Refresh tokens rotate on every use and expire after 30 days", "source": "src/auth/refresh.rs:40"},
            {"entity": "svc:auth", "text": "Rate limited to 20 login attempts per minute per IP", "source": "src/auth/limits.rs"},
            {"entity": "db:users", "text": "Migrations live in migrations/ and run via sqlx at boot"}
          ],
          "relations": [
            {"from": "svc:auth", "rel": "depends on", "to": "db:users"},
            {"from": "svc:billing", "rel": "calls", "to": "auth"}
          ]
        }),
    );
}

#[test]
fn remember_is_idempotent_and_reports() {
    let mut s = store();
    seed(&mut s);
    let st = s.stats().unwrap();
    assert_eq!((st.nodes, st.observations, st.edges), (3, 3, 2));

    // Same batch again: nothing new, everything recognized (case/punctuation-insensitive fact match).
    let r = remember(
        &mut s,
        json!({
          "observations": [{"entity": "Auth service", "text": "refresh tokens rotate on every use and expire after 30 days."}],
          "relations": [{"from": "svc:auth", "rel": "depends_on", "to": "Users DB"}]
        }),
    );
    assert_eq!(r.observations_duplicate, 1);
    assert_eq!(r.relations_duplicate, 1);
    assert!(r.observations_added.is_empty());
    assert_eq!(s.stats().unwrap().nodes, 3);
}

#[test]
fn unknown_references_are_auto_created() {
    let mut s = store();
    let r = remember(
        &mut s,
        json!({"relations": [{"from": "svc:api", "rel": "uses", "to": "lib:tokio"}]}),
    );
    assert_eq!(r.auto_created, vec!["svc:api", "lib:tokio"]);
    assert_eq!(s.stats().unwrap().nodes, 2);
}

#[test]
fn recall_by_id_alias_and_text_includes_neighbors() {
    let mut s = store();
    seed(&mut s);

    let by_alias = s.recall("auth", RecallOpts::default()).unwrap();
    assert!(
        by_alias.starts_with("### Auth service `svc:auth`"),
        "{by_alias}"
    );
    assert!(by_alias.contains("→ depends_on → Users DB `db:users`"));
    assert!(by_alias.contains("← calls ← Billing `svc:billing`"));
    // Neighbor block is present at depth 1.
    assert!(by_alias.contains("#### Users DB `db:users`"));

    // Free text reaches facts through stemming/prefix: "rotating" ~ "rotate".
    let by_text = s.recall("token rotating", RecallOpts::default()).unwrap();
    assert!(by_text.contains("Refresh tokens rotate"), "{by_text}");

    let none = s
        .recall("kubernetes helm charts", RecallOpts::default())
        .unwrap();
    assert!(none.starts_with("No match"), "{none}");

    let shallow = s
        .recall(
            "svc:auth",
            RecallOpts {
                depth: 0,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!shallow.contains("#### "), "{shallow}");
}

#[test]
fn recall_respects_budget() {
    let mut s = store();
    let mut obs = Vec::new();
    for i in 0..40 {
        obs.push(json!({"entity": format!("mod:m{i}"), "text": format!("module {i} handles widget parsing stage {i} with a long explanation of what it does")}));
    }
    remember(&mut s, json!({"observations": obs}));
    let out = s
        .recall(
            "widget parsing",
            RecallOpts {
                depth: 0,
                limit: 25,
                budget_tokens: 200,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(out.len() < 200 * 4 + 400, "len {}", out.len());
    assert!(out.contains("omitted for budget"));
}

#[test]
fn supersede_hides_old_fact_and_links_history() {
    let mut s = store();
    seed(&mut s);
    let id: i64 = s
        .conn
        .query_row(
            "SELECT id FROM observations WHERE text LIKE 'Rate limited%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let msg = s
        .supersede_observation(
            id,
            Some("Rate limited to 50 login attempts per minute per IP"),
            None,
        )
        .unwrap();
    assert!(msg.contains("superseded by"));
    let out = s
        .recall("rate limited login", RecallOpts::default())
        .unwrap();
    assert!(
        out.contains("50 login attempts") && !out.contains("20 login attempts"),
        "{out}"
    );
    // Source carried over to the replacement.
    assert!(out.contains("src/auth/limits.rs"));
    assert!(
        s.supersede_observation(id, None, None).is_err(),
        "can't supersede twice"
    );

    s.supersede_relation("svc:billing", "calls", "svc:auth")
        .unwrap();
    assert_eq!(s.stats().unwrap().edges, 1);
}

#[test]
fn forget_removes_entity_facts_edges_and_index() {
    let mut s = store();
    seed(&mut s);
    s.forget_entity("auth").unwrap();
    let st = s.stats().unwrap();
    assert_eq!((st.nodes, st.observations, st.edges), (2, 1, 0));
    assert!(
        s.recall("refresh tokens", RecallOpts::default())
            .unwrap()
            .starts_with("No match")
    );
    let fts_rows: i64 = s
        .conn
        .query_row("SELECT count(*) FROM fts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fts_rows, 3, "2 entity rows + 1 fact row remain");
}

#[test]
fn brief_is_budgeted_and_ranked() {
    let mut s = store();
    seed(&mut s);
    remember(
        &mut s,
        json!({"entities": [{"id": "convention:errors", "name": "Error handling", "summary": "Use thiserror in libs, anyhow in bins", "pinned": true}]}),
    );
    let b = brief(&s, 2000).unwrap();
    assert!(b.starts_with("# Project memory (cairn): 4 entities"));
    let pinned_pos = b.find("convention:errors").unwrap();
    let auth_pos = b.find("svc:auth").unwrap();
    assert!(pinned_pos < auth_pos, "pinned entity comes first:\n{b}");
    assert!(b.contains("(#"), "facts carry ids");

    let mut many = Vec::new();
    for i in 0..300 {
        many.push(json!({"id": format!("e:{i}"), "summary": "an entity with a reasonably long summary line to fill space"}));
    }
    remember(&mut s, json!({"entities": many}));
    let small = brief(&s, 400).unwrap();
    assert!(small.len() <= 400 * 4 + 200, "len {}", small.len());
    assert!(small.contains("more entities"));
}

#[test]
fn traversal_terminates_on_cycles_self_loops_and_cliques() {
    let mut s = store();
    // A 3-cycle in both directions, a self-loop, and a 40-node clique hanging off it.
    let mut rels = vec![
        json!({"from": "a", "rel": "calls", "to": "b"}),
        json!({"from": "b", "rel": "calls", "to": "c"}),
        json!({"from": "c", "rel": "calls", "to": "a"}),
        json!({"from": "b", "rel": "calls", "to": "a"}),
        json!({"from": "a", "rel": "wraps", "to": "a"}),
        json!({"from": "c", "rel": "owns", "to": "k0"}),
    ];
    for i in 0..40 {
        for j in 0..40 {
            if i != j {
                rels.push(
                    json!({"from": format!("k{i}"), "rel": "peer_of", "to": format!("k{j}")}),
                );
            }
        }
    }
    let ents: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(String::from)
        .chain((0..40).map(|i| format!("k{i}")))
        .map(|id| json!({"id": id, "type": "thing"}))
        .collect();
    remember(&mut s, json!({"entities": ents, "relations": rels}));

    for depth in 0..=2u8 {
        let out = s
            .recall(
                "a",
                RecallOpts {
                    depth,
                    limit: 6,
                    budget_tokens: 20_000,
                    ..Default::default()
                },
            )
            .unwrap();
        // Every entity appears at most once as a block header, however many paths lead to it.
        let mut headers: Vec<&str> = out.lines().filter(|l| l.starts_with('#')).collect();
        let n = headers.len();
        headers.sort();
        headers.dedup();
        assert_eq!(
            headers.len(),
            n,
            "depth {depth}: an entity was rendered twice:\n{out}"
        );
        assert!(n <= 6 * 4, "depth {depth}: node cap exceeded ({n})");
    }
    // Depth 2 reaches the clique through c, but stops there.
    let out = s
        .recall(
            "a",
            RecallOpts {
                depth: 2,
                limit: 1,
                budget_tokens: 20_000,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(out.contains("`k0`"), "{out}");
    assert!(out.lines().filter(|l| l.starts_with('#')).count() <= 4);
}

#[test]
fn empty_brief_explains_itself() {
    let s = store();
    assert!(brief(&s, 2000).unwrap().contains("empty"));
}

#[test]
fn pr_references_map_to_one_canonical_entity() {
    let mut s = store();
    remember(
        &mut s,
        json!({"entities": [{"id": "pr:acme/shop#7", "type": "pull_request", "name": "#7 retry",
                              "aliases": ["https://github.com/acme/shop/pull/7"]}]}),
    );
    // Other spellings of the same PR resolve to it instead of creating twins.
    for spelling in [
        "pr:shop-7",
        "pr:shop#7",
        "shop#7",
        "pr:7",
        "https://github.com/acme/shop/pull/7",
    ] {
        assert_eq!(
            s.resolve(spelling).unwrap().as_deref(),
            Some("pr:acme/shop#7"),
            "{spelling}"
        );
    }
    let r = remember(
        &mut s,
        json!({"observations": [{"entity": "pr:shop-7", "text": "approved"},
                                {"entity": "pr:shop-8", "text": "draft"}]}),
    );
    assert_eq!(r.observations_added[0].0, "pr:acme/shop#7");
    // A new PR gets the canonical id and type, not `thing`.
    assert_eq!(r.observations_added[1].0, "pr:acme/shop#8");
    let ty: String = s
        .conn
        .query_row(
            "SELECT type FROM nodes WHERE id = 'pr:acme/shop#8'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ty, "pull_request");
    let out = s.recall("pr:shop-8", RecallOpts::default()).unwrap();
    assert!(out.contains("`pr:acme/shop#8`"), "{out}");
}

#[test]
fn unknown_references_are_rejected_or_typed_by_prefix() {
    let mut s = store();
    remember(
        &mut s,
        json!({"entities": [{"id": "issue:con-3748", "type": "issue"}]}),
    );
    let bad = |s: &mut Store, v: serde_json::Value| {
        s.remember(&serde_json::from_value(v).unwrap())
            .unwrap_err()
            .to_string()
    };
    let e = bad(
        &mut s,
        json!({"observations": [{"entity": "x", "text": "t"}]}),
    );
    assert!(e.contains("namespaced id"), "{e}");
    let e = bad(
        &mut s,
        json!({"observations": [{"entity": "task:con-3748", "text": "t"}]}),
    );
    assert!(e.contains("did you mean `issue:con-3748`"), "{e}");
    let r = remember(
        &mut s,
        json!({"observations": [{"entity": "incident:db-down", "text": "t"}]}),
    );
    assert_eq!(r.auto_created, ["incident:db-down"]);
    let ty: String = s
        .conn
        .query_row(
            "SELECT type FROM nodes WHERE id = 'incident:db-down'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ty, "incident");
}

#[test]
fn facts_show_their_date_and_drop_a_repeated_one() {
    let mut s = store();
    let today = cairn::backup::day_string(cairn::util::now());
    remember(
        &mut s,
        json!({"entities": [{"id": "svc:a", "type": "service"}],
               "observations": [{"entity": "svc:a", "text": format!("{today}: deployed v2")},
                                {"entity": "svc:a", "text": "2020-01-02: first launch"}]}),
    );
    let out = s.recall("svc:a", RecallOpts::default()).unwrap();
    assert!(
        out.contains(&format!("- deployed v2 (#1, {today})")),
        "{out}"
    );
    assert!(
        out.contains("2020-01-02: first launch"),
        "a different day is kept: {out}"
    );
}

#[test]
fn filter_listings_index_what_does_not_fit() {
    let mut s = store();
    for i in 0..20 {
        remember(
            &mut s,
            json!({"entities": [{"id": format!("focus:f{i}"), "type": "focus", "name": format!("Focus {i}")}],
                   "observations": [{"entity": format!("focus:f{i}"), "text": format!("Status: step {i} {}", "x".repeat(300))}]}),
        );
    }
    let out = s
        .recall(
            "",
            RecallOpts {
                limit: 25,
                budget_tokens: 600,
                filter: serde_json::from_value(json!({"type": "focus"})).unwrap(),
                ..RecallOpts::default()
            },
        )
        .unwrap();
    assert!(out.contains("Also matching"), "{out}");
    assert_eq!(
        out.matches("focus:f").count(),
        20,
        "every focus is listed: {out}"
    );
}

#[test]
fn tidy_merges_pr_twins_and_drops_empty_entities() {
    let mut s = store();
    remember(
        &mut s,
        json!({"entities": [{"id": "pr:acme/shop#7", "type": "pull_request", "aliases": ["https://github.com/acme/shop/pull/7"]}],
               "observations": [{"entity": "pr:acme/shop#7", "text": "State: open"}]}),
    );
    // Rows written by older versions, behind the API's back.
    s.conn
        .execute_batch(
            "INSERT INTO nodes(id, name, type, created_at, updated_at) VALUES
           ('pr:shop-7', 'pr:shop-7', 'thing', 1, 1), ('svc:x', 'svc:x', 'thing', 1, 1),
           ('junk', 'junk', 'thing', 1, 1);
         INSERT INTO observations(node_id, text, norm, created_at) VALUES
           ('pr:shop-7', 'reviewed by ina', 'reviewed by ina', 1), ('svc:x', 'up', 'up', 1);",
        )
        .unwrap();
    let plan = s.tidy(false).unwrap();
    assert_eq!(plan.len(), 3, "{plan:?}");
    s.tidy(true).unwrap();
    assert!(s.tidy(false).unwrap().is_empty());
    let facts: i64 = s
        .conn
        .query_row(
            "SELECT count(*) FROM observations WHERE node_id = 'pr:acme/shop#7'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(facts, 2);
    assert_eq!(
        s.resolve("pr:shop-7").unwrap().as_deref(),
        Some("pr:acme/shop#7")
    );
    let ty: String = s
        .conn
        .query_row("SELECT type FROM nodes WHERE id = 'svc:x'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(ty, "service");
    assert!(s.resolve("junk").unwrap().is_none());
}

#[test]
fn as_of_rebuilds_the_graph_at_a_past_moment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("g.db");
    let mut s = Store::new(db::open(&path).unwrap(), PathBuf::from("/repo"));
    seed(&mut s);
    let t = cairn::util::now();
    // Shift history: the seed happened 100s ago, then one fact was replaced and an entity added.
    s.conn
        .execute_batch("UPDATE nodes SET created_at = created_at - 100; UPDATE observations SET created_at = created_at - 100; UPDATE edges SET created_at = created_at - 100;")
        .unwrap();
    let old: i64 = s
        .conn
        .query_row(
            "SELECT id FROM observations WHERE text LIKE 'Rate limited%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    s.supersede_observation(
        old,
        Some("Rate limited to 5 login attempts per minute per IP"),
        None,
    )
    .unwrap();
    remember(
        &mut s,
        json!({"entities": [{"id": "svc:later", "name": "Later"}]}),
    );
    drop(s);

    let past = Store::as_of(&path, t - 10, PathBuf::from("/repo")).unwrap();
    let out = past
        .recall("login attempts", RecallOpts::default())
        .unwrap();
    assert!(out.contains("20 login attempts"), "{out}");
    assert!(!out.contains("5 login attempts per"), "{out}");
    assert_eq!(past.resolve("svc:later").unwrap(), None);
    assert_eq!(past.resolve("auth").unwrap().as_deref(), Some("svc:auth"));
}

#[test]
fn tidy_retires_pr_noise_and_notes_on_long_closed_prs() {
    let mut s = store();
    remember(
        &mut s,
        json!({"entities": [
                 {"id": "pr:acme/shop#1", "type": "pull_request"},
                 {"id": "pr:acme/shop#2", "type": "pull_request"}],
               "observations": [
                 {"entity": "pr:acme/shop#1", "text": "Status: waiting on review"},
                 {"entity": "pr:acme/shop#1", "text": "Retries declines once"},
                 {"entity": "pr:acme/shop#1", "text": "2026-11-02: rebased on main"},
                 {"entity": "pr:acme/shop#2", "text": "Status: waiting on review"}]}),
    );
    let old = cairn::util::now() - 8 * 86_400;
    s.conn
        .execute_batch(&format!(
            "INSERT INTO observations(node_id, text, norm, created_at) VALUES
               ('pr:acme/shop#1', 'State: merged', 'state: merged', {old}),
               ('pr:acme/shop#1', 'Opened by @ina', 'opened by @ina', {old}),
               ('pr:acme/shop#2', 'State: merged', 'state: merged', {now});",
            now = cairn::util::now()
        ))
        .unwrap();
    let plan = s.tidy(false).unwrap();
    assert_eq!(plan.len(), 3, "{plan:?}");
    s.tidy(true).unwrap();
    assert!(s.tidy(false).unwrap().is_empty());
    let live = |id: &str| -> Vec<String> {
        s.conn
            .prepare(
                "SELECT text FROM observations WHERE node_id = ?1 AND valid_to IS NULL ORDER BY id",
            )
            .unwrap()
            .query_map([id], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        live("pr:acme/shop#1"),
        ["Retries declines once", "State: merged"]
    );
    assert_eq!(
        live("pr:acme/shop#2").len(),
        2,
        "merged under a week ago: kept"
    );
}

#[test]
fn remember_rejects_pr_boilerplate() {
    let mut s = store();
    let input: RememberIn = serde_json::from_value(
        json!({"observations": [{"entity": "pr:acme/shop#1", "text": "Checks: CI passing"}]}),
    )
    .unwrap();
    assert!(
        s.remember(&input)
            .unwrap_err()
            .to_string()
            .contains("gh pr view")
    );
}
