"""Protect the numbers shown to readers and their connection to source traces."""
import copy
import json
import unittest
from html.parser import HTMLParser

import benchmark_page as page


class Structure(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids, self.links, self.lines = [], set(), []

    def handle_starttag(self, tag, attributes):
        attrs = dict(attributes)
        if "id" in attrs:
            self.ids.append(attrs["id"])
        if tag == "label" and "for" in attrs:
            self.links.add(attrs["for"])
        if tag == "a" and attrs["href"].startswith("#"):
            self.links.add(attrs["href"][1:])
        if tag == "polyline":
            self.lines.append(len(attrs["points"].split()))


class PageTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = json.loads((page.SITE / "benchmarks.json").read_text())
        cls.html = (page.SITE / "comparisons.html").read_text()

    def test_all_points_labels_and_navigation(self):
        parsed = Structure()
        parsed.feed(page.render(self.html, self.data))
        self.assertEqual(parsed.lines, [96] * 24)
        self.assertEqual(len(parsed.ids), len(set(parsed.ids)))
        self.assertFalse(parsed.links - set(parsed.ids))

    def test_views_follow_the_download(self):
        data = copy.deepcopy(self.data)
        run = data["terminals"][0]
        for sample in run["samples"]:
            sample[2] = 42 * 2**20
        result = page.render(self.html, data)
        self.assertNotEqual(result, self.html)
        self.assertIn("<strong>42.0 MiB</strong>", result)
        self.assertIn("<td>42.0 MiB</td>", result)

    def test_matched_trials_require_the_correct_hosts_and_all_echoes(self):
        data = copy.deepcopy(self.data)
        runs = data["matched"]["current"]
        runs["visible"][0]["streaming_ms"].pop()
        with self.assertRaises(ValueError):
            page.matched(data)
        data = copy.deepcopy(self.data)
        data["matched"]["current"]["resources"] = data["matched"]["ghostty"]["resources"]
        with self.assertRaises(ValueError):
            page.matched(data)

    def test_typing_chart_uses_measured_keys_and_retains_outliers(self):
        data = copy.deepcopy(self.data)
        for run in data["matched"]["current"]["visible"]:
            run["streaming_ms"] = [12.5] * 29 + [159.7]
        html = page.matched(data)
        self.assertIn("12.5 ms", html)
        self.assertIn("159.7 ms", html)
        self.assertIn("mJ", html)
        for i, run in enumerate(data["matched"]["current"]["visible"]):
            run["streaming_ms"] = [9.0 + i] * 30
        self.assertIn("9.0–11.0 ms", page.matched(data))

    def test_ten_session_charts_use_actual_sample_intervals(self):
        run = dict(seconds=2, frames=[20] * 10,
                   samples=[[0, 0, 100, 0], [1100, 110, 103, 80], [2000, 155, 102, 99]])
        html = page.sessions(run)
        self.assertIn("200 frames", html)
        self.assertIn("7.75%", html)
        self.assertIn("103.0 MiB", html)
        self.assertIn("550.0,", html)
        self.assertEqual(html.count('<svg '), 2)

    def test_reply_times_weight_each_run_equally(self):
        data = copy.deepcopy(self.data)
        for run, value in zip(data["matched"]["current"]["resources"], (1.5, 2.5, 99.5)):
            run["comparison"]["cursor_ms"].update(median=value, p95=value, p99=value, worst=value)
        self.assertIn("2.500 ms", page.matched(data))

    def test_public_comparison_shows_one_entry_per_terminal(self):
        self.assertEqual(set(self.data["matched"]), {"current", "ghostty"})
        self.assertNotIn("before_echo", self.data)
        html = page.render(self.html, self.data)
        self.assertNotIn("Termy before", html)
        matched = page.matched(self.data)
        self.assertEqual(matched.count('class="range '), 4)
        for terminal in ("Termy", "Ghostty"):
            self.assertEqual(matched.count(f"<span>{terminal}</span>"), 2)
            self.assertEqual(matched.count(f"</span>{terminal}</th>"), 5)

    def test_submission_reports_the_measured_latency_and_requires_100_keys(self):
        data = copy.deepcopy(self.data)
        echo = data["local"]["metrics"]["Streaming echo incl socket"]
        echo["median"] = 4.25
        self.assertIn("4.25 ms", page.submission(data))
        echo["n"] = 25
        with self.assertRaises(ValueError):
            page.submission(data)

    def test_bad_comparisons_cannot_be_published(self):
        for change in ({"scroll_MiB_s": 0}, {"grid": [1, 1]}, {"terminal": "other"}):
            data = copy.deepcopy(self.data)
            data["terminals"][0]["comparison"].update(change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                page.render(self.html, data)
        with self.assertRaises(ValueError):
            page.render(self.html, {**self.data, "terminals": self.data["terminals"][:-1]})


if __name__ == "__main__":
    unittest.main()
