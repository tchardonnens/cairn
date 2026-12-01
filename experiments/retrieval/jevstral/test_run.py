import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location("jevstral_run", pathlib.Path(__file__).with_name("run.py"))
mod = importlib.util.module_from_spec(spec); spec.loader.exec_module(mod)

class JevStralTest(unittest.TestCase):
    def test_promote_only_reorders_top_three(self):
        base=["a","b","c","d"]
        self.assertEqual(mod.promote(base,"c"),["c","a","b","d"])
        self.assertEqual(mod.promote(base,"d"),base)
    def test_payload_has_choice_and_pointwise_questions(self):
        row={"query":"q","candidates":[{"id":x,"context":{}} for x in "abc"]}
        payload=mod.request_payload(row)
        self.assertEqual(payload["model"],"systemone")
        self.assertEqual(set(payload["questions"]),{"best","a","b","c"})
    def test_metrics_preserve_breadth_for_top_three_promotion(self):
        rows=[{"gold":["c"],"baseline":["a","b","c","d"],"choice":["c","a","b","d"]}]
        self.assertEqual(mod.metrics(rows,"baseline")["success@3"],mod.metrics(rows,"choice")["success@3"])
        self.assertEqual(mod.metrics(rows,"baseline")["r@6"],mod.metrics(rows,"choice")["r@6"])

if __name__ == "__main__": unittest.main()
