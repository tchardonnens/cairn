use cairn::db;
use cairn::search::{Filter, Mode, SearchOpts, search};
use cairn::store::{RecallOpts, RememberIn, Store};
use serde_json::json;

fn graph() -> Store {
    let mut store = Store::new(db::open_in_memory().unwrap(), ".".into());
    let input: RememberIn = serde_json::from_value(json!({
        "entities": [
            {"id": "svc:api", "name": "API", "type": "service"},
            {"id": "db:users", "name": "Users DB", "type": "database"},
            {"id": "incident:checkout", "name": "Checkout incident", "type": "incident"},
            {"id": "pr:acme/shop#7", "name": "Retry checkout writes", "type": "pull_request"},
            {"id": "a:hotfix", "name": "Earlier hotfix", "type": "task"},
            {"id": "task:hotfix", "name": "Hotfix", "type": "task"}
        ],
        "observations": [
            {"entity": "svc:api", "text": "Serves requests"},
            {"entity": "pr:acme/shop#7", "text": "Retries failed writes"}
        ],
        "relations": [
            {"from": "svc:api", "rel": "depends_on", "to": "db:users"},
            {"from": "svc:api", "rel": "changed_by", "to": "pr:acme/shop#7"},
            {"from": "incident:checkout", "rel": "fixed_by", "to": "pr:acme/shop#7"},
            {"from": "incident:checkout", "rel": "fixed_by", "to": "a:hotfix"},
            {"from": "incident:checkout", "rel": "fixed_by", "to": "task:hotfix"}
        ]
    }))
    .unwrap();
    store.remember(&input).unwrap();
    store
}

#[test]
fn hybrid_routes_relation_queries_before_fuzzy_text_search() {
    let store = graph();
    let hits = search(
        &store,
        "what depends on Users DB?",
        &SearchOpts {
            mode: Mode::Hybrid,
            limit: 6,
            filter: &Filter::default(),
            case_sensitive: false,
        },
    )
    .unwrap();
    assert_eq!(hits.seeds[0].0, "svc:api");
    assert_eq!(hits.via["svc:api"], ["relation"]);

    let out = store
        .recall("which PR fixed Checkout incident?", RecallOpts::default())
        .unwrap();
    let pr = out.find("pr:acme/shop#7").unwrap();
    let task = out.find("task:hotfix").unwrap();
    assert!(pr < task, "{out}");
    assert!(out.contains("← fixed_by ← Checkout incident"), "{out}");
}

#[test]
fn relation_routes_respect_entity_filters() {
    let store = graph();
    let hits = search(
        &store,
        "which PR fixed Checkout incident?",
        &SearchOpts {
            mode: Mode::Hybrid,
            limit: 6,
            filter: &serde_json::from_value(json!({"type": "pull_request"})).unwrap(),
            case_sensitive: false,
        },
    )
    .unwrap();
    assert_eq!(hits.seeds, [("pr:acme/shop#7".into(), 102.0)]);
}

#[test]
fn status_questions_do_not_take_the_active_inverse_route() {
    let store = graph();
    let hits = search(
        &store,
        "what changed in API?",
        &SearchOpts {
            mode: Mode::Hybrid,
            limit: 6,
            filter: &Filter::default(),
            case_sensitive: false,
        },
    )
    .unwrap();
    assert_eq!(hits.seeds[0].0, "svc:api");
    assert_ne!(hits.via["svc:api"], ["relation"]);
}

#[test]
fn filters_apply_before_relation_candidates_are_truncated() {
    let store = graph();
    let hits = search(
        &store,
        "what fixed Checkout incident?",
        &SearchOpts {
            mode: Mode::Hybrid,
            limit: 1,
            filter: &serde_json::from_value(json!({"type": "pull_request"})).unwrap(),
            case_sensitive: false,
        },
    )
    .unwrap();
    assert_eq!(hits.seeds, [("pr:acme/shop#7".into(), 92.0)]);
    assert_eq!(hits.via["pr:acme/shop#7"], ["relation"]);
}

#[test]
fn matching_relation_renders_first_past_the_general_edge_cap() {
    let mut store = graph();
    let mut entities = Vec::new();
    let mut relations = Vec::new();
    for i in 0..16 {
        entities.push(json!({
            "id": format!("db:clutter-{i}"),
            "name": format!("Clutter {i}"),
            "type": "database"
        }));
        relations.push(json!({
            "from": "svc:api",
            "rel": "depends_on",
            "to": format!("db:clutter-{i}")
        }));
    }
    entities.push(json!({"id": "db:target", "name": "Target DB", "type": "database"}));
    relations.push(json!({"from": "svc:api", "rel": "depends_on", "to": "db:target"}));
    let input: RememberIn = serde_json::from_value(json!({
        "entities": entities,
        "relations": relations
    }))
    .unwrap();
    store.remember(&input).unwrap();

    let out = store
        .recall(
            "what depends on db:target?",
            RecallOpts {
                depth: 0,
                limit: 1,
                ..Default::default()
            },
        )
        .unwrap();
    let first_relation = out.lines().find(|line| line.starts_with('→')).unwrap();
    assert!(first_relation.contains("Target DB `db:target`"), "{out}");
}
