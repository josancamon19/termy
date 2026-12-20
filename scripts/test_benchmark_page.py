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
