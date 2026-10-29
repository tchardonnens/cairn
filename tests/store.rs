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
    remember(&mut s, json!({"relations": rels}));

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
