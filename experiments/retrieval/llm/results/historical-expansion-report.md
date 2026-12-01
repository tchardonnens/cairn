# Historical query-expansion candidate generation

Each of the 60 cached original/expanded query pairs was rerun with hybrid search against `Store::as_of` at its recorded timestamp. The expanded run searched the original query followed by the expanded intent, with the same historical filter and limit 25.

Regenerated baseline top-25 lists exactly matched the cached replay export for 60/60 queries.

Candidate coverage below means Success@25: at least one next-write gold entity is present in the candidate pool.

## All 60 time-stratified queries

| Metric | Baseline hybrid | Original + expanded hybrid | Change |
|---|---:|---:|---:|
| SUCCESS@1 | 70.0% | 61.7% | -8.3 pp |
| SUCCESS@3 | 85.0% | 76.7% | -8.3 pp |
| SUCCESS@6 | 91.7% | 85.0% | -6.7 pp |
| SUCCESS@25 | 95.0% | 93.3% | -1.7 pp |
| R@1 | 35.0% | 30.8% | -4.2 pp |
| R@3 | 48.3% | 44.2% | -4.2 pp |
| R@6 | 59.2% | 56.7% | -2.5 pp |
| R@25 | 69.2% | 73.3% | +4.2 pp |
| MRR | 0.781 | 0.704 | -0.078 |

Paired candidate-coverage changes: 1 wins / 2 losses. Gold candidates added: 10; removed: 5.

Coverage win: `focus:credentials-backfill-worker`.
Coverage losses: `connectors secrets migration cutover read path feature flags openbao_main remaining`, `PR 90004`.

R@25 rises while candidate coverage falls because expansion finds more gold entities inside already-covered multi-gold queries, but completely loses the last gold entity for two other queries. The longer expansion also damages exact identifiers: `PR 90004` falls out of the top 25 after unrelated gateway terms dominate.

## Eight clean, non-noisy changed cases from the manual audit

| Metric | Baseline hybrid | Original + expanded hybrid | Change |
|---|---:|---:|---:|
| SUCCESS@1 | 12.5% | 25.0% | +12.5 pp |
| SUCCESS@3 | 87.5% | 50.0% | -37.5 pp |
| SUCCESS@6 | 100.0% | 87.5% | -12.5 pp |
| SUCCESS@25 | 100.0% | 100.0% | +0.0 pp |
| R@1 | 7.7% | 15.4% | +7.7 pp |
| R@3 | 69.2% | 38.5% | -30.8 pp |
| R@6 | 92.3% | 84.6% | -7.7 pp |
| R@25 | 100.0% | 100.0% | +0.0 pp |
| MRR | 0.510 | 0.435 | -0.076 |

The clean subset is post-selected from earlier ranking changes and is diagnostic, not a generalization estimate.
