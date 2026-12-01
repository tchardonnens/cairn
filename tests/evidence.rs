use cairn::db;
use cairn::search::{self, Filter, Mode, SearchOpts};
use cairn::store::{RecallOpts, RememberIn, Store};
use serde_json::json;

#[test]
fn facts_keep_their_own_fused_score_and_render_in_relevance_order() {
    let mut store = Store::new(db::open_in_memory().unwrap(), ".".into());
    let input: RememberIn = serde_json::from_value(json!({
        "entities": [{"id": "svc:auth", "name": "Auth"}],
        "observations": [
            {"entity": "svc:auth", "text": "alpha beta"},
            {"entity": "svc:auth", "text": "alpha beta plus many unrelated filler terms here"}
        ]
    }))
    .unwrap();
    store.remember(&input).unwrap();

    let facts: Vec<(i64, String)> = store
        .conn
        .prepare("SELECT id, text FROM observations ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let concise = facts[0].0;
    let verbose = facts[1].0;
    let hits = search::search(
        &store,
        "alpha beta",
        &SearchOpts {
            mode: Mode::Keyword,
            limit: 6,
            filter: &Filter::default(),
            case_sensitive: false,
        },
    )
    .unwrap();

    assert!(hits.fact_scores[&concise] > hits.fact_scores[&verbose]);
    assert_eq!(hits.matched["svc:auth"], [concise, verbose]);

    let out = store
        .recall(
            "alpha beta",
            RecallOpts {
                mode: Mode::Keyword,
                ..RecallOpts::default()
            },
        )
        .unwrap();
    assert!(
        out.find("alpha beta").unwrap()
            < out
                .find("alpha beta plus many unrelated filler terms here")
                .unwrap(),
        "{out}"
    );
}

#[test]
fn renders_an_old_matched_fact_before_newer_unmatched_facts() {
    let mut store = Store::new(db::open_in_memory().unwrap(), ".".into());
    let mut observations = vec![json!({
        "entity": "project:large",
        "text": "The legacy implementation lives here",
        "source": "src/legacy.rs:42"
    })];
    observations.extend((0..205).map(|i| {
        json!({
            "entity": "project:large",
            "text": format!("Newer unrelated fact {i}")
        })
    }));
    let input: RememberIn = serde_json::from_value(json!({
        "entities": [{"id": "project:large", "name": "Large project"}],
        "observations": observations
    }))
    .unwrap();
    store.remember(&input).unwrap();

    let out = store
        .recall(
            "src/legacy.rs:42",
            RecallOpts {
                mode: Mode::Exact,
                depth: 0,
                ..RecallOpts::default()
            },
        )
        .unwrap();
    assert!(
        out.contains("The legacy implementation lives here"),
        "{out}"
    );
}
