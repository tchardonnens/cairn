#!/usr/bin/env python3
"""Evaluate leak-free rerankers on Cairn replay hard negatives."""

from __future__ import annotations

import argparse
import itertools
import json
import math
import re
import statistics
from collections import defaultdict
from pathlib import Path

KS = (1, 3, 6, 25)
CHANNELS = ("exact", "keyword", "semantic")
PREVIOUS_FUSION_CONFIGS = {
    "middle_selected": (0.5, 0.0, 1.0, 0.0, 0.1),
    "latest_selected": (2.0, 0.5, 0.5, 0.0, 0.05),
}
STOPWORDS = {
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has",
    "have", "how", "i", "in", "is", "it", "of", "on", "or", "our", "that",
    "the", "this", "to", "was", "we", "what", "when", "where", "which", "who",
    "why", "with",
}
TOKEN_RE = re.compile(r"[a-z0-9]+")


def tokens(text: str) -> set[str]:
    return {t for t in TOKEN_RE.findall(text.lower()) if t not in STOPWORDS and len(t) > 1}


def load_rows(path: Path) -> list[dict]:
    rows = [json.loads(line) for line in path.read_text().splitlines() if line.strip()]
    if not rows:
        raise ValueError(f"no rows in {path}")
    if any(row.get("schema_version") != 2 for row in rows):
        raise ValueError("expected replay negative schema_version 2")
    rows.sort(key=lambda row: (row["timestamp"], row.get("session", ""), row["query"]))
    return rows


def temporal_folds(rows: list[dict]) -> list[tuple[str, list[dict], list[dict]]]:
    timestamps = sorted({row["timestamp"] for row in rows})
    folds = []
    for train_ratio, test_ratio in ((0.4, 0.6), (0.6, 0.8), (0.8, 1.0)):
        train_end = timestamps[max(0, math.ceil(len(timestamps) * train_ratio) - 1)]
        test_end = timestamps[max(0, math.ceil(len(timestamps) * test_ratio) - 1)]
        train = [row for row in rows if row["timestamp"] <= train_end]
        test = [row for row in rows if train_end < row["timestamp"] <= test_end]
        if train and test:
            assert max(row["timestamp"] for row in train) < min(row["timestamp"] for row in test)
            folds.append((f"{int(train_ratio * 100)}-{int(test_ratio * 100)}%", train, test))
    if len(folds) < 2:
        raise ValueError("need at least two non-empty temporal folds")
    return folds


def candidate_text(candidate: dict) -> tuple[str, str]:
    context = candidate.get("context") or {}
    name = " ".join((candidate.get("id", ""), context.get("name") or ""))
    parts = [name, context.get("summary") or ""]
    for fact in context.get("facts") or []:
        parts.extend((fact.get("text") or "", fact.get("source") or ""))
    return name, " ".join(parts)


def base_features(row: dict, candidate: dict) -> dict[str, float]:
    if "_features" in candidate:
        return candidate["_features"]
    query_tokens = tokens(row["query"])
    name, full_text = candidate_text(candidate)
    name_tokens = tokens(name)
    full_tokens = tokens(full_text)
    overlap = query_tokens & full_tokens
    name_overlap = query_tokens & name_tokens
    ranks = candidate.get("channel_ranks") or {}
    context = candidate.get("context") or {}
    max_score = max((float(c.get("score", 0.0)) for c in row["candidates"]), default=1.0) or 1.0
    age_days = max(0.0, (row["timestamp"] - int(context.get("updated_at") or row["timestamp"])) / 86400.0)
    features = {
        "baseline_rr": 1.0 / max(1, int(candidate["rank"])),
        "score": float(candidate.get("score", 0.0)),
        "score_norm": float(candidate.get("score", 0.0)) / max_score,
        "channel_count": len(ranks) / len(CHANNELS),
        "query_recall": len(overlap) / max(1, len(query_tokens)),
        "name_recall": len(name_overlap) / max(1, len(query_tokens)),
        "jaccard": len(overlap) / max(1, len(query_tokens | full_tokens)),
        "phrase": float(bool(row["query"].strip()) and row["query"].lower() in full_text.lower()),
        "freshness": 1.0 / (1.0 + age_days / 30.0),
        "log_fact_count": math.log1p(max(0, int(context.get("fact_count") or 0))),
    }
    for channel in CHANNELS:
        rank = ranks.get(channel)
        features[f"{channel}_present"] = float(rank is not None)
        features[f"{channel}_rr"] = 0.0 if rank is None else 1.0 / int(rank)
    candidate["_features"] = features
    return features


