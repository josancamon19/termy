import unittest

import soak


class SoakTests(unittest.TestCase):
    def test_rates_use_actual_elapsed_time_and_require_ten_submitted_echoes(self):
        run = dict(seconds=2, samples=[[0, 0, 100, 0], [1001, 150, 105, 80],
                                       [2001, 180, 102, 98]], frames=list(range(15, 25)))
        summary = soak.summarize(run)
        self.assertAlmostEqual(summary["cpu"], 8.9955, places=3)
        self.assertEqual(summary["peak"], 105)
        self.assertEqual(summary["growth"], 2)
        self.assertEqual(summary["updates"], 195)
        for changes in (dict(seconds=10), dict(frames=[10] * 9), dict(frames=[10] * 9 + [0]),
                        dict(frames=[10] * 9 + [2]),
                        dict(samples=run["samples"][:2]), dict(samples=run["samples"][::-1])):
            with self.assertRaises(ValueError):
                soak.summarize({**run, **changes})


if __name__ == "__main__":
    unittest.main()
