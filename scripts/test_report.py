"""Check the publication gate with small, deliberately incomplete logs."""
import copy
import json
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

    def test_install_instructions_and_launch_coverage(self):
        body = report.markdown(report.read(self.root))
        self.assertIn("Termy-arm64.dmg", body)
        self.assertIn("Termy.app", body)
        self.assertIn("Applications", body)
        self.assertNotIn("launched the installed app", body)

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

    def test_metal_requires_a_real_complete_termy_trace(self):
        self.metal.write_text("yes")
        with self.measurements.open("a") as output:
            for name, n in report.METAL.items():
                output.write(f"PERF|{name}|{n}|1|2|3|4\n")
        with self.assertRaisesRegex(ValueError, "profile"):
            report.read(self.root)
        trace = dict(version=1, host="termy", grid=[80, 24],
                     verified=["Idle", "Typing", "Streaming", "Redraw", "Scrolling", "Recovery"],
                     samples=[[i * 250, i, 60 * 2**20, i * 10, 6] for i in range(97)])
        trace["comparison"] = dict(terminal="termy", grid=[80, 24], scroll_bytes=4063232,
            scroll_MiB_s=77.5, **{k: dict(n=n, median=50, p95=60, p99=60, worst=65)
            for k, n in [("cursor_ms", 350), ("redraw_ms", 210), ("scroll_ms", 7)]})
        trace["energy_nj"] = [i * 1000000 for i in range(97)]
        path = self.root / "profile.json"
        path.write_text(json.dumps(trace))
        with self.assertRaisesRegex(ValueError, "ten-tab"):
            report.read(self.root)
        multi = dict(seconds=10, samples=[[i * 1000, i * 100, 115, 100 * i] for i in range(11)],
                     frames=[60] * 10)
        (self.root / "soak.json").write_text(json.dumps(multi))
        result = report.read(self.root)
        self.assertEqual(result["resources"], trace)
        self.assertEqual(result["soak"], multi)
        previous = copy.deepcopy(result)
        # Older releases only contained the process trace.
        previous["resources"].pop("energy_nj")
        previous["resources"].pop("comparison")
        for point in previous["resources"]["samples"]:
            point[1] *= 2
        body = report.markdown(result, previous)
        self.assertIn("launched the installed app", body)
        self.assertIn("| CPU time (ms) | 192.0 | 96.0 | -50.0% |", body)
        self.assertNotIn("| Scrolling (MiB/s) |", body)
        self.assertIn("| Scrolling (MiB/s) | 77.5 | 77.5 | +0.0% |", report.markdown(result, result))
        previous["resources"]["grid"] = [81, 24]
        self.assertNotIn("Resource changes", report.markdown(result, previous))
        for value in ["77.5 MiB/s", "96.0 mJ", "115.0 MiB", "600 frames",
                      "| Move | 350 | 50.000 | 60.000 |", "| Repaint | 210 | 50.000 | 60.000 |"]:
            self.assertIn(value, report.markdown(result))
        with self.assertRaisesRegex(ValueError, "duration"):
            report.read(self.root, soak_seconds=1800)
        long_run = dict(seconds=1800, frames=[14500] * 10,
                        samples=[[i * 1000, i * 40, 115, 10 * i] for i in range(1801)])
        (self.root / "soak.json").write_text(json.dumps(long_run))
        extended = report.read(self.root, soak_seconds=1800)
        self.assertIn("1,800-second", report.markdown(extended))
        (self.root / "soak.json").write_text(json.dumps(multi))
        path.write_text(json.dumps({**trace, "comparison": {**trace["comparison"], "scroll_MiB_s": 8000}}))
        with self.assertRaises(ValueError):
            report.read(self.root)
        self.assertIn("| Recovery | 0.40% |", report.markdown(result))
        for change in ({"host": "another"}, {"grid": [120, 36]}, {"samples": trace["samples"][:-1]}):
            with self.subTest(change=next(iter(change))), self.assertRaises(ValueError):
                path.write_text(json.dumps({**trace, **change}))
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
