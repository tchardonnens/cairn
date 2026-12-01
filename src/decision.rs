//! Optional Jev-style decision-model reranking for the existing top three results.

use crate::db::Result;
use crate::store::Store;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

const LABELS: [&str; 3] = ["a", "b", "c"];

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Disabled,
    Keep,
    Promote(String),
    Failed(String),
}

#[derive(Serialize)]
struct Request {
    model: &'static str,
    state: String,
    questions: HashMap<String, Question>,
}

#[derive(Serialize)]
struct Question {
    #[serde(rename = "type")]
    kind: &'static str,
    instructions: &'static str,
    criteria: HashMap<String, String>,
}

#[derive(Deserialize)]
struct Response {
    answers: HashMap<String, Answer>,
}

#[derive(Deserialize)]
struct Answer {
    choice: String,
    confidence: f64,
}

struct Settings {
    url: String,
    threshold: f64,
    agent: ureq::Agent,
}

static SETTINGS: OnceLock<std::result::Result<Settings, String>> = OnceLock::new();

pub fn rerank(
    store: &Store,
    query: &str,
    seeds: &[(String, f64)],
    matched: &HashMap<String, Vec<i64>>,
) -> Outcome {
    let settings = match SETTINGS.get_or_init(settings) {
        Ok(settings) => settings,
        Err(why) if why == "off" => return Outcome::Disabled,
        Err(why) => return Outcome::Failed(why.clone()),
    };
    let candidates: Vec<String> = seeds.iter().take(3).map(|(id, _)| id.clone()).collect();
    if candidates.len() < 2 {
        return Outcome::Keep;
    }
    let payload = match request(store, query, &candidates, matched) {
        Ok(payload) => payload,
        Err(err) => return Outcome::Failed(format!("building decision request: {err}")),
    };
    let response = settings
        .agent
        .post(&settings.url)
        .set("Content-Type", "application/json")
        .send_json(payload)
        .map_err(|err| format!("decision request failed: {err}"))
        .and_then(|response| {
            response
                .into_json::<Response>()
                .map_err(|err| format!("invalid decision response: {err}"))
        });
    match response.and_then(|response| choose(response, &candidates, settings.threshold)) {
        Ok(Some(id)) => Outcome::Promote(id),
        Ok(None) => Outcome::Keep,
        Err(why) => Outcome::Failed(why),
    }
}

fn settings() -> std::result::Result<Settings, String> {
    let mut url = match std::env::var("CAIRN_DECISION_URL") {
        Ok(url) if !url.trim().is_empty() => url.trim().trim_end_matches('/').to_string(),
        _ => return Err("off".into()),
    };
    if !url.ends_with("/v1/decisions") {
        url.push_str("/v1/decisions");
    }
    url::Url::parse(&url).map_err(|err| format!("invalid CAIRN_DECISION_URL: {err}"))?;
    let threshold = env_number("CAIRN_DECISION_MIN_CONFIDENCE", 0.5)?;
    if !(0.0..=1.0).contains(&threshold) {
        return Err("CAIRN_DECISION_MIN_CONFIDENCE must be between 0 and 1".into());
    }
    let timeout_ms = env_number("CAIRN_DECISION_TIMEOUT_MS", 750.0)?;
    if !(1.0..=60_000.0).contains(&timeout_ms) {
        return Err("CAIRN_DECISION_TIMEOUT_MS must be between 1 and 60000".into());
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(timeout_ms as u64))
        .try_proxy_from_env(true)
        .build();
    Ok(Settings {
        url,
        threshold,
        agent,
    })
}

fn env_number(name: &str, default: f64) -> std::result::Result<f64, String> {
    match std::env::var(name) {
        Ok(value) => value
            .parse()
            .map_err(|_| format!("{name} must be a number")),
        Err(_) => Ok(default),
    }
}