def metrics(rows: list[dict], rankings: dict[int, list[dict]] | None = None) -> dict[str, float]:
    success = {k: 0 for k in (1, 3, 6)}
    found = {k: 0 for k in (1, 6, 25)}
    reciprocal = 0.0
    total_gold = sum(len(set(row["gold"])) for row in rows)
    for index, row in enumerate(rows):
        ranked = rankings[index] if rankings is not None else row["candidates"]
        ids = [candidate["id"] for candidate in ranked]
        gold = set(row["gold"])
        for k in success:
            success[k] += bool(gold & set(ids[:k]))
        for k in found:
            found[k] += len(gold & set(ids[:k]))
        first = next((rank for rank, entity in enumerate(ids, 1) if entity in gold), None)
        reciprocal += 0.0 if first is None else 1.0 / first
    count = len(rows)
    return {
        **{f"success@{k}": success[k] / count for k in success},
        **{f"r@{k}": found[k] / max(1, total_gold) for k in found},
        "mrr": reciprocal / count,
    }


def objective(result: dict[str, float]) -> float:
    return (result["success@1"] + result["mrr"]) / 2.0


def rank_rows(rows: list[dict], score, rerank_top: int = 3) -> dict[int, list[dict]]:
    rankings = {}
    for index, row in enumerate(rows):
        head = sorted(
            row["candidates"][:rerank_top],
            key=lambda candidate: (-score(row, candidate), candidate["rank"], candidate["id"]),
        )
        rankings[index] = head + row["candidates"][rerank_top:]
    return rankings


def fusion_configs():
    weights = (0.0, 0.5, 1.0, 2.0)
    for base, exact, keyword, semantic, size in itertools.product(
        weights, weights, weights, weights, (0.0, 0.025, 0.05, 0.1)
    ):
        if base + exact + keyword + semantic:
            yield (base, exact, keyword, semantic, size)


def fusion_score(config, row: dict, candidate: dict) -> float:
    base, exact, keyword, semantic, size = config
    features = base_features(row, candidate)
    return (
        base * features["score_norm"]
        + exact * features["exact_rr"]
        + keyword * features["keyword_rr"]
        + semantic * features["semantic_rr"]
        - size * features["log_fact_count"]
    )


def fit_fusion_config(train: list[dict]):
    best = None
    best_key = None
    for config in fusion_configs():
        result = metrics(train, rank_rows(train, lambda row, candidate: fusion_score(config, row, candidate)))
        key = (objective(result), result["success@3"], result["r@6"], tuple(-v for v in config))
        if best_key is None or key > best_key:
            best, best_key = config, key
    return best


def passes_gate(candidate: dict[str, float], baseline: dict[str, float]) -> bool:
    return (
        candidate["success@1"] >= baseline["success@1"]
        and candidate["success@6"] >= baseline["success@6"]
        and candidate["mrr"] >= baseline["mrr"]
        and (candidate["success@1"] > baseline["success@1"] or candidate["mrr"] > baseline["mrr"])
    )


def fit_fusion(train: list[dict]):
    fit, validation = split_inner(train)
    config = fit_fusion_config(fit)
    baseline = metrics(validation)
    candidate = metrics(validation, rank_rows(validation, lambda row, item: fusion_score(config, row, item)))
    return (config if passes_gate(candidate, baseline) else None), {"baseline": baseline, "candidate": candidate}


class LinearRanker:
    def __init__(self, feature_names: list[str], means: list[float], scales: list[float], weights: list[float], l2: float):
        self.feature_names = feature_names
        self.means = means
        self.scales = scales
        self.weights = weights
        self.l2 = l2

    def vector(self, row: dict, candidate: dict) -> list[float]:
        raw = dict(base_features(row, candidate))
        kind = (candidate.get("context") or {}).get("type") or ""
        raw.update({name: float(name == f"type={kind}") for name in self.feature_names if name.startswith("type=")})
        return [(raw.get(name, 0.0) - mean) / scale for name, mean, scale in zip(self.feature_names, self.means, self.scales)]

    def score(self, row: dict, candidate: dict) -> float:
        return sum(weight * value for weight, value in zip(self.weights, self.vector(row, candidate)))


