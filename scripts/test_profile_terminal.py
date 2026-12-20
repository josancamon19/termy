"""Exercise the macOS profile reader with deterministic cumulative counters."""
import copy
import unittest

import profile_terminal as profile


class ProfileTests(unittest.TestCase):
    def setUp(self):
        self.trace = {
            "version": 1,
            "host": "termy",
            "grid": [80, 24],
            "verified": list(profile.PHASES),
            "samples": [
                [250 * i, 25 * i, (50 + i) * 2**20, 5 * i, 7] for i in range(97)
            ],
        }

    def test_real_interval_and_phase_boundaries(self):
        data = profile.summarize(self.trace)
        self.assertEqual(data["cpu_ms"], 2400)
        self.assertEqual(data["phases"]["Idle"]["cpu_pct"], 10)
        self.assertEqual(data["phases"]["Typing"]["peak_mib"], 82)
        self.assertEqual(data["peak_mib"], 146)
        self.assertEqual(data["switches"], 480)
        self.assertEqual(data["growth_mib"], 96)
        self.assertEqual(len(data["series"]), 96)
        self.trace["samples"][1][0] = 200
        self.assertEqual(profile.summarize(self.trace)["series"][0]["cpu_pct"], 12.5)

    def test_a_busy_multithreaded_host_can_exceed_one_core(self):
        for sample in self.trace["samples"]:
            sample[1] *= 12
        self.assertEqual(profile.summarize(self.trace)["cpu_pct"], 120)

    def test_incomplete_misordered_and_invalid_readings_fail(self):
        for field, value in [(0, 0), (1, -1), (2, float("inf")), (3, -1), (4, 0)]:
            trace = copy.deepcopy(self.trace)
            trace["samples"][1][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                profile.summarize(trace)
        for key in ("verified", "samples"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                profile.summarize({**self.trace, key: self.trace[key][:-1]})

    def test_energy_needs_cumulative_samples_across_every_phase(self):
        self.trace["energy_nj"] = [i * 1000000 for i in range(97)]
        result = profile.summarize(self.trace)
        self.assertEqual(result["energy_mj"], 96)
        self.assertEqual(result["phases"]["Typing"]["energy_mj"], 16)
        for invalid in ([0] * 96, [3, 1] + [4] * 95, [float("nan")] * 97):
            with self.assertRaises(ValueError):
                profile.summarize({**self.trace, "energy_nj": invalid})

    def test_identical_output_budget_on_every_host(self):
        batches = profile.batches()
        self.assertEqual([len(items) for items, _ in batches], [0, 48, 120, 120, 120, 0])
        self.assertTrue(all(len(data) == 512 * 64 for data in batches[4][0]))
        self.assertIn("日本語".encode(), b"".join(batches[2][0]))


if __name__ == "__main__":
    unittest.main()
