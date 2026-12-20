"""Check the publication gate with small, deliberately incomplete logs."""
import copy
import tempfile
import unittest
from pathlib import Path

import report


class ReleaseReport(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.tests = self.root / "tests.log"
        self.tests.write_text(
            "agent: skipped (set TERMY_AGENT_TESTS=1)\n"
            "test result: ok. 501 passed; 0 failed; 4 ignored;\n"
        )
        self.measurements = self.root / "measurements.log"
        self.rows = [
            f"PERF|{name}|{n}|1|2|3|4\n" for name, n in report.CPU.items()
        ]
        self.measurements.write_text("".join(self.rows))
        self.metal = self.root / "metal"
        self.metal.write_text("no")

    def test_excludes_opt_in_and_ignored_tests(self):
        current = report.read(self.root)
        self.assertEqual(current["passed"], 500)
        self.assertEqual(current["skipped"], 1)
        self.assertIn("no Metal device", report.markdown(current))

    def test_missing_duplicate_or_impossible_results_stop_publication(self):
        for bad in ("", self.rows[0] * 2, self.rows[0].replace("|12|", "|11|"),
                    self.rows[0].replace("|2|", "|nan|"), self.rows[0].replace("|2|", "|8|")):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.measurements.write_text(bad + "".join(self.rows[1:]))
                report.read(self.root)

    def test_failure_after_success_still_fails(self):
        self.tests.write_text(self.tests.read_text() + "test result: FAILED.\n")
        with self.assertRaises(ValueError):
            report.read(self.root)

    def test_metal_requires_all_window_timings(self):
        self.metal.write_text("yes")
        with self.assertRaisesRegex(ValueError, "Assistant message to frame"):
            report.read(self.root)

    def test_only_compare_matching_runs_and_sample_counts(self):
        current = report.read(self.root)
        previous = copy.deepcopy(current)
        previous["commit"] = "a" * 40
        previous["metrics"]["CPU full frame"]["median"] = 2
        previous["metrics"]["CPU single row"].update(n=1, median=0.5)
        body = report.markdown(current, previous)
        self.assertIn("-50.0%", body)
        self.assertNotIn("+100.0%", body)
        previous["metal"] = "yes"
        self.assertNotIn("-50.0%", report.markdown(current, previous))


if __name__ == "__main__":
    unittest.main()
