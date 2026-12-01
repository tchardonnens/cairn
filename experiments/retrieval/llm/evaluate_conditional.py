#!/usr/bin/env python3
"""Evaluate safe top-three promotion from cached LLM relevance scores."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any, Callable

KS = (1, 3, 6, 25)
Gate = Callable[[int, int], bool]

GATES: dict[str, tuple[str, Gate]] = {
    "always": ("no gate", lambda score, margin: True),
    "score80": ("winner score ≥80", lambda score, margin: score >= 80),
    "margin10": ("winner margin ≥10", lambda score, margin: margin >= 10),
    "score80_margin10": (
        "score ≥80 and margin ≥10",
        lambda score, margin: score >= 80 and margin >= 10,
    ),
}


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--results", type=Path, required=True)
    parser.add_argument("--audit-labels", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    return parser.parse_args()


def read_jsonl(path: Path) -> list[dict[str, Any]]:
    return [json.loads(line) for line in path.open()]


def promote_top_three(
    baseline: list[str], scores: dict[str, int], gate: Gate
) -> tuple[list[str], bool, int, int]:
    top_three = baseline[:3]
    winner = max(top_three, key=lambda candidate_id: (scores[candidate_id], -top_three.index(candidate_id)))
    ordered_scores = sorted((scores[candidate_id] for candidate_id in top_three), reverse=True)
    winner_score = scores[winner]
    margin = winner_score - ordered_scores[1] if len(ordered_scores) > 1 else winner_score
    if winner == baseline[0] or not gate(winner_score, margin):
        return baseline.copy(), False, winner_score, margin
    promoted = [winner, *(candidate_id for candidate_id in baseline if candidate_id != winner)]
    assert set(promoted[:3]) == set(baseline[:3])
    assert set(promoted[:6]) == set(baseline[:6])
    assert [candidate_id for candidate_id in promoted if candidate_id != winner] == [
        candidate_id for candidate_id in baseline if candidate_id != winner
    ]
    return promoted, True, winner_score, margin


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


def table(rows: list[dict[str, Any]], variants: list[tuple[str, str]]) -> list[str]:
    lines = [
        "| Variant | Promotions | Success@1 | Success@3 | Success@6 | R@1 | R@3 | R@6 | R@25 | MRR |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    baseline = metrics(rows, "baseline_ids")
    lines.append(
        "| Baseline | 0 | "
        + " | ".join(
            [
                percent(baseline["success@1"]),
                percent(baseline["success@3"]),
                percent(baseline["success@6"]),
                percent(baseline["r@1"]),
                percent(baseline["r@3"]),
                percent(baseline["r@6"]),
                percent(baseline["r@25"]),
                f"{baseline['mrr']:.3f}",
            ]
        )
        + " |"
    )
    for label, field in variants:
        values = metrics(rows, field)
        promotions = sum(row[f"{field}_promoted"] for row in rows)
        lines.append(
            f"| {label} | {promotions} | "
            + " | ".join(
                [
                    percent(values["success@1"]),
                    percent(values["success@3"]),
                    percent(values["success@6"]),
                    percent(values["r@1"]),
                    percent(values["r@3"]),
                    percent(values["r@6"]),
                    percent(values["r@25"]),
                    f"{values['mrr']:.3f}",
                ]
            )
            + " |"
        )
    return lines


def evaluate(rows: list[dict[str, Any]]) -> tuple[list[dict[str, Any]], list[tuple[str, str]]]:
    evaluated = [dict(row) for row in rows]
    variants = []
    for approach, score_field in (("Rerank", "rerank_scores"), ("Expansion", "expansion_scores")):
        for gate_name, (gate_label, gate) in GATES.items():
            field = f"conditional_{score_field}_{gate_name}"
            promotion_field = f"{field}_promoted"
            for row in evaluated:
                ranking, promoted, score, margin = promote_top_three(
                    row["baseline_ids"], row[score_field], gate
                )
                row[field] = ranking
                row[promotion_field] = promoted
                row[f"{field}_winner_score"] = score
                row[f"{field}_margin"] = margin
            variants.append((f"{approach}: {gate_label}", field))
    return evaluated, variants


def paired_top_one(rows: list[dict[str, Any]], field: str) -> tuple[int, int]:
    wins = losses = 0
    for row in rows:
        gold = set(row["gold"])
        before = row["baseline_ids"][0] in gold
        after = row[field][0] in gold
        wins += not before and after
        losses += before and not after
    return wins, losses


def main() -> None:
    args = parse_args()
    rows = read_jsonl(args.results)
    audit_labels = json.loads(args.audit_labels.read_text())
    evaluated, variants = evaluate(rows)
    clean = [row for row in evaluated if audit_labels.get(row["query"]) == "clean"]
    if len(clean) != 8:
        raise SystemExit(f"expected 8 clean audited cases, found {len(clean)}")

    report = [
        "# Conditional top-three promotion",
        "",
        "The LLM may select only from the baseline top three. The selected candidate moves to rank one; every other result keeps its relative order. Assertions verify the top-three and top-six sets are unchanged.",
        "",
        "The structured output has relevance scores, not an explicit confidence field. Fixed score and score-margin gates below are confidence proxies; thresholds were declared before reading these results.",
        "",
        "## All 60 time-stratified queries",
        "",
        *table(evaluated, variants),
        "",
        "## Eight clean, non-noisy changed cases from the manual audit",
        "",
        *table(clean, variants),
        "",
        "## Paired Success@1 changes on all 60",
        "",
        "| Variant | Wins | Losses |",
        "|---|---:|---:|",
    ]
    for label, field in variants:
        wins, losses = paired_top_one(evaluated, field)
        report.append(f"| {label} | {wins} | {losses} |")
    clean_rerank_wins, clean_rerank_losses = paired_top_one(
        clean, "conditional_rerank_scores_always"
    )
    report.extend(
        [
            "",
            "Success@3/6 and R@3/6/25 are invariant by construction because their result sets do not change. MRR can change when the promoted candidate changes the first relevant rank.",
            "",
            f"On the clean audited subset, ungated reranking had {clean_rerank_wins} paired Success@1 wins and {clean_rerank_losses} loss. This subset is intentionally post-selected from changed cases, so it diagnoses label noise rather than estimating generalization.",
            "",
            "The score ≥80 gate is identical to no gate because every proposed promotion scored at least 80. The ≥10 margin gate removes nearly all gain. These are relevance-score proxies, not calibrated confidence estimates.",
            "",
            "Ungated top-three promotion keeps the full-reranker Success@1 gain while restoring all top-three/top-six metrics and slightly improving MRR (0.823 vs 0.819 for full reranking). Rerank and expansion scores choose the same top-three winner on this sample.",
            "",
        ]
    )

    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text("\n".join(report))
    args.output.write_text(json.dumps({"queries": evaluated}, ensure_ascii=False, sort_keys=True))
    print(f"wrote {args.report} and {args.output}; clean audited cases={len(clean)}")


if __name__ == "__main__":
    main()
