import importlib.util
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("neural_maxsim", Path(__file__).with_name("run.py"))
module = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(module)


class NeuralMaxSimTest(unittest.TestCase):
    def test_query_units_include_terms_and_adjacent_phrases(self):
        self.assertEqual(
            module.query_units("connectors session reuse"),
            ["connectors", "session", "reuse", "connectors session", "session reuse"],
        )

    def test_candidate_chunks_withhold_future_metadata_and_facts(self):
        candidate = {
            "id": "x",
            "context": {
                "name": "future name",
                "summary": "future summary",
                "updated_at": 20,
                "facts": [
                    {"text": "old fact. Second sentence.", "created_at": 5},
                    {"text": "future fact", "created_at": 15},
                ],
            },
        }
        self.assertEqual(module.candidate_chunks(candidate, 10), ["x", "old fact.", "Second sentence."])

    def test_maxsim_prefers_matching_chunk(self):
        vectors = {
            "session": [1.0, 0.0],
            "reuse": [0.0, 1.0],
            "session reuse": [0.7, 0.7],
            "good matching one": [1.0, 0.0],
            "matching two": [0.0, 1.0],
            "bad unrelated": [-1.0, 0.0],
        }
        row = {
            "query": "session reuse",
            "timestamp": 10,
            "candidates": [
                {"id": "good", "context": {"updated_at": 1, "name": "matching one", "summary": "matching two", "facts": []}},
                {"id": "bad", "context": {"updated_at": 1, "name": "unrelated", "facts": []}},
            ],
        }
        scores = module.neural_scores(row, vectors)
        self.assertGreater(scores["good"], scores["bad"])

    def test_rerank_preserves_everything_outside_top_three(self):
        row = {
            "candidates": [
                {"id": name, "rank": rank, "score": 1.0 / rank}
                for rank, name in enumerate(["a", "b", "c", "d"], 1)
            ]
        }
        ranking = module.rerank(row, {"a": 0.0, "b": 1.0, "c": 0.5}, 1.0)
        self.assertEqual(set(ranking[:3]), {"a", "b", "c"})
        self.assertEqual(ranking[3:], ["d"])

    def test_cosine(self):
        self.assertAlmostEqual(module.cosine([1.0, 0.0], [1.0, 0.0]), 1.0)
        self.assertAlmostEqual(module.cosine([1.0, 0.0], [0.0, 1.0]), 0.0)


if __name__ == "__main__":
    unittest.main()
