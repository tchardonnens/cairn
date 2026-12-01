#!/usr/bin/env python3
"""Offline structural retrieval experiments over replay schema v2.

This reranks the exported top-25 candidate set only. It cannot measure candidate
recall improvements, and its lexical MaxSim is a proxy—not ColBERT.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
from collections import Counter
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable, Iterable

KS = (1, 3, 6, 12, 25)
STOP = {
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "i",
    "in", "is", "it", "me", "of", "on", "or", "our", "the", "this", "to", "we",
    "what", "when", "where", "which", "who", "with",
}
CURRENT = re.compile(r"\b(latest|current|currently|now|today|recent|newest|status|progress|still)\b", re.I)
HISTORY = re.compile(r"\b(previous|previously|prior|past|histor(?:y|ic|ical)|old|earlier|originally|before|after|since|used to|at the time|what did)\b", re.I)
DATE = re.compile(r"\b(20\d{2})-(\d{2})-(\d{2})\b")


@dataclass(frozen=True)
class Metrics:
    cases: int
    gold: int
    success: dict[int, float]
    recall: dict[int, float]
    mrr: float

    def objective(self) -> float:
        return self.success[1] + self.recall[6] + self.mrr

    def as_dict(self) -> dict:
        return {
            "cases": self.cases,
            "gold": self.gold,
            "success": {str(k): v for k, v in self.success.items()},
            "recall": {str(k): v for k, v in self.recall.items()},
            "mrr": self.mrr,
            "objective": self.objective(),
        }


def tokens(text: str) -> list[str]:
    raw = re.findall(r"[a-z0-9]+(?:[._/#:-][a-z0-9]+)*", text.lower())
    out: list[str] = []
    for token in raw:
        out.append(token)
        if any(ch in token for ch in "._/#:-"):
            out.extend(part for part in re.split(r"[._/#:-]+", token) if len(part) > 1)
    return out


def content_tokens(text: str) -> list[str]:
    return [t for t in tokens(text) if t not in STOP and (len(t) > 1 or t.isdigit())]


def stem(token: str) -> str:
    for suffix in ("ization", "ational", "fulness", "ing", "edly", "ed", "es", "s"):
        if len(token) > len(suffix) + 3 and token.endswith(suffix):
            return token[: -len(suffix)]
    return token


def trigrams(token: str) -> set[str]:
    padded = f"  {token}  "
    return {padded[i : i + 3] for i in range(len(padded) - 2)}


def token_similarity(a: str, b: str) -> float:
    if a == b:
        return 1.0
    if stem(a) == stem(b):
        return 0.9
    if min(len(a), len(b)) >= 5 and (a.startswith(b) or b.startswith(a)):
        return 0.78
    if min(len(a), len(b)) < 4:
        return 0.0
    aa, bb = trigrams(a), trigrams(b)
    jaccard = len(aa & bb) / len(aa | bb)
    return 0.8 * jaccard if jaccard >= 0.4 else 0.0


def safe_facts(candidate: dict, query_time: int) -> list[dict]:
    return [f for f in (candidate.get("context") or {}).get("facts", []) if int(f.get("created_at") or 0) <= query_time]


def metadata_is_historical(candidate: dict, query_time: int) -> bool:
    return int((candidate.get("context") or {}).get("updated_at") or 0) <= query_time


def context_text(candidate: dict, query_time: int) -> str:
    ctx = candidate.get("context") or {}
    metadata = [ctx.get("name"), ctx.get("type"), ctx.get("summary")] if metadata_is_historical(candidate, query_time) else []
    facts = safe_facts(candidate, query_time)
    return " ".join(
        str(x or "")
        for x in [candidate.get("id"), *metadata, *(f.get("text") for f in facts), *(f.get("source") for f in facts)]
    )


def entity_text(candidate: dict, query_time: int) -> str:
    ctx = candidate.get("context") or {}
    metadata = [ctx.get("name"), ctx.get("type"), ctx.get("summary")] if metadata_is_historical(candidate, query_time) else []
    return " ".join(str(x or "") for x in [candidate.get("id"), *metadata])


def fact_texts(candidate: dict, query_time: int) -> list[str]:
    return [" ".join(str(x or "") for x in [f.get("text"), f.get("source")]) for f in safe_facts(candidate, query_time)]


def idf_for(candidates: list[dict], query_time: int) -> dict[str, float]:
    df: Counter[str] = Counter()
    for candidate in candidates:
        df.update(set(content_tokens(context_text(candidate, query_time))))
    n = max(1, len(candidates))
    return {term: math.log((n + 1) / (count + 1)) + 1.0 for term, count in df.items()}


def overlap(query: list[str], text: str, idf: dict[str, float]) -> float:
    if not query:
        return 0.0
    present = set(content_tokens(text))
    denom = sum(idf.get(q, 1.0) for q in query)
    return sum(idf.get(q, 1.0) for q in query if q in present) / denom


def consolidation_key(candidate: dict, idf: dict[str, float], query_time: int) -> str:
    weighted: Counter[str] = Counter()
    for token in content_tokens(entity_text(candidate, query_time)):
        weighted[token] += 3
    for text in fact_texts(candidate, query_time):
        for token in content_tokens(text):
            weighted[token] += 1
    ranked = sorted(weighted, key=lambda t: (-(weighted[t] * idf.get(t, 1.0)), t))
    return " ".join(ranked[:24])


def hierarchy_features(case: dict) -> list[float]:
    query = content_tokens(case["query"])
    candidates = case["candidates"]
    query_time = int(case["timestamp"])
    idf = idf_for(candidates, query_time)
    features = []
    for candidate in candidates:
        entity = overlap(query, entity_text(candidate, query_time), idf)
        facts = max((overlap(query, text, idf) for text in fact_texts(candidate, query_time)), default=0.0)
        key = overlap(query, consolidation_key(candidate, idf, query_time), idf)
        features.append(max(entity, facts, key))
    return features


def maxsim_features(case: dict) -> list[float]:
    query = content_tokens(case["query"])
    candidates = case["candidates"]
    query_time = int(case["timestamp"])
    idf = idf_for(candidates, query_time)
    denom = sum(idf.get(q, 1.0) for q in query) or 1.0
    out = []
    for candidate in candidates:
        document = set(content_tokens(context_text(candidate, query_time)))
        score = sum(
            idf.get(q, 1.0) * max((token_similarity(q, d) for d in document), default=0.0)
            for q in query
        ) / denom
        out.append(score)
    return out


def temporal_intent(query: str) -> str:
    if DATE.search(query) or HISTORY.search(query):
        return "history"
    if CURRENT.search(query):
        return "current"
    return "neutral"


def candidate_time(candidate: dict, query_time: int) -> int | None:
    ctx = candidate.get("context") or {}
    times = [int(f.get("created_at") or 0) for f in safe_facts(candidate, query_time)]
    updated_at = int(ctx.get("updated_at") or 0)
    if updated_at <= query_time:
        times.append(updated_at)
    return max(times, default=None)


def temporal_features(case: dict, half_life_days: int) -> list[float]:
    intent = temporal_intent(case["query"])
    if intent == "neutral":
        return [0.0] * len(case["candidates"])
    query_time = int(case["timestamp"])
    match = DATE.search(case["query"])
    target = query_time
    if match:
        target = int(datetime(*map(int, match.groups()), tzinfo=timezone.utc).timestamp())
    half_life = half_life_days * 86_400
    values = []
    for candidate in case["candidates"]:
        at = candidate_time(candidate, query_time)
        if at is None:
            values.append(0.0)
            continue
        if intent == "current":
            distance = query_time - at
            values.append(0.5 ** (distance / half_life))
            continue
        if match:
            before, after = "before" in case["query"].lower(), "after" in case["query"].lower()
            wrong_side = (before and at > target) or (after and at < target)
            values.append((0.1 if wrong_side else 1.0) * 0.5 ** (abs(at - target) / half_life))
        else:
            age = max(0, query_time - at)
            values.append(1.0 - 0.5 ** (age / half_life))
    return values


def rerank(case: dict, features: list[float], weight: float) -> list[str]:
    candidates = case["candidates"]
    raw = [float(candidate["score"]) for candidate in candidates]
    low, high = min(raw, default=0.0), max(raw, default=0.0)
    span = high - low
    baseline_scores = [(score - low) / span if span else 1.0 for score in raw]
    scored = [
        (baseline + weight * feature, -int(candidate["rank"]), candidate["id"])
        for candidate, feature, baseline in zip(candidates, features, baseline_scores, strict=True)
    ]
    scored.sort(reverse=True)
    return [entity for _, _, entity in scored]


def baseline(case: dict) -> list[str]:
    return [c["id"] for c in sorted(case["candidates"], key=lambda c: c["rank"])]


def metrics(cases: list[dict], orderings: list[list[str]]) -> Metrics:
    success = Counter({k: 0 for k in KS})
    found = Counter({k: 0 for k in KS})
    reciprocal = 0.0
    gold_total = 0
    for case, ordering in zip(cases, orderings, strict=True):
        gold = set(case["gold"])
        gold_total += len(gold)
        first = next((i for i, entity in enumerate(ordering, 1) if entity in gold), None)
        reciprocal += 1.0 / first if first else 0.0
        for k in KS:
            hits = len(gold & set(ordering[:k]))
            found[k] += hits
            success[k] += bool(hits)
    n = max(1, len(cases))
    return Metrics(
        cases=len(cases),
        gold=gold_total,
        success={k: success[k] / n for k in KS},
        recall={k: found[k] / max(1, gold_total) for k in KS},
        mrr=reciprocal / n,
    )


def first_relevant(case: dict, ordering: list[str]) -> int | None:
    gold = set(case["gold"])
    return next((i for i, entity in enumerate(ordering, 1) if entity in gold), None)


def time_folds(cases: list[dict]) -> list[tuple[list[dict], list[dict]]]:
    n = len(cases)
    boundaries = [round(n * fraction) for fraction in (0.4, 0.6, 0.8, 1.0)]
    return [(cases[: boundaries[i]], cases[boundaries[i] : boundaries[i + 1]]) for i in range(3)]


def feature_factory(name: str, config: dict) -> Callable[[dict], list[float]]:
    if name == "temporal":
        return lambda case: temporal_features(case, config["half_life_days"])
    if name == "hierarchy":
        return hierarchy_features
    if name == "late_interaction_proxy":
        return maxsim_features
    raise ValueError(name)


def configs(name: str) -> list[dict]:
    weights = (0.0, 0.05, 0.1, 0.2, 0.4, 0.8)
    if name == "temporal":
        return [{"weight": w, "half_life_days": h} for h in (7, 30, 90, 365) for w in weights]
    return [{"weight": w} for w in weights]


def orderings_from_features(cases: list[dict], features: list[list[float]], weight: float) -> list[list[str]]:
    return [rerank(case, values, weight) for case, values in zip(cases, features, strict=True)]


def orderings_for(cases: list[dict], name: str, config: dict) -> list[list[str]]:
    feature = feature_factory(name, config)
    return orderings_from_features(cases, [feature(case) for case in cases], config["weight"])


def tune(cases: list[dict], name: str) -> dict:
    ranked: list[tuple[float, float, int, dict]] = []
    feature_cache: dict[int, list[list[float]]] = {}
    for index, config in enumerate(configs(name)):
        cache_key = config.get("half_life_days", 0)
        if cache_key not in feature_cache:
            feature = feature_factory(name, config)
            feature_cache[cache_key] = [feature(case) for case in cases]
        result = metrics(cases, orderings_from_features(cases, feature_cache[cache_key], config["weight"]))
        ranked.append((result.objective(), -config["weight"], -index, config))
    return max(ranked)[3]


def deltas(after: Metrics, before: Metrics) -> dict[str, float]:
    return {
        "success@1": after.success[1] - before.success[1],
        "success@6": after.success[6] - before.success[6],
        "r@1": after.recall[1] - before.recall[1],
        "r@6": after.recall[6] - before.recall[6],
        "mrr": after.mrr - before.mrr,
        "objective": after.objective() - before.objective(),
    }


def examples(cases: list[dict], before: list[list[str]], after: list[list[str]], limit: int = 5) -> dict:
    moved = []
    for case, old, new in zip(cases, before, after, strict=True):
        old_rank, new_rank = first_relevant(case, old), first_relevant(case, new)
        old_value, new_value = old_rank or 99, new_rank or 99
        if old_value == new_value:
            continue
        moved.append({
            "query": case["query"],
            "gold": case["gold"],
            "before_rank": old_rank,
            "after_rank": new_rank,
            "before_top3": old[:3],
            "after_top3": new[:3],
            "delta": old_value - new_value,
        })
    return {
        "wins": sorted((m for m in moved if m["delta"] > 0), key=lambda x: -x["delta"])[:limit],
        "losses": sorted((m for m in moved if m["delta"] < 0), key=lambda x: x["delta"])[:limit],
        "win_count": sum(m["delta"] > 0 for m in moved),
        "loss_count": sum(m["delta"] < 0 for m in moved),
    }


def validate(cases: list[dict]) -> dict:
    if not cases:
        raise ValueError("input contains no cases")
    future_metadata = 0
    future_facts = 0
    bad_ranks = 0
    for case in cases:
        if case.get("schema_version") != 2:
            raise ValueError("expected replay schema_version 2")
        ranks = [c["rank"] for c in case["candidates"]]
        bad_ranks += ranks != list(range(1, len(ranks) + 1))
        future_metadata += sum(
            int((c.get("context") or {}).get("updated_at") or 0) > case["timestamp"]
            for c in case["candidates"]
        )
        future_facts += sum(
            int(f.get("created_at") or 0) > case["timestamp"]
            for c in case["candidates"]
            for f in (c.get("context") or {}).get("facts", [])
        )
    if bad_ranks:
        raise ValueError(f"{bad_ranks} cases have non-contiguous candidate ranks")
    return {
        "sanitized_future_metadata_candidates": future_metadata,
        "sanitized_future_facts": future_facts,
    }


def pct(value: float) -> str:
    return f"{100 * value:.1f}%"


def render_markdown(result: dict) -> str:
    base = result["baseline_full"]
    lines = [
        "# Advanced retrieval experiment results",
        "",
        f"Dataset: `{result['input']}`; {result['cases']} chronological free-text recalls; replay schema v2.",
        "",
        "These are **offline reranking simulations over the existing top 25**. They cannot recover a missing candidate. "
        "The late-interaction method is a lexical MaxSim proxy, not ColBERT and not a neural late-interaction model.",
        "",
        "## Baseline",
        "",
        "| Success@1 | Success@6 | R@1 | R@6 | R@25 | MRR |",
        "|---:|---:|---:|---:|---:|---:|",
        f"| {pct(base['success']['1'])} | {pct(base['success']['6'])} | {pct(base['recall']['1'])} | {pct(base['recall']['6'])} | {pct(base['recall']['25'])} | {base['mrr']:.3f} |",
        "",
        "## Expanding time-ordered holdouts",
        "",
        "Parameters are selected on all earlier data, then evaluated on the next chronological block. "
        "A method is accepted only if every fold improves the composite (Success@1 + R@6 + MRR) without regressing Success@1, R@6, or MRR.",
        "",
    ]
    for name, experiment in result["experiments"].items():
        lines.extend([
            f"### {name.replace('_', ' ').title()}: **{experiment['verdict']}**",
            "",
            "| Fold | Train/Test | Chosen config | ΔSuccess@1 | ΔR@6 | ΔMRR | ΔComposite |",
            "|---:|---:|---|---:|---:|---:|---:|",
        ])
        for fold in experiment["folds"]:
            d = fold["delta"]
            lines.append(
                f"| {fold['fold']} | {fold['train_cases']}/{fold['test_cases']} | `{json.dumps(fold['config'], sort_keys=True)}` | "
                f"{100*d['success@1']:+.1f} pp | {100*d['r@6']:+.1f} pp | {d['mrr']:+.3f} | {d['objective']:+.3f} |"
            )
        pooled = experiment["pooled"]
        pb, pa = pooled["before"], pooled["after"]
        lines.extend([
            "",
            f"Out-of-sample pooled: Success@1 {pct(pb['success']['1'])} → {pct(pa['success']['1'])}; "
            f"R@6 {pct(pb['recall']['6'])} → {pct(pa['recall']['6'])}; MRR {pb['mrr']:.3f} → {pa['mrr']:.3f}. "
            f"First-relevant-rank wins/losses: {experiment['examples']['win_count']}/{experiment['examples']['loss_count']}.",
            "",
        ])
    lines.extend([
        "## Interpretation",
        "",
        "- `temporal` routes only explicit current/history language and scores candidate timestamps; neutral queries retain baseline order.",
        "- `hierarchy` synthesizes a deterministic 24-token entity key from name, summary, facts, and sources, then uses the best entity/fact/key lexical match. It proxies consolidation-derived indexing but does not test candidate generation.",
        "- `late_interaction_proxy` uses IDF-weighted per-query-token maximum lexical similarity (exact, crude stemming, prefix, character trigrams). It tests the MaxSim shape cheaply; it is not evidence that a real ColBERT model would behave the same.",
        "- Gold labels are still subsequent writes, not human relevance judgments; small fold movements may be label noise.",
    ])
    return "\n".join(lines) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--input", type=Path, default=Path("/tmp/cairn-rerank-300-v2.jsonl"))
    parser.add_argument("--json-out", type=Path, default=Path(__file__).with_name("results.json"))
    parser.add_argument("--markdown-out", type=Path, default=Path(__file__).with_name("RESULTS.md"))
    args = parser.parse_args()

    input_bytes = args.input.read_bytes()
    cases = [json.loads(line) for line in input_bytes.decode().splitlines() if line.strip()]
    cases.sort(key=lambda case: (case["timestamp"], case["session"], case["query"]))
    validation = validate(cases)
    baseline_full = metrics(cases, [baseline(case) for case in cases])
    result = {
        "input": str(args.input),
        "input_sha256": hashlib.sha256(input_bytes).hexdigest(),
        "cases": len(cases),
        "validation": validation,
        "baseline_full": baseline_full.as_dict(),
        "fold_boundaries": [],
        "experiments": {},
    }

    folds = time_folds(cases)
    for name in ("temporal", "hierarchy", "late_interaction_proxy"):
        records = []
        pooled_cases: list[dict] = []
        pooled_before: list[list[str]] = []
        pooled_after: list[list[str]] = []
        for fold_number, (train, test) in enumerate(folds, 1):
            config = tune(train, name)
            before_orderings = [baseline(case) for case in test]
            after_orderings = orderings_for(test, name, config)
            before, after = metrics(test, before_orderings), metrics(test, after_orderings)
            records.append({
                "fold": fold_number,
                "train_cases": len(train),
                "test_cases": len(test),
                "test_start": test[0]["timestamp"],
                "test_end": test[-1]["timestamp"],
                "config": config,
                "before": before.as_dict(),
                "after": after.as_dict(),
                "delta": deltas(after, before),
            })
            pooled_cases.extend(test)
            pooled_before.extend(before_orderings)
            pooled_after.extend(after_orderings)
        holds = all(
            fold["delta"]["objective"] > 0
            and fold["delta"]["success@1"] >= 0
            and fold["delta"]["r@6"] >= 0
            and fold["delta"]["mrr"] >= 0
            for fold in records
        )
        result["experiments"][name] = {
            "verdict": "ACCEPT" if holds else "REJECT",
            "folds": records,
            "pooled": {
                "before": metrics(pooled_cases, pooled_before).as_dict(),
                "after": metrics(pooled_cases, pooled_after).as_dict(),
            },
            "examples": examples(pooled_cases, pooled_before, pooled_after),
        }
    result["fold_boundaries"] = [
        {"train_cases": len(train), "test_cases": len(test), "test_start": test[0]["timestamp"], "test_end": test[-1]["timestamp"]}
        for train, test in folds
    ]
    args.json_out.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    markdown = render_markdown(result)
    args.markdown_out.write_text(markdown)
    print(markdown)


if __name__ == "__main__":
    main()
