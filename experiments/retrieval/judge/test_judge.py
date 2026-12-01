import importlib.util
import math
import unittest
from pathlib import Path

ROOT = Path(__file__).parent


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


run_judge = load("run_judge")
analyze = load("analyze")


class JudgeExperimentTest(unittest.TestCase):
    def test_future_metadata_is_withheld(self):
        candidate = {
            "id": "x",
            "context": {
                "name": "future name",
                "summary": "future summary",
                "updated_at": 20,
                "facts": [
                    {"text": "old fact", "source": "old", "created_at": 5},
                    {"text": "future fact", "source": "new", "created_at": 15},
                ],
            },
        }
        safe = run_judge.safe_candidate(candidate, 10)
        self.assertIsNone(safe["name"])
        self.assertEqual([fact["text"] for fact in safe["facts"]], ["old fact"])

    def test_ndcg_is_one_for_ideal_order(self):
        scores = [10, 7, 1]
        self.assertEqual(analyze.dcg(scores) / analyze.dcg(sorted(scores, reverse=True)), 1.0)

    def test_metrics_allow_multiple_relevant_candidates(self):
        row = {
            "scores": {"a": 9, "b": 8, "c": 1},
            "ranked": ["b", "a", "c"],
        }
        result = analyze.metrics([row], "ranked")
        self.assertEqual(result["judge_success@1"], 1.0)
        self.assertGreater(result["ndcg@3"], 0.9)
        self.assertLess(result["ndcg@3"], 1.0)

    def test_response_schema_requires_every_candidate(self):
        schema = run_judge.response_schema(["a", "b"])
        judgments = schema["properties"]["judgments"]
        self.assertEqual(judgments["required"], ["a", "b"])
        self.assertFalse(judgments["additionalProperties"])

    def test_fusion_only_reorders_top_three(self):
        candidates = [
            {
                "id": name,
                "rank": rank,
                "score": 1.0 / rank,
                "channel_ranks": {"keyword": rank},
                "context": {"fact_count": rank},
            }
            for rank, name in enumerate(["a", "b", "c", "d"], 1)
        ]
        ranking = analyze.fusion_ranking({"candidates": candidates}, analyze.EXPECTED_FUSION)
        self.assertEqual(set(ranking[:3]), {"a", "b", "c"})
        self.assertEqual(ranking[3:], ["d"])


if __name__ == "__main__":
    unittest.main()