def feature_schema(rows: list[dict]) -> list[str]:
    names = sorted(base_features(rows[0], rows[0]["candidates"][0]))
    kinds = sorted({(candidate.get("context") or {}).get("type") or "" for row in rows for candidate in row["candidates"]})
    return names + [f"type={kind}" for kind in kinds]


def fit_linear(rows: list[dict], l2: float, epochs: int = 250) -> LinearRanker:
    names = feature_schema(rows)
    raw_vectors = []
    positions = {}
    for row_index, row in enumerate(rows):
        positions[row_index] = {}
        kind_names = {name for name in names if name.startswith("type=")}
        for candidate in row["candidates"]:
            raw = dict(base_features(row, candidate))
            kind = (candidate.get("context") or {}).get("type") or ""
            raw.update({name: float(name == f"type={kind}") for name in kind_names})
            vector = [raw.get(name, 0.0) for name in names]
            positions[row_index][candidate["id"]] = len(raw_vectors)
            raw_vectors.append(vector)
    means = [statistics.fmean(column) for column in zip(*raw_vectors)]
    scales = [statistics.pstdev(column) or 1.0 for column in zip(*raw_vectors)]
    vectors = [[(value - mean) / scale for value, mean, scale in zip(vector, means, scales)] for vector in raw_vectors]
    pairs = []
    for row_index, row in enumerate(rows):
        gold = set(row["gold"])
        positives = [candidate for candidate in row["candidates"] if candidate["id"] in gold]
        negatives = [candidate for candidate in row["candidates"] if candidate["id"] not in gold]
        for positive in positives:
            p = vectors[positions[row_index][positive["id"]]]
            for negative in negatives:
                n = vectors[positions[row_index][negative["id"]]]
                pairs.append([pv - nv for pv, nv in zip(p, n)])
    if not pairs:
        raise ValueError("training fold has no positive/negative candidate pairs")
    weights = [0.0] * len(names)
    for epoch in range(epochs):
        gradient = [0.0] * len(weights)
        for difference in pairs:
            margin = max(-40.0, min(40.0, sum(w * x for w, x in zip(weights, difference))))
            factor = -1.0 / (1.0 + math.exp(margin))
            for index, value in enumerate(difference):
                gradient[index] += factor * value
        rate = 0.2 / math.sqrt(1.0 + epoch / 25.0)
        pair_count = len(pairs)
        for index in range(len(weights)):
            gradient[index] = gradient[index] / pair_count + l2 * weights[index]
            weights[index] -= rate * gradient[index]
    return LinearRanker(names, means, scales, weights, l2)


def split_inner(rows: list[dict]) -> tuple[list[dict], list[dict]]:
    timestamps = sorted({row["timestamp"] for row in rows})
    boundary = timestamps[max(0, math.ceil(len(timestamps) * 0.8) - 1)]
    fit = [row for row in rows if row["timestamp"] <= boundary]
    validation = [row for row in rows if row["timestamp"] > boundary]
    if validation:
        assert max(row["timestamp"] for row in fit) < min(row["timestamp"] for row in validation)
        return fit, validation
    return rows, rows


def fit_reranker(train: list[dict]):
    fit, validation = split_inner(train)
    model = fit_linear(fit, 0.1)
    baseline = metrics(validation)
    candidate = metrics(validation, rank_rows(validation, model.score))
    if not passes_gate(candidate, baseline):
        return None, {"baseline": baseline, "candidate": candidate}
    return fit_linear(train, 0.1), {"baseline": baseline, "candidate": candidate}


def delta(result: dict[str, float], baseline: dict[str, float]) -> dict[str, float]:
    return {key: result[key] - baseline[key] for key in baseline}


def non_regressing_across_folds(folds: list[dict], method: str) -> bool:
    keys = ("success@1", "success@3", "success@6", "r@1", "r@6", "r@25", "mrr")
    return all(
        all(fold[method][key] >= fold["baseline"][key] for key in keys)
        for fold in folds
    ) and any(
        fold[method]["success@1"] > fold["baseline"]["success@1"]
        or fold[method]["mrr"] > fold["baseline"]["mrr"]
        for fold in folds
    )


