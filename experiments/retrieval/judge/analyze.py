#!/usr/bin/env python3
"""Compare three frozen rankings against independent medium-model relevance scores."""

from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
from typing import Any

SUCCESS_THRESHOLD = 7
EXPECTED_FUSION = {
    "baseline": 2.0,
    "exact": 0.0,
    "keyword": 0.5,
    "semantic": 0.0,
    "size_penalty": 0.05,
}


def parse_args() -> argparse.Namespace:
    root = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", type=Path, default=Path("/tmp/cairn-rerank-300-v2.jsonl"))
    parser.add_argument("--subset", type=Path, default=root.parent / "llm/results/mistral-small-60.jsonl")
    parser.add_argument("--conditional", type=Path, default=root.parent / "llm/results/conditional-results.json")
    parser.add_argument("--fusion", type=Path, default=root.parent / "results.json")
    parser.add_argument("--judgments", type=Path, default=root / "results/judgments.jsonl")
    parser.add_argument("--challenge-round-1", type=Path, default=root / "results/challenge-round-1.json")
    parser.add_argument("--challenge-round-2", type=Path, default=root / "results/challenge-round-2.json")
    parser.add_argument("--challenge-round-3", type=Path, default=root / "results/challenge-round-3.json")
    parser.add_argument("--json-out", type=Path, default=root / "results/comparison.json")
    parser.add_argument("--report", type=Path, default=root / "results/report.md")
    return parser.parse_args()


def read_jsonl(path: Path) -> list[dict[str, Any]]:
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def source_map(path: Path) -> dict[tuple[int, str, str], dict[str, Any]]:
    rows = read_jsonl(path)
    return {(int(row["timestamp"]), str(row["session"]), row["query"]): row for row in rows}


def fusion_ranking(row: dict[str, Any], config: dict[str, float]) -> list[str]:
    candidates = row["candidates"]
    max_score = max((float(candidate.get("score") or 0.0) for candidate in candidates), default=1.0) or 1.0

    def score(candidate: dict[str, Any]) -> float:
        ranks = candidate.get("channel_ranks") or {}
        keyword = ranks.get("keyword")
        facts = max(0, int((candidate.get("context") or {}).get("fact_count") or 0))
        return (
            config["baseline"] * float(candidate.get("score") or 0.0) / max_score
            + config["keyword"] * (0.0 if keyword is None else 1.0 / int(keyword))
            - config["size_penalty"] * math.log1p(facts)
        )

    head = sorted(candidates[:3], key=lambda candidate: (-score(candidate), candidate["rank"], candidate["id"]))
    return [candidate["id"] for candidate in head + candidates[3:]]


def dcg(scores: list[int]) -> float:
    return sum(score / math.log2(rank + 1) for rank, score in enumerate(scores, 1))


def metrics(rows: list[dict[str, Any]], field: str) -> dict[str, float]:
    top_scores = [row["scores"][row[field][0]] for row in rows]
    ndcgs = []
    for row in rows:
        scores = [row["scores"][candidate_id] for candidate_id in row[field][:3]]
        ideal = dcg(sorted(row["scores"].values(), reverse=True))
        ndcgs.append(dcg(scores) / ideal if ideal else 0.0)
    return {
        "mean_top1_score": sum(top_scores) / len(top_scores),
        "judge_success@1": sum(score >= SUCCESS_THRESHOLD for score in top_scores) / len(top_scores),
        "ndcg@3": sum(ndcgs) / len(ndcgs),
    }


