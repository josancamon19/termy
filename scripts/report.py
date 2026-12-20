"""Validate the test and benchmark logs before producing GitHub release notes."""
import json
import math
import os
import re
import sys
from pathlib import Path

CPU = {
    "Assistant PTY first update": 12, "Assistant PTY streamed update": 24,
    "CPU full frame": 200, "CPU single row": 200, "8 MiB through PTY": 7,
    **{f"Resize {size} {phase}": 5 for size in (10000, 100000)
       for phase in ("caller", "settled")},
}
METAL = {
    "Assistant message to frame": 12, "Assistant streamed frame": 24,
    "Key to submission": 200, "New tab first frame": 10, "Streaming echo incl socket": 100,
    "Cold prompt": 6, "Prewarmed prompt": 6, "Startup from main": 10,
    "Ultrawide encode": 200, "Ultrawide incl GPU": 200, "Full redraw": 200, "Streaming row": 200,
}


def read(directory):
    metal = (directory / "metal").read_text().strip()
    if metal not in ("yes", "no"):
        raise ValueError("Missing Metal probe result")
    tests = (directory / "tests.log").read_text()
    measurements = (directory / "measurements.log").read_text()
    totals = re.findall(r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored;", tests)
    if not totals or "test result: FAILED" in tests + measurements:
        raise ValueError("Missing or failed tests")
    passed = sum(int(n) for n, _ in totals)
    skipped = tests.count("skipped (set TERMY_")
    # Some old opt-in integration tests return early after logging a skip.
    passed -= skipped
    if passed < 400:
        raise ValueError(f"Incomplete functional suite ({passed})")
    numbers = {}
    for line in measurements.splitlines():
        if "PERF|" not in line:
            continue
        label, n, *values = line.split("PERF|", 1)[1].split("|")
        times = list(map(float, values))
        if (len(times) != 4 or times != sorted(times) or label in numbers or
                not all(math.isfinite(x) and x >= 0 for x in times)):
            raise ValueError(f"Invalid measurements for {label}")
        numbers[label] = dict(n=int(n), **dict(zip(("median", "p95", "p99", "max"), times)))
    expected = {**CPU, **(METAL if metal == "yes" else {})}
    for label, n in expected.items():
        if numbers.get(label, {}).get("n") != n:
            raise ValueError(f"Incomplete measurements for {label}")
    return dict(metal=metal, passed=passed, skipped=skipped, metrics=numbers)


def markdown(report):
    sha = os.environ.get("GITHUB_SHA", "local")
    lines = ["## Termy for Apple silicon · macOS 15+", "",
             f"Commit `{sha}` passed **{report['passed']} functional checks**.",
             "The bundle is ad hoc signed and has no Apple notarization. Verify the attached SHA-256 checksum.",
             ""]
    if report["metal"] == "no":
        lines.append("**This runner has no Metal device.** GPU, window, graphical probe and interactive latency tests were omitted.")
    else:
        lines.append("Metal, rendered pixel checks and hidden-window tests ran on this Mac.")
    lines.extend(["Live agent sessions, personal clipboard tests and visible-window checks are excluded.",
                  "", "### Release timings in milliseconds", "",
                  "| Workload | Samples | Median | p95 | p99 | Max |",
                  "|---|---:|---:|---:|---:|---:|"])
    for name, stats in report["metrics"].items():
        lines.append(f"| {name} | {stats['n']} | {stats['median']:.3f} | {stats['p95']:.3f} | {stats['p99']:.3f} | {stats['max']:.3f} |")
    lines.extend(["", "Times include a real PTY for bulk output. Resize separates time on the caller from time until the grid settles.",
                  "CPU frames use 379 × 78 cells and are checked against a fresh rebuild. Short series have limited tail precision."])
    lines.append("Assistant timings use an offline interactive child with 12 typed messages, progress updates, wide characters, a table and a code block. They exclude model and network time.")
    if report["metal"] == "yes":
        lines.append("Key times end at frame submission. Streaming echo also includes the automation socket. Prompt tests add 270 ms to shell startup.")
    if "GITHUB_RUN_ID" in os.environ:
        link = f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
        lines.extend(["", f"[Test log and artifacts]({link})"])
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    folder = Path(sys.argv[1])
    results = read(folder)
    (folder / "metrics.json").write_text(json.dumps(results, indent=2) + "\n")
    (folder / "report.md").write_text(markdown(results))
