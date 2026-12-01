import json
import tempfile
import unittest
from pathlib import Path

import rerank


class RerankTest(unittest.TestCase):
    def test_time_folds_do_not_leak(self):
        rows = [{"timestamp": timestamp} for timestamp in range(10)]
        for _, train, test in rerank.temporal_folds(rows):
            self.assertLess(max(row["timestamp"] for row in train), min(row["timestamp"] for row in test))

    def test_top_three_rerank_preserves_recall_at_three_and_beyond(self):
        row = {"gold": ["a"], "candidates": [
            {"id": "x", "rank": 1}, {"id": "a", "rank": 2}, {"id": "y", "rank": 3}, {"id": "z", "rank": 4}
        ]}
        before = rerank.metrics([row])
        ranked = rerank.rank_rows([row], lambda _row, candidate: {"a": 3, "y": 2, "x": 1}.get(candidate["id"], 0))
        after = rerank.metrics([row], ranked)
        self.assertEqual(before["success@3"], after["success@3"])
        self.assertEqual(before["r@6"], after["r@6"])
        self.assertEqual(before["r@25"], after["r@25"])

    def test_frozen_fusion_reproduces_keyword_over_semantic_regression(self):
        config = (2.0, 0.0, 0.5, 0.0, 0.05)
        result = rerank.keyword_semantic_counterexample(config)
        self.assertEqual(result["baseline_first"], "svc:auth")
        self.assertEqual(result["fusion_first"], "svc:billing")
        self.assertFalse(result["passed"])
        for previous in rerank.PREVIOUS_FUSION_CONFIGS.values():
            self.assertFalse(rerank.keyword_semantic_counterexample(previous)["passed"])

    def test_label_review_parser_reads_reviewed_queries(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "review.md"
            path.write_text("| Query | Verdict | Why |\n|---|---|---|\n| `one query` | Clean | direct |\n")
            self.assertEqual(rerank.parse_label_review(path), {"one query": "Clean"})

    def test_loader_requires_v2(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "data.jsonl"
            path.write_text(json.dumps({"schema_version": 1}) + "\n")
            with self.assertRaisesRegex(ValueError, "schema_version 2"):
                rerank.load_rows(path)

    def test_metrics_distinguish_query_success_and_entity_recall(self):
        rows = [{"gold": ["a", "b"], "candidates": [{"id": "a"}, {"id": "x"}, {"id": "b"}]}]
        result = rerank.metrics(rows)
        self.assertEqual(result["success@1"], 1.0)
        self.assertEqual(result["r@1"], 0.5)
        self.assertEqual(result["r@6"], 1.0)


if __name__ == "__main__":
    unittest.main()
