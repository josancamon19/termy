"""Regression checks for the visible-window benchmark and repeated trials."""
import copy
import unittest

import bench_mac as bench


class BenchTests(unittest.TestCase):
    def test_marker_must_change_on_every_input(self):
        self.assertTrue(bench.matches((15, 235, 25), 1))
        self.assertFalse(bench.matches((15, 235, 25), 2))
        self.assertFalse(bench.matches((220, 210, 215), 2))
        self.assertFalse(bench.matches((25, 35, 235), 1))

    def test_alternating_order_is_balanced(self):
        self.assertEqual(bench.order(["base", "termy", "ghostty"], 3), [
            "base", "termy", "ghostty", "termy", "ghostty", "base",
            "ghostty", "base", "termy"])

    def test_incomplete_or_unmatched_echoes_cannot_be_reported(self):
        run = dict(host="termy", grid=[80, 24], edits_ms=[2., 4.] * 15,
                   streaming_ms=[14.] * 30, ticks=100)
        self.assertEqual(bench.visible_summary([run])["edits_ms"]["median"], 3.)
        for change in ({"host": "other"}, {"grid": [81, 24]}, {"edits_ms": [1.]},
                       {"streaming_ms": [float("nan")] * 30}, {"ticks": 0}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                bench.visible_summary([run, {**copy.deepcopy(run), **change}])


if __name__ == "__main__":
    unittest.main()