def config_dict(config) -> dict[str, float]:
    return dict(zip(("baseline", "exact", "keyword", "semantic", "size_penalty"), config))


def first_gold_rank(row: dict, ranked: list[dict]) -> int | None:
    gold = set(row["gold"])
    return next((rank for rank, candidate in enumerate(ranked, 1) if candidate["id"] in gold), None)


def parse_label_review(path: Path | None) -> dict[str, str]:
    if path is None or not path.exists():
        return {}
    reviews = {}
    for line in path.read_text().splitlines():
        if not line.startswith("| `"):
            continue
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if len(cells) >= 2:
            reviews[cells[0].strip("`")] = cells[1]
    return reviews


def changed_queries(rows: list[dict], config, reviews: dict[str, str]) -> list[dict]:
    changes = []
    rankings = rank_rows(rows, lambda row, candidate: fusion_score(config, row, candidate))
    for index, row in enumerate(rows):
        before = first_gold_rank(row, row["candidates"])
        after = first_gold_rank(row, rankings[index])
        if before != after:
            changes.append({
                "query": row["query"],
                "before": before,
                "after": after,
                "direction": "win" if after is not None and (before is None or after < before) else "loss",
                "label_review": reviews.get(row["query"]),
            })
    return changes


def select_frozen_config(rows: list[dict]):
    # The first future block (40-60%) is selection-only. Later blocks stay untouched.
    _, calibration, validation = temporal_folds(rows)[0]
    baseline_calibration = metrics(calibration)
    baseline_validation = metrics(validation)
    eligible = []
    keys = ("success@1", "r@1", "mrr")
    for config in fusion_configs():
        calibration_result = metrics(
            calibration, rank_rows(calibration, lambda row, candidate: fusion_score(config, row, candidate))
        )
        validation_result = metrics(
            validation, rank_rows(validation, lambda row, candidate: fusion_score(config, row, candidate))
        )
        if not all(
            calibration_result[key] >= baseline_calibration[key]
            and validation_result[key] >= baseline_validation[key]
            for key in keys
        ):
            continue
        if not any(validation_result[key] > baseline_validation[key] for key in keys):
            continue
        calibration_gain = objective(calibration_result) - objective(baseline_calibration)
        validation_gain = objective(validation_result) - objective(baseline_validation)
        complexity = sum(abs(value) for value in config)
        eligible.append((
            min(calibration_gain, validation_gain), validation_gain, calibration_gain,
            -complexity, tuple(-value for value in config), config,
            calibration_result, validation_result,
        ))
    if not eligible:
        return None, {
            "calibration_rows": len(calibration), "validation_rows": len(validation),
            "calibration_baseline": baseline_calibration, "validation_baseline": baseline_validation,
        }
    *_, config, calibration_result, validation_result = max(eligible)
    return config, {
        "calibration_rows": len(calibration), "validation_rows": len(validation),
        "calibration_baseline": baseline_calibration, "calibration_frozen": calibration_result,
        "validation_baseline": baseline_validation, "validation_frozen": validation_result,
        "eligible_configs": len(eligible),
        "eligible_configs_passing_production_guardrail": sum(
            keyword_semantic_counterexample(item[5])["passed"] for item in eligible
        ),
    }


def keyword_semantic_counterexample(config) -> dict:
    row = {
        "timestamp": 1_000_000,
        "query": "throttling nightly",
        "gold": ["svc:auth"],
        "candidates": [
            {
                "id": "svc:auth", "rank": 1, "score": 1.0,
                "channel_ranks": {"semantic": 1}, "via": ["semantic"],
                "context": {"name": "Authentication rate limits", "type": "service", "summary": "Request pacing for overnight jobs", "updated_at": 1_000_000, "fact_count": 1, "facts": []},
            },
            {
                "id": "svc:billing", "rank": 2, "score": 0.85,
                "channel_ranks": {"keyword": 1}, "via": ["keyword"],
                "context": {"name": "Billing", "type": "service", "summary": "Nightly invoice batch", "updated_at": 1_000_000, "fact_count": 1, "facts": []},
            },
        ],
    }
    reranked = rank_rows([row], lambda query, candidate: fusion_score(config, query, candidate))[0]
    return {
        "query": row["query"],
        "expected_first": "svc:auth",
        "baseline_first": row["candidates"][0]["id"],
        "fusion_first": reranked[0]["id"],
        "passed": reranked[0]["id"] == "svc:auth",
        "production_test": "one_word_keyword_matches_do_not_crowd_out_semantic_hits",
    }


