#!/usr/bin/env python3
"""Analyze historical candidate generation from cached expanded queries."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any

KS = (1, 3, 6, 25)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--results", type=Path, required=True)
    parser.add_argument("--audit-labels", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    return parser.parse_args()


def read_jsonl(path: Path) -> list[dict[str, Any]]:
    return [json.loads(line) for line in path.open()]


def first_gold_rank(ids: list[str], gold: set[str]) -> int | None:
    return next((rank for rank, candidate_id in enumerate(ids, 1) if candidate_id in gold), None)


def metrics(rows: list[dict[str, Any]], field: str) -> dict[str, float]:
    total_gold = sum(len(row["gold"]) for row in rows)
    values = {}
    for k in KS:
        values[f"success@{k}"] = sum(
            bool(set(row[field][:k]) & set(row["gold"])) for row in rows
        ) / len(rows)
        values[f"r@{k}"] = sum(
            len(set(row[field][:k]) & set(row["gold"])) for row in rows
        ) / total_gold
    values["mrr"] = sum(
        1 / rank if (rank := first_gold_rank(row[field], set(row["gold"]))) else 0
        for row in rows
    ) / len(rows)
    return values


def percent(value: float) -> str:
    return f"{value * 100:.1f}%"


def table(rows: list[dict[str, Any]]) -> list[str]:
    baseline = metrics(rows, "baseline_ids")
    expanded = metrics(rows, "expanded_ids")
    lines = [
        "| Metric | Baseline hybrid | Original + expanded hybrid | Change |",
        "|---|---:|---:|---:|",
    ]
    for metric in [
        "success@1",
        "success@3",
        "success@6",
        "success@25",
        "r@1",
        "r@3",
        "r@6",
        "r@25",
        "mrr",
    ]:
        before = baseline[metric]
        after = expanded[metric]
        if metric == "mrr":
            lines.append(f"| MRR | {before:.3f} | {after:.3f} | {after - before:+.3f} |")
        else:
            lines.append(
                f"| {metric.upper()} | {percent(before)} | {percent(after)} | {(after - before) * 100:+.1f} pp |"
            )
    return lines


def paired_coverage(rows: list[dict[str, Any]]) -> tuple[int, int]:
    wins = losses = 0
    for row in rows:
        gold = set(row["gold"])
        baseline = bool(set(row["baseline_ids"][:25]) & gold)
        expanded = bool(set(row["expanded_ids"][:25]) & gold)
        wins += not baseline and expanded
        losses += baseline and not expanded
    return wins, losses


def gold_candidate_changes(rows: list[dict[str, Any]]) -> tuple[int, int]:
    gained = lost = 0
    for row in rows:
        gold = set(row["gold"])
        baseline = set(row["baseline_ids"][:25]) & gold
        expanded = set(row["expanded_ids"][:25]) & gold
        gained += len(expanded - baseline)
        lost += len(baseline - expanded)
    return gained, lost


def main() -> None:
    args = parse_args()
    rows = read_jsonl(args.results)
    labels = json.loads(args.audit_labels.read_text())
    clean = [row for row in rows if labels.get(row["query"]) == "clean"]
    exact_baselines = sum(row["baseline_matches_cached"] for row in rows)
    coverage_wins, coverage_losses = paired_coverage(rows)
    gold_gained, gold_lost = gold_candidate_changes(rows)
    coverage_win_queries = []
    coverage_loss_queries = []
    for row in rows:
        gold = set(row["gold"])
        baseline = bool(set(row["baseline_ids"][:25]) & gold)
        expanded = bool(set(row["expanded_ids"][:25]) & gold)
        if expanded and not baseline:
            coverage_win_queries.append(row["query"])
        elif baseline and not expanded:
            coverage_loss_queries.append(row["query"])
    report = [
        "# Historical query-expansion candidate generation",
        "",
        f"Each of the {len(rows)} cached original/expanded query pairs was rerun with hybrid search against `Store::as_of` at its recorded timestamp. The expanded run searched the original query followed by the expanded intent, with the same historical filter and limit 25.",
        "",
        f"Regenerated baseline top-25 lists exactly matched the cached replay export for {exact_baselines}/{len(rows)} queries.",
        "",
        "Candidate coverage below means Success@25: at least one next-write gold entity is present in the candidate pool.",
        "",
        "## All 60 time-stratified queries",
        "",
        *table(rows),
        "",
        f"Paired candidate-coverage changes: {coverage_wins} wins / {coverage_losses} losses. Gold candidates added: {gold_gained}; removed: {gold_lost}.",
        "",
        f"Coverage win: {', '.join(f'`{query}`' for query in coverage_win_queries) or 'none'}.",
        f"Coverage losses: {', '.join(f'`{query}`' for query in coverage_loss_queries) or 'none'}.",
        "",
        "R@25 rises while candidate coverage falls because expansion finds more gold entities inside already-covered multi-gold queries, but completely loses the last gold entity for two other queries. The longer expansion also damages exact identifiers: `PR 90004` falls out of the top 25 after unrelated gateway terms dominate.",
        "",
        "## Eight clean, non-noisy changed cases from the manual audit",
        "",
        *table(clean),
        "",
        "The clean subset is post-selected from earlier ranking changes and is diagnostic, not a generalization estimate.",
        "",
    ]
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text("\n".join(report))
    print(f"wrote {args.report}; baseline exact matches={exact_baselines}/{len(rows)}")


if __name__ == "__main__":
    main()