fn request(
    store: &Store,
    query: &str,
    candidates: &[String],
    matched: &HashMap<String, Vec<i64>>,
) -> Result<Request> {
    let mut criteria = HashMap::new();
    let mut state = format!("User query:\n{query}\n\nCandidates:");
    for (label, id) in LABELS.iter().zip(candidates) {
        let text = candidate_text(store, id, matched.get(id).map(Vec::as_slice).unwrap_or(&[]))?;
        state.push_str(&format!("\n\nCandidate {}:\n{text}", label.to_uppercase()));
        criteria.insert((*label).to_string(), text);
    }
    criteria.insert(
        "none".into(),
        "None directly provides useful evidence for the query.".into(),
    );
    Ok(Request {
        model: "systemone",
        state,
        questions: HashMap::from([(
            "best".into(),
            Question {
                kind: "choice",
                instructions: "Which candidate most directly helps answer the user query? Prefer concrete evidence for the main intent. Do not select a candidate merely for sharing a stray word. Choose none when no candidate directly helps.",
                criteria,
            },
        )]),
    })
}

fn candidate_text(store: &Store, id: &str, matched: &[i64]) -> Result<String> {
    let (name, kind, summary): (String, String, Option<String>) = store
        .conn
        .prepare_cached("SELECT name, type, summary FROM nodes WHERE id = ?1")?
        .query_row([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    let mut out = format!("{id} — {name} ({kind})");
    if let Some(summary) = summary.filter(|summary| !summary.is_empty()) {
        out.push_str(&format!("\n{summary}"));
    }
    let mut facts = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut by_id = store.conn.prepare_cached(
        "SELECT text FROM observations WHERE id = ?1 AND node_id = ?2 AND valid_to IS NULL",
    )?;
    for fact_id in matched.iter().take(4) {
        if let Some(text) = by_id
            .query_row(rusqlite::params![fact_id, id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        {
            seen.insert(*fact_id);
            facts.push(text);
        }
    }
    if facts.len() < 4 {
        let mut recent = store.conn.prepare_cached(
            "SELECT id, text FROM observations WHERE node_id = ?1 AND valid_to IS NULL
             ORDER BY created_at DESC, id DESC LIMIT 8",
        )?;
        for row in recent.query_map([id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })? {
            let (fact_id, text) = row?;
            if seen.insert(fact_id) {
                facts.push(text);
                if facts.len() == 4 {
                    break;
                }
            }
        }
    }
    for fact in facts {
        out.push_str(&format!("\n- {fact}"));
    }
    out.truncate(out.floor_char_boundary(2400));
    Ok(out)
}

fn choose(
    response: Response,
    candidates: &[String],
    threshold: f64,
) -> std::result::Result<Option<String>, String> {
    let answer = response
        .answers
        .get("best")
        .ok_or("decision response has no `best` answer")?;
    if !answer.confidence.is_finite() || !(0.0..=1.0).contains(&answer.confidence) {
        return Err("decision response confidence is outside [0, 1]".into());
    }
    if answer.choice == "none" || answer.confidence < threshold {
        return Ok(None);
    }
    let index = LABELS
        .iter()
        .position(|label| *label == answer.choice)
        .ok_or_else(|| format!("decision response chose unknown option `{}`", answer.choice))?;
    candidates
        .get(index)
        .cloned()
        .map(Some)
        .ok_or("decision response chose a missing candidate".into())
}

use rusqlite::OptionalExtension as _;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn response(choice: &str, confidence: f64) -> Response {
        serde_json::from_value(json!({
            "answers": {"best": {"choice": choice, "confidence": confidence}}
        }))
        .unwrap()
    }

    #[test]
    fn parses_observed_jevstral_choice_contract() {
        // Contract observed from JevStral /v1/decisions on 2026-12-02.
        let candidates = vec!["a-id".into(), "b-id".into(), "c-id".into()];
        assert_eq!(
            choose(response("b", 0.72), &candidates, 0.5).unwrap(),
            Some("b-id".into())
        );
        assert_eq!(
            choose(response("none", 0.9), &candidates, 0.5).unwrap(),
            None
        );
        assert_eq!(choose(response("a", 0.49), &candidates, 0.5).unwrap(), None);
    }

    #[test]
    fn rejects_invalid_external_values() {
        let candidates = vec!["a-id".into(), "b-id".into(), "c-id".into()];
        assert!(choose(response("other", 0.9), &candidates, 0.5).is_err());
        assert!(choose(response("a", 2.0), &candidates, 0.5).is_err());
    }
}