def frozen_report(rows: list[dict], reviews: dict[str, str]) -> dict:
    config, selection = select_frozen_config(rows)
    future = []
    if config is None:
        return {"config": None, "selection": selection, "future": future, "robust": False}
    for name, _, test in temporal_folds(rows)[1:]:
        baseline = metrics(test)
        frozen = metrics(test, rank_rows(test, lambda row, candidate: fusion_score(config, row, candidate)))
        future.append({
            "fold": name, "rows": len(test), "baseline": baseline, "frozen": frozen,
            "delta": delta(frozen, baseline), "changed_queries": changed_queries(test, config, reviews),
        })
    keys = ("success@1", "success@3", "success@6", "r@1", "r@6", "r@25", "mrr")
    future_non_regression = all(
        all(fold["frozen"][key] >= fold["baseline"][key] for key in keys) for fold in future
    )
    guardrail = keyword_semantic_counterexample(config)
    decision = "retain" if future_non_regression and guardrail["passed"] else "reject"
    return {
        "config": config_dict(config), "selection": selection, "future": future,
        "future_non_regression": future_non_regression,
        "production_guardrail": guardrail,
        "decision": decision,
        "robust": decision == "retain",
    }


def config_stability(rows: list[dict]) -> dict:
    blocks = [(name, test) for name, _, test in temporal_folds(rows)]
    report = {}
    for config_name, config in PREVIOUS_FUSION_CONFIGS.items():
        report[config_name] = {
            "config": config_dict(config),
            "production_guardrail": keyword_semantic_counterexample(config),
            "folds": [
                {
                    "fold": fold_name,
                    "baseline": metrics(test),
                    "candidate": candidate,
                    "delta": delta(candidate, metrics(test)),
                }
                for fold_name, test in blocks
                for candidate in [metrics(
                    test, rank_rows(test, lambda row, item, config=config: fusion_score(config, row, item))
                )]
            ],
        }
    return report


def evaluate(rows: list[dict], reviews: dict[str, str] | None = None) -> dict:
    reports = []
    for name, train, test in temporal_folds(rows):
        baseline = metrics(test)
        fusion_config, fusion_validation = fit_fusion(train)
        fusion = baseline if fusion_config is None else metrics(
            test, rank_rows(test, lambda row, candidate: fusion_score(fusion_config, row, candidate))
        )
        model, learned_validation = fit_reranker(train)
        learned = baseline if model is None else metrics(test, rank_rows(test, model.score))
        reports.append({
            "fold": name,
            "train_rows": len(train),
            "test_rows": len(test),
            "train_max_timestamp": max(row["timestamp"] for row in train),
            "test_min_timestamp": min(row["timestamp"] for row in test),
            "baseline": baseline,
            "fusion": fusion,
            "fusion_delta": delta(fusion, baseline),
            "fusion_enabled": fusion_config is not None,
            "fusion_validation": fusion_validation,
            "fusion_config": None if fusion_config is None else {
                "baseline": fusion_config[0], "exact": fusion_config[1], "keyword": fusion_config[2],
                "semantic": fusion_config[3], "size_penalty": fusion_config[4],
            },
            "learned": learned,
            "learned_delta": delta(learned, baseline),
            "learned_enabled": model is not None,
            "learned_validation": learned_validation,
            "learned_l2": None if model is None else model.l2,
            "learned_weights": {} if model is None else dict(zip(model.feature_names, model.weights)),
        })
    return {
        "rows": len(rows),
        "folds": reports,
        "exploratory_non_regression": {
            method: non_regressing_across_folds(reports, method) for method in ("fusion", "learned")
        },
        "frozen_fusion": frozen_report(rows, reviews or {}),
        "config_stability": config_stability(rows),
    }


