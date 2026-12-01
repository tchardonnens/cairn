import importlib.util
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("evaluate", Path(__file__).with_name("evaluate.py"))
evaluate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(evaluate)


class EvaluateTest(unittest.TestCase):
    def test_intent_prefers_history_when_explicit_date_is_present(self):
        self.assertEqual(evaluate.temporal_intent("latest state before 2026-10-01"), "history")
        self.assertEqual(evaluate.temporal_intent("current rollout status"), "current")
        self.assertEqual(evaluate.temporal_intent("rollout architecture"), "neutral")

    def test_token_similarity_is_lexical_only(self):
        self.assertEqual(evaluate.token_similarity("migration", "migration"), 1.0)
        self.assertGreater(evaluate.token_similarity("migrate", "migrated"), 0.0)
        self.assertEqual(evaluate.token_similarity("migration", "banana"), 0.0)

    def test_metrics_count_query_success_and_entity_recall_differently(self):
        cases = [{"gold": ["a", "b"]}]
        result = evaluate.metrics(cases, [["a", "x", "b"]])
        self.assertEqual(result.success[1], 1.0)
        self.assertEqual(result.recall[1], 0.5)
        self.assertEqual(result.recall[3], 1.0)
        self.assertEqual(result.mrr, 1.0)

    def test_time_folds_never_train_on_future_rows(self):
        cases = [{"timestamp": i} for i in range(100)]
        for train, test in evaluate.time_folds(cases):
            self.assertLess(train[-1]["timestamp"], test[0]["timestamp"])

    def test_future_metadata_and_facts_are_excluded(self):
        candidate = {
            "id": "project:x",
            "context": {
                "name": "future renamed entity",
                "summary": "future summary",
                "updated_at": 20,
                "facts": [
                    {"text": "historical fact", "source": "old.md", "created_at": 5},
                    {"text": "future fact", "source": "new.md", "created_at": 15},
                ],
            },
        }
        text = evaluate.context_text(candidate, 10)
        self.assertIn("historical fact", text)
        self.assertNotIn("future renamed entity", text)
        self.assertNotIn("future fact", text)
        self.assertEqual(evaluate.candidate_time(candidate, 10), 5)


if __name__ == "__main__":
    unittest.main()
