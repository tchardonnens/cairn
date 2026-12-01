#!/usr/bin/env python3
"""Neural MaxSim proxy using batched Mistral sentence embeddings.

This tests late-interaction shape without PyTorch. It is not ColBERT: mistral-embed
is sentence-trained and does not expose contextual token vectors.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import random
import re
import ssl
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

API_URL = "https://api.mistral.ai/v1/embeddings"
MODEL = "mistral-embed"
CACHE_PATH = Path("/tmp/cairn-neural-maxsim-cache/embeddings.json")
SYSTEM_CA = Path("/etc/ssl/cert.pem")
STOPWORDS = {
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "have",
    "how", "i", "in", "is", "it", "of", "on", "or", "our", "that", "the", "this",
    "to", "was", "we", "what", "when", "where", "which", "who", "why", "with",
}
TOKEN_RE = re.compile(r"[a-z0-9]+(?:[._/#:-][a-z0-9]+)*")
SENTENCE_RE = re.compile(r"(?<=[.!?])\s+|\n+")
KS = (1, 3, 6, 25)
ALPHAS = tuple(i / 20 for i in range(21))


def parse_args() -> argparse.Namespace:
    root = Path(__file__).resolve().parent
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", type=Path, default=Path("/tmp/cairn-rerank-300-v2.jsonl"))
    parser.add_argument("--subset", type=Path, default=root.parent / "llm/results/mistral-small-60.jsonl")
    parser.add_argument("--judgments", type=Path, default=root.parent / "judge/results/judgments.jsonl")
    parser.add_argument("--cache", type=Path, default=CACHE_PATH)
    parser.add_argument("--batch-size", type=int, default=64)
    parser.add_argument("--json-out", type=Path, default=root / "results/results.json")
    parser.add_argument("--report", type=Path, default=root / "results/report.md")
    parser.add_argument("--dry-run", action="store_true")
    return parser.parse_args()


def read_jsonl(path: Path) -> list[dict[str, Any]]:
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def key(row: dict[str, Any]) -> tuple[int, str, str]:
    return int(row["timestamp"]), str(row["session"]), row["query"]


def load_rows(source_path: Path, subset_path: Path, judgments_path: Path) -> list[dict[str, Any]]:
    source = {key(row): row for row in read_jsonl(source_path)}
    subset = read_jsonl(subset_path)
    judgments = read_jsonl(judgments_path)
    if len(subset) != 60 or len(judgments) != 60:
        raise ValueError("expected the frozen 60-query subset and its 60 judge rows")
    rows = []
    for index, (selected, judged) in enumerate(zip(subset, judgments, strict=True)):
        if selected["sample_index"] != judged["sample_index"] or selected["query"] != judged["query"]:
            raise ValueError(f"subset/judge alignment failed at {index}")
        row = source[key(selected)]
        baseline = [candidate["id"] for candidate in row["candidates"]]
        if baseline != selected["baseline_ids"]:
            raise ValueError(f"baseline drift at {index}")
        rows.append({
            "sample_index": index,
            "timestamp": row["timestamp"],
            "query": row["query"],
            "gold": row["gold"],
            "candidates": row["candidates"],
            "judge": judged["judgments"],
        })
    if rows != sorted(rows, key=lambda row: (row["timestamp"], row["sample_index"])):
        raise ValueError("frozen subset is not chronological")
    return rows


def content_tokens(text: str) -> list[str]:
    return [token for token in TOKEN_RE.findall(text.lower()) if token not in STOPWORDS and len(token) > 1]


def query_units(query: str) -> list[str]:
    terms = content_tokens(query)
    units = terms + [" ".join(terms[i : i + 2]) for i in range(len(terms) - 1)]
    return list(dict.fromkeys(units)) or [query.strip().lower()]


def candidate_chunks(candidate: dict[str, Any], query_time: int) -> list[str]:
    context = candidate.get("context") or {}
    chunks = []
    if int(context.get("updated_at") or 0) <= query_time:
        chunks.append(" ".join(part for part in [candidate["id"], str(context.get("name") or "")] if part).strip())
        if context.get("summary"):
            chunks.append(str(context["summary"]).strip())
    else:
        chunks.append(candidate["id"])
    for fact in context.get("facts") or []:
        if int(fact.get("created_at") or 0) > query_time:
            continue
        chunks.extend(sentence.strip() for sentence in SENTENCE_RE.split(str(fact.get("text") or "")) if sentence.strip())
    return list(dict.fromkeys(chunk for chunk in chunks if chunk))


def text_key(text: str) -> str:
    return hashlib.sha256(f"{MODEL}\0{text}".encode()).hexdigest()


def load_cache(path: Path) -> dict[str, Any]:
    if not path.exists():
        return {"model": MODEL, "dimension": None, "vectors": {}}
    cache = json.loads(path.read_text())
    if cache.get("model") != MODEL:
        raise ValueError(f"cache model mismatch: {cache.get('model')}")
    return cache


def save_cache(path: Path, cache: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(cache, separators=(",", ":"), sort_keys=True))
    temporary.replace(path)


def call_embeddings(texts: list[str]) -> list[list[float]]:
    api_key = os.environ.get("MISTRAL_API_KEY")
    if not api_key:
        raise RuntimeError("MISTRAL_API_KEY is not set")
    payload = json.dumps({"model": MODEL, "input": texts}).encode()
    last_error: Exception | None = None
    for attempt in range(6):
        request = urllib.request.Request(
            API_URL,
            data=payload,
            headers={
                "Authorization": f"Bearer {api_key}",
                "Content-Type": "application/json",
                "Accept": "application/json",
                "User-Agent": "cairn-neural-maxsim/1",
            },
        )
        try:
            context = ssl.create_default_context(cafile=str(SYSTEM_CA)) if SYSTEM_CA.exists() else None
            with urllib.request.urlopen(request, timeout=120, context=context) as response:
                body = json.load(response)
            data = sorted(body["data"], key=lambda item: item.get("index", 0))
            vectors = [item["embedding"] for item in data]
            if len(vectors) != len(texts):
                raise RuntimeError(f"expected {len(texts)} embeddings, got {len(vectors)}")
            return vectors
        except urllib.error.HTTPError as exc:
            last_error = exc
            if exc.code not in {408, 409, 429, 500, 502, 503, 504}:
                detail = exc.read(600).decode(errors="replace")
                raise RuntimeError(f"Mistral API HTTP {exc.code}: {detail}") from exc
            retry_after = exc.headers.get("Retry-After")
            delay = float(retry_after) if retry_after else min(30, 2**attempt)
        except (TimeoutError, urllib.error.URLError) as exc:
            last_error = exc
            delay = min(30, 2**attempt)
        time.sleep(delay + random.random() * 0.25)
    raise RuntimeError(f"Mistral embedding API failed after retries: {last_error}")


def embed_all(texts: set[str], cache_path: Path, batch_size: int) -> tuple[dict[str, list[float]], int]:
    cache = load_cache(cache_path)
    missing = sorted(text for text in texts if text_key(text) not in cache["vectors"])
    calls = 0
    for start in range(0, len(missing), batch_size):
        batch = missing[start : start + batch_size]
        vectors = call_embeddings(batch)
        calls += 1
        for text, vector in zip(batch, vectors, strict=True):
            if cache["dimension"] is None:
                cache["dimension"] = len(vector)
            if len(vector) != cache["dimension"]:
                raise ValueError("embedding dimension changed")
            cache["vectors"][text_key(text)] = vector
        save_cache(cache_path, cache)
        print(f"embedded {min(start + len(batch), len(missing))}/{len(missing)} missing texts", flush=True)
    return {text: cache["vectors"][text_key(text)] for text in texts}, calls


def cosine(a: list[float], b: list[float]) -> float:
    numerator = sum(x * y for x, y in zip(a, b, strict=True))
    aa = math.sqrt(sum(x * x for x in a))
    bb = math.sqrt(sum(y * y for y in b))
    return numerator / (aa * bb) if aa and bb else 0.0


def contains_unit(document: str, unit: str) -> bool:
    document_tokens = set(content_tokens(document))
    unit_tokens = content_tokens(unit)
    return bool(unit_tokens) and all(token in document_tokens for token in unit_tokens)


def neural_scores(row: dict[str, Any], vectors: dict[str, list[float]]) -> dict[str, float]:
    units = query_units(row["query"])
    candidate_texts = {
        candidate["id"]: candidate_chunks(candidate, int(row["timestamp"]))
        for candidate in row["candidates"][:3]
    }
    idf = {}
    for unit in units:
        df = sum(any(contains_unit(chunk, unit) for chunk in chunks) for chunks in candidate_texts.values())
        idf[unit] = math.log((len(candidate_texts) + 1) / (df + 1)) + 1.0
    denominator = sum(idf.values()) or 1.0
    scores = {}
    for candidate_id, chunks in candidate_texts.items():
        scores[candidate_id] = sum(
            idf[unit] * max((cosine(vectors[unit], vectors[chunk]) for chunk in chunks), default=0.0)
            for unit in units
        ) / denominator
    return scores


def normalize(values: dict[str, float], order: list[str]) -> dict[str, float]:
    selected = [values[item] for item in order]
    low, high = min(selected), max(selected)
    if high == low:
        return {item: 1.0 for item in order}
    return {item: (values[item] - low) / (high - low) for item in order}


def rerank(row: dict[str, Any], scores: dict[str, float], alpha: float) -> list[str]:
    baseline = [candidate["id"] for candidate in row["candidates"]]
    top = baseline[:3]
    baseline_scores = normalize({candidate["id"]: float(candidate.get("score") or 0.0) for candidate in row["candidates"][:3]}, top)
    neural = normalize(scores, top)
    head = sorted(top, key=lambda item: (-(1 - alpha) * baseline_scores[item] - alpha * neural[item], top.index(item)))
    ranking = head + baseline[3:]
    if set(ranking[:3]) != set(baseline[:3]) or ranking[3:] != baseline[3:]:
        raise AssertionError("top-three production invariant failed")
    return ranking


def first_relevant(ranking: list[str], gold: set[str]) -> int | None:
    return next((rank for rank, candidate in enumerate(ranking, 1) if candidate in gold), None)


def weak_metrics(rows: list[dict[str, Any]], rankings: list[list[str]]) -> dict[str, float]:
    total_gold = sum(len(set(row["gold"])) for row in rows)
    result = {}
    for k in KS:
        result[f"success@{k}"] = sum(bool(set(ranking[:k]) & set(row["gold"])) for row, ranking in zip(rows, rankings, strict=True)) / len(rows)
        result[f"r@{k}"] = sum(len(set(ranking[:k]) & set(row["gold"])) for row, ranking in zip(rows, rankings, strict=True)) / total_gold
    result["mrr"] = sum(
        1 / rank if (rank := first_relevant(ranking, set(row["gold"]))) else 0
        for row, ranking in zip(rows, rankings, strict=True)
    ) / len(rows)
    return result


def dcg(scores: list[int]) -> float:
    return sum(score / math.log2(rank + 1) for rank, score in enumerate(scores, 1))


def judge_metrics(rows: list[dict[str, Any]], rankings: list[list[str]]) -> dict[str, float]:
    top_scores = [row["judge"][ranking[0]]["score"] for row, ranking in zip(rows, rankings, strict=True)]
    ndcgs = []
    for row, ranking in zip(rows, rankings, strict=True):
        scores = [row["judge"][candidate]["score"] for candidate in ranking[:3]]
        ideal = dcg(sorted((verdict["score"] for verdict in row["judge"].values()), reverse=True))
        ndcgs.append(dcg(scores) / ideal if ideal else 0.0)
    return {
        "mean_top1_score": sum(top_scores) / len(top_scores),
        "judge_success@1": sum(score >= 7 for score in top_scores) / len(top_scores),
        "ndcg@3": sum(ndcgs) / len(ndcgs),
    }


def ranking_set(rows: list[dict[str, Any]], scores: list[dict[str, float]], alpha: float) -> list[list[str]]:
    return [rerank(row, row_scores, alpha) for row, row_scores in zip(rows, scores, strict=True)]


def choose_alpha(rows: list[dict[str, Any]], scores: list[dict[str, float]]) -> tuple[float, list[dict[str, Any]]]:
    trials = []
    for alpha in ALPHAS:
        result = weak_metrics(rows, ranking_set(rows, scores, alpha))
        trials.append({"alpha": alpha, "metrics": result})
    best = max(
        trials,
        key=lambda trial: (
            trial["metrics"]["success@1"] + trial["metrics"]["mrr"],
            trial["metrics"]["r@1"],
            -trial["alpha"],
        ),
    )
    return best["alpha"], trials


def deltas(after: dict[str, float], before: dict[str, float]) -> dict[str, float]:
    return {key: after[key] - before[key] for key in before}


def pct(value: float) -> str:
    return f"{100 * value:.1f}%"


def main() -> None:
    args = parse_args()
    rows = load_rows(args.source, args.subset, args.judgments)
    query_texts = {unit for row in rows for unit in query_units(row["query"])}
    chunk_texts = {
        chunk
        for row in rows
        for candidate in row["candidates"][:3]
        for chunk in candidate_chunks(candidate, int(row["timestamp"]))
    }
    texts = query_texts | chunk_texts
    print(f"texts={len(texts)} query_units={len(query_texts)} candidate_chunks={len(chunk_texts)}")
    if args.dry_run:
        return
    vectors, api_calls = embed_all(texts, args.cache, args.batch_size)
    scores = [neural_scores(row, vectors) for row in rows]

    train_rows, train_scores = rows[:24], scores[:24]
    alpha, trials = choose_alpha(train_rows, train_scores)
    baseline_rankings = [[candidate["id"] for candidate in row["candidates"]] for row in rows]
    neural_rankings = ranking_set(rows, scores, 1.0)
    blend_rankings = ranking_set(rows, scores, alpha)

    variants = {}
    for name, rankings in (
        ("baseline", baseline_rankings),
        ("pure_neural_maxsim", neural_rankings),
        ("calibrated_blend", blend_rankings),
    ):
        variants[name] = {
            "weak": weak_metrics(rows, rankings),
            "judge": judge_metrics(rows, rankings),
        }

    folds = []
    invariant_ok = True
    regression = False
    for fold_index, start in enumerate((24, 36, 48), 1):
        stop = start + 12
        fold_rows = rows[start:stop]
        before_rankings = baseline_rankings[start:stop]
        after_rankings = blend_rankings[start:stop]
        before_weak = weak_metrics(fold_rows, before_rankings)
        after_weak = weak_metrics(fold_rows, after_rankings)
        before_judge = judge_metrics(fold_rows, before_rankings)
        after_judge = judge_metrics(fold_rows, after_rankings)
        for before, after in zip(before_rankings, after_rankings, strict=True):
            invariant_ok &= set(before[:3]) == set(after[:3]) and before[3:] == after[3:]
        monitored = ("success@1", "r@1", "mrr")
        judge_monitored = ("mean_top1_score", "judge_success@1", "ndcg@3")
        fold_regression = any(after_weak[key] < before_weak[key] for key in monitored) or any(
            after_judge[key] < before_judge[key] for key in judge_monitored
        )
        regression |= fold_regression
        folds.append({
            "fold": fold_index,
            "start": start,
            "stop": stop,
            "before_weak": before_weak,
            "after_weak": after_weak,
            "weak_delta": deltas(after_weak, before_weak),
            "before_judge": before_judge,
            "after_judge": after_judge,
            "judge_delta": deltas(after_judge, before_judge),
            "regression": fold_regression,
        })

    strict_gain = any(
        fold["weak_delta"][key] > 0
        for fold in folds
        for key in ("success@1", "r@1", "mrr")
    ) or any(
        fold["judge_delta"][key] > 0
        for fold in folds
        for key in ("mean_top1_score", "judge_success@1", "ndcg@3")
    )
    verdict = "ACCEPT" if invariant_ok and not regression and strict_gain else "REJECT"
    changes = []
    for row, baseline, blend in zip(rows, baseline_rankings, blend_rankings, strict=True):
        if baseline[0] == blend[0]:
            continue
        changes.append({
            "sample_index": row["sample_index"],
            "query": row["query"],
            "before": baseline[0],
            "after": blend[0],
            "before_judge": row["judge"][baseline[0]]["score"],
            "after_judge": row["judge"][blend[0]]["score"],
        })

    cache = load_cache(args.cache)
    result = {
        "model": MODEL,
        "not_colbert": "mistral-embed is sentence-trained; the experiment embeds terms/phrases and sentence chunks, not contextual token vectors",
        "queries": len(rows),
        "texts": len(texts),
        "query_units": len(query_texts),
        "candidate_chunks": len(chunk_texts),
        "embedding_dimension": cache["dimension"],
        "cache_entries": len(cache["vectors"]),
        "training": {"rows": 24, "alpha": alpha, "trials": trials},
        "variants": variants,
        "folds": folds,
        "production_invariant": invariant_ok,
        "verdict": verdict,
        "changes": changes,
    }
    args.json_out.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")

    lines = [
        "# Neural MaxSim experiment",
        "",
        "This is **not ColBERT**. `mistral-embed` is sentence-trained and does not expose contextual token vectors. The experiment embeds query terms/adjacent short phrases and candidate name/summary/fact-sentence chunks, then applies IDF-weighted query-to-candidate MaxSim. It tests the neural late-interaction shape without PyTorch.",
        "",
        f"A blend weight of `{alpha:.2f}` was selected only on the earliest 24 chronological queries. Three later 12-query folds were untouched. Verdict: **{verdict}**.",
        "",
        "## All 60 queries",
        "",
        "| Variant | Success@1 | Success@3 | Success@6 | R@1 | R@3 | R@6 | R@25 | MRR | Judge top1 | Judge-success@1 | Judge nDCG@3 |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    labels = {
        "baseline": "Baseline",
        "pure_neural_maxsim": "Pure neural MaxSim",
        "calibrated_blend": f"Baseline + neural MaxSim (α={alpha:.2f})",
    }
    for name in ("baseline", "pure_neural_maxsim", "calibrated_blend"):
        weak, judge = variants[name]["weak"], variants[name]["judge"]
        lines.append(
            f"| {labels[name]} | {pct(weak['success@1'])} | {pct(weak['success@3'])} | {pct(weak['success@6'])} | "
            f"{pct(weak['r@1'])} | {pct(weak['r@3'])} | {pct(weak['r@6'])} | {pct(weak['r@25'])} | {weak['mrr']:.3f} | "
            f"{judge['mean_top1_score']:.2f} | {pct(judge['judge_success@1'])} | {judge['ndcg@3']:.3f} |"
        )
    lines.extend([
        "",
        "## Untouched chronological folds for the calibrated blend",
        "",
        "| Fold | ΔSuccess@1 | ΔR@1 | ΔMRR | ΔJudge top1 | ΔJudge-success@1 | ΔJudge nDCG@3 | Regression? |",
        "|---:|---:|---:|---:|---:|---:|---:|---|",
    ])
    for fold in folds:
        weak, judge = fold["weak_delta"], fold["judge_delta"]
        lines.append(
            f"| {fold['fold']} | {100*weak['success@1']:+.1f} pp | {100*weak['r@1']:+.1f} pp | {weak['mrr']:+.3f} | "
            f"{judge['mean_top1_score']:+.2f} | {100*judge['judge_success@1']:+.1f} pp | {judge['ndcg@3']:+.3f} | "
            f"{'yes' if fold['regression'] else 'no'} |"
        )
    lines.extend([
        "",
        f"Production invariant (same top-three set and unchanged ranks 4+): **{'pass' if invariant_ok else 'FAIL'}**.",
        "",
        "The proposal is rejected if any untouched fold regresses Success@1, R@1, MRR, independent-judge top1 relevance, judge-success@1, or judge nDCG@3, even when pooled metrics improve.",
        "",
    ])
    args.report.write_text("\n".join(lines))
    print("\n".join(lines))


if __name__ == "__main__":
    main()