def format_percent(value: float) -> str:
    return f"{value * 100:.1f}%"


def print_report(report: dict) -> None:
    columns = ("success@1", "success@3", "success@6", "r@1", "r@6", "r@25", "mrr")
    print(f"rows: {report['rows']}")
    for fold in report["folds"]:
        print(f"\n{fold['fold']}  train={fold['train_rows']} test={fold['test_rows']}")
        print("method     " + "  ".join(f"{column:>9}" for column in columns))
        for method in ("baseline", "fusion", "learned"):
            values = [format_percent(fold[method][column]) if column != "mrr" else f"{fold[method][column]:.3f}" for column in columns]
            print(f"{method:<10} " + "  ".join(f"{value:>9}" for value in values))
        print("fusion:", "enabled" if fold["fusion_enabled"] else "baseline fallback", json.dumps(fold["fusion_config"], sort_keys=True))
        print("learned:", "enabled" if fold["learned_enabled"] else "baseline fallback", "l2=", fold["learned_l2"])
    frozen = report["frozen_fusion"]
    print("\nfrozen production check:", json.dumps(frozen["config"], sort_keys=True),
          "future_non_regression=", frozen["future_non_regression"], "decision=", frozen["decision"])
    print("production guardrail:", json.dumps(frozen["production_guardrail"], sort_keys=True))
    for fold in frozen["future"]:
        print(
            fold["fold"],
            "Success@1", format_percent(fold["baseline"]["success@1"]), "->", format_percent(fold["frozen"]["success@1"]),
            "R@1", format_percent(fold["baseline"]["r@1"]), "->", format_percent(fold["frozen"]["r@1"]),
            "MRR", f"{fold['baseline']['mrr']:.3f}", "->", f"{fold['frozen']['mrr']:.3f}",
        )
    print("\nprevious config stability:")
    for name, config_report in report["config_stability"].items():
        deltas = [fold["delta"] for fold in config_report["folds"]]
        print(name, json.dumps(config_report["config"], sort_keys=True),
              "Success@1 deltas", [f"{item['success@1'] * 100:+.1f}pp" for item in deltas],
              "MRR deltas", [f"{item['mrr']:+.3f}" for item in deltas])

    print("\nranges across temporal test folds:")
    for method in ("baseline", "fusion", "learned"):
        values = []
        for column in columns:
            series = [fold[method][column] for fold in report["folds"]]
            values.append(f"{column}={min(series):.3f}..{max(series):.3f}")
        print(f"{method}: " + ", ".join(values))
    print("\nexploratory per-fold non-regression:", ", ".join(
        f"{method}={str(value).lower()}" for method, value in report["exploratory_non_regression"].items()
    ))


def self_test() -> None:
    rows = []
    for timestamp in range(10):
        candidates = []
        for rank, entity in enumerate(("good", "bad"), 1):
            candidates.append({
                "id": f"{entity}:{timestamp}", "rank": rank if timestamp % 2 else 3 - rank,
                "score": 1.0 / rank, "channel_ranks": {"keyword": rank}, "via": ["keyword"],
                "context": {"name": entity, "type": "decision" if entity == "good" else "project", "summary": "", "updated_at": timestamp, "fact_count": rank, "facts": []},
            })
        rows.append({"schema_version": 2, "timestamp": timestamp, "session": str(timestamp), "query": "good", "gold": [f"good:{timestamp}"], "candidates": candidates})
    folds = temporal_folds(rows)
    assert len(folds) == 3 and all(max(r["timestamp"] for r in train) < min(r["timestamp"] for r in test) for _, train, test in folds)
    result = metrics(rows)
    assert 0.0 <= result["success@1"] <= 1.0
    model = fit_linear(rows[:6], 0.1, epochs=20)
    assert len(model.weights) == len(model.feature_names)
    print("self-test passed")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", type=Path, default=Path("/tmp/cairn-rerank-300-v2.jsonl"))
    parser.add_argument("--json-out", type=Path)
    parser.add_argument("--label-review", type=Path, default=Path("experiments/retrieval/llm/results/label-noise-review.md"))
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    report = evaluate(load_rows(args.input), parse_label_review(args.label_review))
    print_report(report)
    if args.json_out:
        args.json_out.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