def agreement_examples(rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
    candidates = []
    for row in rows:
        gold = set(row["gold"])
        for candidate_id in row["baseline"][:3]:
            verdict = row["judgments"][candidate_id]
            score = verdict["score"]
            agrees = (score >= SUCCESS_THRESHOLD) == (candidate_id in gold)
            candidates.append({
                "query": row["query"],
                "candidate": candidate_id,
                "score": score,
                "gold_proxy": candidate_id in gold,
                "agreement": agrees,
                "rationale": verdict["rationale"],
                "doubtful": bool(verdict["doubtful"]),
                "doubt_reason": verdict["doubt_reason"],
            })
    def unique(items: list[dict[str, Any]], limit: int, used: set[str]) -> list[dict[str, Any]]:
        selected = []
        for item in items:
            if item["query"] in used:
                continue
            selected.append(item)
            used.add(item["query"])
            if len(selected) == limit:
                break
        return selected

    used: set[str] = set()
    high = unique(sorted(
        (item for item in candidates if item["agreement"] and item["gold_proxy"] and not item["doubtful"]),
        key=lambda item: (-item["score"], item["query"], item["candidate"]),
    ), 2, used)
    low = unique(sorted(
        (item for item in candidates if item["agreement"] and not item["gold_proxy"] and not item["doubtful"]),
        key=lambda item: (item["score"], item["query"], item["candidate"]),
    ), 2, used)
    doubtful = unique(sorted(
        (item for item in candidates if item["doubtful"] or not item["agreement"]),
        key=lambda item: (not item["doubtful"], -abs(item["score"] - SUCCESS_THRESHOLD), item["query"]),
    ), 1, used)
    return high + low + doubtful


def pct(value: float) -> str:
    return f"{100 * value:.1f}%"


def main() -> None:
    args = parse_args()
    subset = read_jsonl(args.subset)
    judgments = read_jsonl(args.judgments)
    conditional = json.loads(args.conditional.read_text())["queries"]
    source = source_map(args.source)
    fusion = json.loads(args.fusion.read_text())["frozen_fusion"]
    config = fusion["config"]
    if config != EXPECTED_FUSION or not fusion["robust"]:
        raise ValueError(f"frozen fusion drifted: {config!r}, robust={fusion['robust']}")
    if not (len(subset) == len(judgments) == len(conditional) == 60):
        raise ValueError("expected 60 aligned rows")

    rows = []
    for index, (selected, judged, promoted) in enumerate(zip(subset, judgments, conditional, strict=True)):
        if not (
            selected["sample_index"] == judged["sample_index"] == promoted["sample_index"] == index
            and selected["query"] == judged["query"] == promoted["query"]
        ):
            raise ValueError(f"row alignment failed at {index}")
        source_row = source[(int(selected["timestamp"]), str(selected["session"]), selected["query"])]
        top_three = selected["baseline_ids"][:3]
        if set(judged["judgments"]) != set(top_three):
            raise ValueError(f"judgment candidate drift at {index}")
        frozen = fusion_ranking(source_row, config)
        safe = promoted["conditional_rerank_scores_always"]
        if set(frozen[:3]) != set(top_three) or set(safe[:3]) != set(top_three):
            raise ValueError(f"top-three safety invariant failed at {index}")
        rows.append({
            "sample_index": index,
            "query": selected["query"],
            "gold": selected["gold"],
            "baseline": selected["baseline_ids"],
            "calibrated_fusion": frozen,
            "safe_llm_promotion": safe,
            "scores": {candidate_id: verdict["score"] for candidate_id, verdict in judged["judgments"].items()},
            "judgments": judged["judgments"],
        })

    variants = {
        "baseline": metrics(rows, "baseline"),
        "calibrated_fusion": metrics(rows, "calibrated_fusion"),
        "safe_llm_promotion": metrics(rows, "safe_llm_promotion"),
    }
    round1 = json.loads(args.challenge_round_1.read_text())
    round2 = json.loads(args.challenge_round_2.read_text())
    round3 = json.loads(args.challenge_round_3.read_text())
    doubtful_count = sum(
        verdict["doubtful"]
        for row in rows
        for verdict in row["judgments"].values()
    )
    examples = agreement_examples(rows)
    proxy_disagreements = sum(
        (score >= SUCCESS_THRESHOLD) != (candidate_id in set(row["gold"]))
        for row in rows
        for candidate_id, score in row["scores"].items()
    )
    threshold_adjacent = sum(
        score in {SUCCESS_THRESHOLD - 1, SUCCESS_THRESHOLD}
        for row in rows
        for score in row["scores"].values()
    )
    pairwise = {}
    for field in ("calibrated_fusion", "safe_llm_promotion"):
        wins = losses = changed = 0
        for row in rows:
            before, after = row["baseline"][0], row[field][0]
            changed += before != after
            wins += row["scores"][after] > row["scores"][before]
            losses += row["scores"][after] < row["scores"][before]
        pairwise[field] = {"changed": changed, "judge_wins": wins, "judge_losses": losses}
    result = {
        "model": "mistral-medium-latest",
        "dimension": "direct answer helpfulness of supplied evidence",
        "queries": len(rows),
        "candidate_judgments": len(rows) * 3,
        "success_threshold": SUCCESS_THRESHOLD,
        "fusion_config": config,
        "challenge": {
            "round_1_misses": round1["misses"],
            "round_2_misses": round2["misses"],
            "round_3_misses": round3["misses"],
            "judgments_per_round": round3["judgments"],
            "fixes": [
                "clarified that broad topical context with no usable answer may score 0-2",
                "forbade inferring answers from filenames and required concrete evidence for compound queries",
            ],
        },
        "variants": variants,
        "doubtful_verdicts": doubtful_count,
        "threshold_adjacent_verdicts": threshold_adjacent,
        "next_write_proxy_disagreements": proxy_disagreements,
        "pairwise_top1": pairwise,
        "agreement_examples": examples,
        "rows": rows,
    }
    args.json_out.write_text(json.dumps(result, indent=2, ensure_ascii=False, sort_keys=True) + "\n")

    lines = [
        "# Independent relevance-judge comparison",
        "",
        "`mistral-medium-latest` independently scored each baseline top-three candidate from 0–10 on one dimension: how directly its supplied ID/name/summary/facts would help answer the query. Multiple candidates may score ≥7. The judge did not see baseline rank, fusion score, small-model scores, or next-write gold labels.",
        "",
        f"Challenge calibration: round 1 had {round1['misses']}/{round1['judgments']} misses; round 2 had {round2['misses']}/{round2['judgments']} after clarifying broad topical context; round 3 had {round3['misses']}/{round3['judgments']} after forbidding filename inference and requiring concrete evidence for compound queries.",
        "",
        "## Results on the frozen deterministic 60-query subset",
        "",
        "| Ranking | Mean top-1 relevance (0–10) | Judge-success@1 (score ≥7) | nDCG@3 |",
        "|---|---:|---:|---:|",
    ]
    labels = {
        "baseline": "Baseline",
        "calibrated_fusion": "Frozen calibrated fusion",
        "safe_llm_promotion": "Safe small-LLM top-three promotion",
    }
    for name in ("baseline", "calibrated_fusion", "safe_llm_promotion"):
        values = variants[name]
        lines.append(
            f"| {labels[name]} | {values['mean_top1_score']:.2f} | {pct(values['judge_success@1'])} | {values['ndcg@3']:.3f} |"
        )
    lines.extend([
        "",
        "All variants contain the same top-three candidate set. nDCG@3 therefore measures ordering only. Gain is the raw 0–10 judge score with logarithmic rank discount.",
        "",
        f"The judge self-flagged {doubtful_count}/{len(rows) * 3} candidate verdicts as doubtful. "
        f"Another {threshold_adjacent} landed on the 6/7 decision boundary; {proxy_disagreements} disagreed with the noisy next-write label.",
        "",
        f"Pairwise top-1 changes: calibrated fusion changed {pairwise['calibrated_fusion']['changed']} queries with "
        f"{pairwise['calibrated_fusion']['judge_wins']} judge wins / {pairwise['calibrated_fusion']['judge_losses']} losses; "
        f"safe LLM promotion changed {pairwise['safe_llm_promotion']['changed']} with "
        f"{pairwise['safe_llm_promotion']['judge_wins']} wins / {pairwise['safe_llm_promotion']['judge_losses']} losses.",
        "",
        "## Five agreement-check examples",
        "",
        "Gold proxy means the entity was written before the next recall; it is shown only as an agreement check and was never supplied to the judge.",
        "",
        "| Query | Candidate | Judge | Gold proxy | Rationale |",
        "|---|---|---:|---|---|",
    ])
    for example in examples:
        flag = " ⚠️" if example["doubtful"] or not example["agreement"] else ""
        reason = example["rationale"].replace("|", "\\|").replace("\n", " ")
        lines.append(
            f"| {example['query'].replace('|', '\\|')} | `{example['candidate']}` | {example['score']}/10{flag} | "
            f"{'yes' if example['gold_proxy'] else 'no'} | {reason} |"
        )
    lines.extend([
        "",
        "⚠️ marks a judge-self-flagged verdict or disagreement with the noisy next-write proxy. Inspect these before treating aggregate differences as ground truth.",
        "",
    ])
    args.report.write_text("\n".join(lines))
    print("\n".join(lines))


if __name__ == "__main__":
    main()
