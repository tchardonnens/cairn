# Independent relevance-judge comparison

`mistral-medium-latest` independently scored each baseline top-three candidate from 0–10 on one dimension: how directly its supplied ID/name/summary/facts would help answer the query. Multiple candidates may score ≥7. The judge did not see baseline rank, fusion score, small-model scores, or next-write gold labels.

Challenge calibration: round 1 had 4/15 misses; round 2 had 0/15 after clarifying broad topical context; round 3 had 0/15 after forbidding filename inference and requiring concrete evidence for compound queries.

## Results on the frozen deterministic 60-query subset

| Ranking | Mean top-1 relevance (0–10) | Judge-success@1 (score ≥7) | nDCG@3 |
|---|---:|---:|---:|
| Baseline | 8.07 | 80.0% | 0.919 |
| Frozen calibrated fusion | 8.82 | 88.3% | 0.946 |
| Safe small-LLM top-three promotion | 8.63 | 86.7% | 0.932 |

All variants contain the same top-three candidate set. nDCG@3 therefore measures ordering only. Gain is the raw 0–10 judge score with logarithmic rank discount.

The judge self-flagged 0/180 candidate verdicts as doubtful. Another 11 landed on the 6/7 decision boundary; 47 disagreed with the noisy next-write label.

Pairwise top-1 changes: calibrated fusion changed 10 queries with 7 judge wins / 0 losses; safe LLM promotion changed 9 with 6 wins / 2 losses.

## Five agreement-check examples

Gold proxy means the entity was written before the next recall; it is shown only as an agreement check and was never supplied to the judge.

| Query | Candidate | Judge | Gold proxy | Rationale |
|---|---|---:|---|---|
| "Blocked:" | `focus:connectors-as-org-reveals` | 10/10 | yes | The candidate's facts also contain the exact phrase 'Blocked: Secrets API prod identity (Quentin Verlhac)', directly matching the query. This is a direct, verbatim answer. |
| CON-2785 connectors-gateway ConnectorsAPIClient | `issue:con-2785` | 10/10 | yes | Candidate ID and name exactly match the query's issue identifier (CON-2785) and explicitly reference 'replace ConnectorsAPIClient with generated client'. This directly answers the lookup for the issue and its core subject. |
| MAIS eolienne connector-api version | `pr:mistralai/dashboard#84196` | 0/10 | no | The PR touches connectors-gateway and integrations but does not mention the eolienne connector-api or its version. No direct evidence of version information. |
| PR 62458 | `pr:mistralai/sre-infra#10994` | 0/10 | no | Candidate ID is a different PR (sre-infra#10994) and contains no evidence about PR 62458. No direct connection to the query. |
| cairn daemon transport closed | `project:cairn` | 0/10 ⚠️ | yes | No fact mentions 'transport closed' or any transport/connection error. The daemon facts cover rebuilds, version bumps, and UI integration, but none address transport closure. |

⚠️ marks a judge-self-flagged verdict or disagreement with the noisy next-write proxy. Inspect these before treating aggregate differences as ground truth.
