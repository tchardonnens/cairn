#!/usr/bin/env python3
"""Compare baseline, LLM reranking, and pool-only query expansion."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any

KS = (1, 3, 6, 25)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", type=Path, required=True)
    parser.add_argument("--results", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--inspection", type=Path, required=True)
    parser.add_argument("--inspect-count", type=int, default=10)
    return parser.parse_args()


def read_jsonl(path: Path) -> list[dict[str, Any]]:
    return [json.loads(line) for line in path.open()]


def row_key(row: dict[str, Any]) -> tuple[int, int, str]:
    return row["timestamp"], row["session"], row["query"]


def first_gold_rank(ids: list[str], gold: set[str]) -> int | None:
    return next((i for i, candidate_id in enumerate(ids, 1) if candidate_id in gold), None)


def metrics(rows: list[dict[str, Any]], field: str) -> dict[str, float]:
    total_gold = sum(len(row["gold"]) for row in rows)
    values: dict[str, float] = {}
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
    values["pool_coverage"] = sum(
        bool(set(row[field]) & set(row["gold"])) for row in rows
    ) / len(rows)
    return values


def paired_changes(rows: list[dict[str, Any]], field: str, k: int) -> tuple[int, int]:
    wins = losses = 0
    for row in rows:
        gold = set(row["gold"])
        baseline_hit = bool(set(row["baseline_ids"][:k]) & gold)
        changed_hit = bool(set(row[field][:k]) & gold)
        wins += not baseline_hit and changed_hit
        losses += baseline_hit and not changed_hit
    return wins, losses


def percent(value: float) -> str:
    return f"{value * 100:.1f}%"


def metric_table(all_metrics: dict[str, dict[str, float]]) -> list[str]:
    lines = [
        "| Metric | Baseline | LLM rerank | Query expansion* | Rerank Δ | Expansion Δ |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    for metric in ["success@1", "success@3", "success@6", "r@1", "r@6", "r@25", "mrr"]:
        baseline = all_metrics["baseline"][metric]
        rerank = all_metrics["rerank"][metric]
        expansion = all_metrics["expansion"][metric]
        if metric == "mrr":
            values = [f"{baseline:.3f}", f"{rerank:.3f}", f"{expansion:.3f}"]
            deltas = [f"{rerank - baseline:+.3f}", f"{expansion - baseline:+.3f}"]
        else:
            values = [percent(baseline), percent(rerank), percent(expansion)]
            deltas = [f"{(rerank - baseline) * 100:+.1f} pp", f"{(expansion - baseline) * 100:+.1f} pp"]
        lines.append(f"| {metric.upper()} | {' | '.join(values + deltas)} |")
    return lines


def candidate_label(candidate_id: str, source: dict[str, Any]) -> str:
    candidate = next((item for item in source["candidates"] if item["id"] == candidate_id), None)
    context = (candidate or {}).get("context") or {}
    name = context.get("name") or candidate_id
    return f"`{candidate_id}` — {name}"


def inspection_section(
    title: str,
    rows: list[tuple[int, dict[str, Any], dict[str, Any]]],
    count: int,
) -> list[str]:
    lines = [f"## {title}", ""]
    if not rows:
        return lines + ["None.", ""]
    for delta, result, source in rows[:count]:
        gold = set(result["gold"])
        baseline_rank = first_gold_rank(result["baseline_ids"], gold)
        rerank_rank = first_gold_rank(result["reranked_ids"], gold)
        lines.extend(
            [
                f"### {result['query']}",
                "",
                f"- Timestamp: `{result['timestamp']}`",
                f"- Gold proxy: {', '.join(candidate_label(item, source) for item in result['gold'])}",
                f"- Baseline first-gold rank: {baseline_rank or 'unreached'}",
                f"- Reranked first-gold rank: {rerank_rank or 'unreached'} ({delta:+d})",
                f"- Baseline top: {candidate_label(result['baseline_ids'][0], source)}",
                f"- Reranked top: {candidate_label(result['reranked_ids'][0], source)}",
                f"- Reranker reason: {result['rerank_reason']}",
                "- Label-noise review: **TODO**",
                "",
            ]
        )
    return lines


def main() -> None:
    args = parse_args()
    source_rows = {row_key(row): row for row in read_jsonl(args.input) if row.get("category") == "free_text"}
    results = read_jsonl(args.results)
    all_metrics = {
        "baseline": metrics(results, "baseline_ids"),
        "rerank": metrics(results, "reranked_ids"),
        "expansion": metrics(results, "expansion_ranked_ids"),
    }
    model = results[0]["model"]
    candidate_limit = results[0]["candidate_limit"]
    usage = {
        key: sum(row.get("usage", {}).get(key, 0) for row in results)
        for key in ("prompt_tokens", "completion_tokens", "total_tokens")
    }
    report = [
        "# LLM retrieval experiment",
        "",
        f"- Model: `{model}`",
        f"- Queries: {len(results)}, selected deterministically across time strata",
        f"- Reranked candidates per query: {candidate_limit}; remaining candidates keep baseline order",
        f"- API tokens: {usage['prompt_tokens']:,} prompt / {usage['completion_tokens']:,} completion",
        "",
        *metric_table(all_metrics),
        "",
        "\\* Query expansion was not sent back through historical Cairn retrieval. The model rewrote the intent, then ranked only the same existing candidate pool. It measures pool selection, not candidate-generation recall.",
        "",
        f"Paired Success@1 changes: reranker {paired_changes(results, 'reranked_ids', 1)[0]} wins / {paired_changes(results, 'reranked_ids', 1)[1]} losses; query expansion {paired_changes(results, 'expansion_ranked_ids', 1)[0]} wins / {paired_changes(results, 'expansion_ranked_ids', 1)[1]} losses.",
        "",
        f"Pool coverage: {percent(all_metrics['baseline']['pool_coverage'])}. R@25 cannot materially change because only the first {candidate_limit} candidates were reordered.",
        "",
    ]
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text("\n".join(report))

    changes = []
    for result in results:
        source = source_rows[row_key(result)]
        gold = set(result["gold"])
        baseline_rank = first_gold_rank(result["baseline_ids"], gold) or 10_000
        rerank_rank = first_gold_rank(result["reranked_ids"], gold) or 10_000
        changes.append((baseline_rank - rerank_rank, result, source))
    wins = sorted((item for item in changes if item[0] > 0), key=lambda item: -item[0])
    losses = sorted((item for item in changes if item[0] < 0), key=lambda item: item[0])
    inspection = [
        "# Reranking win/loss inspection",
        "",
        "Gold is the next-write proxy from replay, not human relevance. Fill the review after reading each query, gold entity, and top candidates.",
        "",
        *inspection_section("Wins", wins, args.inspect_count),
        *inspection_section("Losses", losses, args.inspect_count),
    ]
    args.inspection.write_text("\n".join(inspection))
    print(f"wrote {args.report} and {args.inspection}; wins={len(wins)} losses={len(losses)}")


if __name__ == "__main__":
    main()
