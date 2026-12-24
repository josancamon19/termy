"""Validate the test and benchmark logs before producing GitHub release notes."""
import json
import math
import os
import re
import sys
from pathlib import Path

import soak
from profile_terminal import check_comparison, summarize

CPU = {
    "Assistant PTY first update": 12, "Assistant PTY streamed update": 24,
    "Full snapshot": 200, "Single row snapshot": 200, "Parser 16384 lines": 13, "VTE 16384 lines": 13,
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


def read(directory, soak_seconds=10):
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
    result = dict(commit=os.environ.get("GITHUB_SHA", "local"),
                  metal=metal, passed=passed, skipped=skipped, metrics=numbers)
    if metal == "yes":
        path = directory / "profile.json"
        if not path.is_file():
            raise ValueError("Missing terminal resource profile")
        trace = json.loads(path.read_text())
        if trace["host"] != "termy" or trace["grid"] != [80, 24]:
            raise ValueError("Unexpected process or window in terminal profile")
        summarize(trace)
        check_comparison(trace)
        result["resources"] = trace
        path = directory / "soak.json"
        if not path.is_file():
            raise ValueError("Missing ten-tab run")
        run = json.loads(path.read_text())
        if run["seconds"] != soak_seconds:
            raise ValueError("Incorrect ten-tab duration")
        soak.summarize(run)
        result["soak"] = run
    return result


def resource_changes(current, previous):
    """Only compare compatible main-process traces. Old reports may lack burst data."""
    if not previous or any(current[k] != previous.get(k)
                           for k in ("version", "host", "grid", "verified")):
        return []
    before, after = summarize(previous), summarize(current)
    fields = [("CPU time (ms)", "cpu_ms"), ("Peak RSS (MiB)", "peak_mib"),
              ("Context switches", "switches"), ("Energy (mJ)", "energy_mj")]
    if "comparison" in previous:
        check_comparison(previous)
        before["speed"] = previous["comparison"]["scroll_MiB_s"]
        after["speed"] = current["comparison"]["scroll_MiB_s"]
        fields.append(("Scrolling (MiB/s)", "speed"))
    lines = ["", "### Resource changes", "",
             "Lower is better for usage. Higher is better for scrolling. These are separate runner jobs.", "",
             "| Measurement | Previous | This run | Change |", "|---|---:|---:|---:|"]
    for title, key in fields:
        if key in before and key in after:
            old, new = before[key], after[key]
            delta = f"{new / old - 1:+.1%}" if old else "—"
            decimals = 0 if key == "switches" else 1
            lines.append(f"| {title} | {old:.{decimals}f} | {new:.{decimals}f} | {delta} |")
    return lines


def markdown(report, previous=None):
    sha = report["commit"]
    compare = previous is not None and previous.get("metal") == report["metal"]
    lines = ["## Termy for Apple silicon · macOS 15+", "",
             "Open `Termy-arm64.dmg` and drag `Termy.app` into Applications. "
             "Eject the disk image and open Termy from Applications. You can also drag the installed app to the Dock.", "",
             "The bundle is ad hoc signed and has no Apple notarization. Verify the attached SHA-256 checksum.",
             "", f"Commit `{sha}` passed **{report['passed']} functional checks**. "
             "CI verified the disk image and ZIP.", ""]
    if report["metal"] == "no":
        lines.append("**This runner has no Metal device.** GPU, window, graphical probe and interactive latency tests were omitted.")
    else:
        lines.append("CI launched the installed app through macOS after ejecting the disk image. "
                     "Termy rendered shell output on its own PTY without starting Apple Terminal. "
                     "Metal, rendered pixel checks and hidden-window tests also passed.")
    lines.extend(["Live agent sessions, personal clipboard tests and visible-window benchmarks are excluded.",
                  "", "### Release timings in milliseconds", ""])
    if compare:
        base = previous.get("commit", "")
        source = f"`{base[:7]}`" if re.fullmatch("[0-9a-f]{40}", base) else "the previous CI prerelease"
        lines.extend([f"Median change from {source} is shown for matching sample counts. "
                      "Negative values are faster. Runner load varies between jobs.", ""])
    lines.extend(["| Workload | Samples | Median | p95 | p99 | Max |" + (" Change |" if compare else ""),
                  "|---|---:|---:|---:|---:|---:|" + ("---:|" if compare else "")])
    for name, stats in report["metrics"].items():
        line = f"| {name} | {stats['n']} | {stats['median']:.3f} | {stats['p95']:.3f} | {stats['p99']:.3f} | {stats['max']:.3f} |"
        if compare:
            old = previous["metrics"].get(name, {})
            delta = "—"
            if old.get("n") == stats["n"] and old["median"] > 0:
                delta = f"{stats['median'] / old['median'] - 1:+.1%}"
            line += f" {delta} |"
        lines.append(line)
    lines.extend(["", "Times include a real PTY for bulk output. Resize separates time on the caller from time until the grid settles.",
                  "CPU frames use 379 × 78 cells and are checked against a fresh rebuild. Short series have limited tail precision."])
    lines.append("Snapshot timings compare a full 379 × 78 grid conversion with updating one row. "
                 "The parser test runs 16,384 lines without a PTY or GPU.")
    lines.append("Assistant timings use an offline interactive child with 12 typed messages, progress updates, wide characters, a table and a code block. They exclude model and network time.")
    if report["metal"] == "yes":
        lines.append("Key times end at frame submission. Streaming echo also includes the automation socket. Prompt tests add 270 ms to shell startup.")
        resources = summarize(report["resources"])
        lines.extend(["", "### Terminal resources over 24 seconds", "",
                      "One hidden 80 × 24 Termy window running six four-second phases. "
                      "CPU is relative to one core. RSS is resident memory. Both cover "
                      "the terminal process alone. The 250 ms samples are in `metrics.json`.", "",
                      "| Phase | Mean CPU | CPU time (ms) | Peak RSS (MiB) | End RSS (MiB) | Context switches |",
                      "|---|---:|---:|---:|---:|---:|"])
        for name, phase in resources["phases"].items():
            lines.append(f"| {name} | {phase['cpu_pct']:.2f}% | {phase['cpu_ms']:.1f} | "
                         f"{phase['peak_mib']:.1f} | {phase['rss_mib']:.1f} | {phase['switches']} |")
        if "energy_mj" in resources:
            lines.extend(["", f"macOS estimated {resources['energy_mj']:.1f} mJ for the terminal process "
                          "during the 24-second trace. System and display energy are excluded."])
        if compare:
            lines.extend(resource_changes(report["resources"], previous.get("resources")))
        speed = report["resources"]["comparison"]
        multi = soak.summarize(report["soak"])
        lines.extend(["", "### Verified cursor replies", "",
                      f"**Burst scrolling** reached {speed['scroll_MiB_s']:.1f} MiB/s at the median of seven "
                      "3.875 MiB bursts. These timers end at a verified cursor reply, before checking any pixels.",
                      "", "| Workload | Samples | Median (ms) | p95 (ms) |",
                      "|---|---:|---:|---:|"])
        for title, field in (("Move", "cursor_ms"), ("Repaint", "redraw_ms"), ("Burst", "scroll_ms")):
            entry = speed[field]
            lines.append(f"| {title} | {entry['n']} | {entry['median']:.3f} | {entry['p95']:.3f} |")
        lines.extend(["", "### Ten simultaneous offline sessions", "",
                      f"Ten hidden PTYs rendered {multi['updates']:,} frames across ten tabs. All ten "
                      f"showed their own final acknowledgment. During the {report['soak']['seconds']:,}-second sample, the main app "
                      f"used {multi['cpu']:.2f}% of one core and peaked at {multi['peak']:.1f} MiB RSS "
                      f"({multi['growth']:+.1f} MiB change). Child processes are excluded."])
        lines.extend(["", "[Compare six terminals on the same Mac](https://termy-app.web.app/comparisons.html)"])
    if "GITHUB_RUN_ID" in os.environ:
        link = f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
        lines.extend(["", f"[Test log and artifacts]({link})"])
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    folder = Path(sys.argv[1])
    results = read(folder, soak_seconds=int(os.environ.get("TERMY_SOAK_SECONDS", "10")))
    baseline = os.environ.get("TERMY_BASELINE")
    previous = json.loads(Path(baseline).read_text()) if baseline else None
    (folder / "metrics.json").write_text(json.dumps(results, indent=2) + "\n")
    (folder / "report.md").write_text(markdown(results, previous))
