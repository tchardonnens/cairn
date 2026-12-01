use cairn::db;
use cairn::relation_search::{Direction, search};
use cairn::store::{RememberIn, Store};
use serde_json::json;
use std::path::PathBuf;

fn store() -> Store {
    let mut store = Store::new(db::open_in_memory().unwrap(), PathBuf::from("/repo"));
    let input: RememberIn = serde_json::from_value(json!({
        "entities": [
            {"id": "svc:api", "name": "API", "type": "service"},
            {"id": "db:users", "name": "Users DB", "type": "database"},
            {"id": "project:migration", "name": "Credentials migration", "type": "project"},
            {"id": "task:backfill", "name": "Backfill worker", "type": "task"},
            {"id": "incident:checkout", "name": "Checkout incident", "type": "incident"},
            {"id": "pr:acme/shop#7", "name": "Retry checkout writes", "type": "pull_request"},
            {"id": "task:hotfix", "name": "Hotfix", "type": "task"},
            {"id": "task:cutover", "name": "Cutover", "type": "task"},
            {"id": "task:audit", "name": "Audit", "type": "task"}
        ],
        "observations": [
            {"entity": "svc:api", "text": "Serves public requests"},
            {"entity": "task:backfill", "text": "Copies legacy credentials"},
            {"entity": "pr:acme/shop#7", "text": "Retries failed writes"},
            {"entity": "task:audit", "text": "Must finish first"}
        ],
        "relations": [
            {"from": "svc:api", "rel": "depends_on", "to": "db:users"},
            {"from": "task:backfill", "rel": "part_of", "to": "project:migration"},
            {"from": "incident:checkout", "rel": "fixed_by", "to": "pr:acme/shop#7"},
            {"from": "incident:checkout", "rel": "fixed_by", "to": "task:hotfix"},
            {"from": "task:audit", "rel": "blocks", "to": "task:cutover"},
            {"from": "task:backfill", "rel": "depends_on", "to": "task:cutover"}
        ]
    }))
    .unwrap();
    store.remember(&input).unwrap();
    store
}

#[test]
fn preserves_incoming_and_outgoing_direction() {
    let store = store();

    let incoming = search(&store, "what depends on Users DB?", 10).unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(incoming[0].entity_id, "svc:api");
    assert_eq!(incoming[0].relation, "depends_on");
    assert_eq!(incoming[0].direction, Direction::Incoming);
    assert!(!incoming[0].fact_ids.is_empty());

    let outgoing = search(&store, "what does API depend on?", 10).unwrap();
    assert_eq!(outgoing.len(), 1);
    assert_eq!(outgoing[0].entity_id, "db:users");
    assert_eq!(outgoing[0].direction, Direction::Outgoing);
}

#[test]
fn uses_live_relation_labels_without_crossing_to_other_edges() {
    let store = store();
    let hits = search(&store, "what blocks Cutover?", 10).unwrap();
    assert_eq!(
        hits.iter()
            .map(|hit| hit.entity_id.as_str())
            .collect::<Vec<_>>(),
        ["task:audit"]
    );
    assert!(hits.iter().all(|hit| hit.relation == "blocks"));
}

#[test]
fn handles_part_of_and_inverse_by_relations() {
    let store = store();

    let parts = search(&store, "what is part of Credentials migration?", 10).unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].entity_id, "task:backfill");
    assert_eq!(parts[0].direction, Direction::Incoming);

    let fixes = search(&store, "which PR fixed Checkout incident?", 10).unwrap();
    assert_eq!(fixes.len(), 2);
    assert_eq!(fixes[0].entity_id, "pr:acme/shop#7");
    assert_eq!(fixes[0].relation, "fixed_by");
    assert_eq!(fixes[0].direction, Direction::Outgoing);
    assert_eq!(fixes[0].fact_ids.len(), 1);
}

#[test]
fn abstains_for_non_relation_queries_and_unknown_entities() {
    let store = store();
    assert!(
        search(&store, "tell me about checkout performance", 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        search(&store, "what depends on Missing DB?", 10)
            .unwrap()
            .is_empty()
    );
}
