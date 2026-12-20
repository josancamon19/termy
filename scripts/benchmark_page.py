"""Build the no-script comparisons page from the downloadable measurements."""
import argparse
from html import escape
import json
import math
from pathlib import Path
import re

from profile_terminal import PHASES, HOSTS, summarize
from report import CPU, METAL

SITE = Path(__file__).resolve().parents[1] / "site"
METRICS = {
    "cpu": ("cpu_pct", "CPU use as a percentage of one core", "%"),
    "rss": ("rss_mib", "Resident memory in MiB", ""),
    "switches": ("switches_s", "Context switches per second", ""),
    "threads": ("threads", "Threads in the app process", ""),
}
WORK = {
    "cursor": ("cursor_ms", 350, "350 cursor moves with a position request after each move."),
    "paint": ("redraw_ms", 210, "210 colored repaints of 70 columns × 20 rows, each followed by a position request."),
    "burst": ("scroll_ms", 7, "Seven bursts of 65,536 lines. With seven samples, p95 and p99 both equal the slowest burst."),
}


def check(data):
    runs = data["terminals"]
    if len(runs) != len(HOSTS) or {t["host"] for t in runs} != HOSTS:
        raise ValueError("Expected one trace per terminal")
    for trace in runs:
        summarize(trace)
        probe = trace["comparison"]
        if (trace["host"] != probe["terminal"] or trace["grid"] != probe["grid"] or min(trace["grid"]) < 20
                or trace["grid"][0] < 72 or probe["scroll_bytes"] != 4063232):
            raise ValueError("Mismatched workload or window")
        for field, n, _ in WORK.values():
            item = probe[field]
            series = [item[k] for k in ("median", "p95", "p99", "worst")]
            if item["n"] != n or not all(0 < v < math.inf for v in series) or series != sorted(series):
                raise ValueError("Invalid reply statistics")
        if not math.isclose(probe["scroll_MiB_s"], 3875 / probe["scroll_ms"]["median"]):
            raise ValueError("Inconsistent throughput")
    for name, n in {**CPU, **METAL}.items():
        if data["local"]["metrics"][name]["n"] != n:
            raise ValueError(f"Missing measurements for {name}")


def table(title, headers, rows):
    def row(items):
        return ('<tr><th scope="row">' + items[0] + '</th>'
                + ''.join(f"<td>{v}</td>" for v in items[1:]) + '</tr>')
    head = ''.join(f'<th scope="col">{v}</th>' for v in headers)
    body = '\n'.join(row(r) for r in rows)
    return (f'<div class="scroll" tabindex="0" role="region" aria-label="{title}">'
            f'<table><caption class="sr">{title}</caption><thead><tr>{head}</tr></thead>\n'
            f'<tbody>\n{body}\n</tbody></table></div>')


def marker(i, name):
    return f'<span class="c{i} dot" aria-hidden="true"></span>{escape(name)}'


def timeline(runs, stats):
    legend = ''.join(
        f'<label class="c{i}"><input type="checkbox" id="show{i}" checked>{escape(t["name"])}</label>'
        for i, t in enumerate(runs)
    )
    # Labels sit outside the SVG so they remain legible at phone widths.
    yield f'<div class="legend" role="group" aria-label="Visible terminals">{legend}</div>'
    for key, (field, label, unit) in METRICS.items():
        top = max(x[field] for d in stats for x in d["series"])
        step = next(s for s in [1, 2, 3, 4, 5, 10, 15, 20, 25, 50, 100, 200, 250, 500,
                                750, 1000, 2000, 2500, 5000, 10000] if s * 4 >= top)
        yield f'<div class="chart {key}-view"><p>{label}</p>'
        short = ("Idle", "Type", "Stream", "Draw", "Scroll", "Rest")
        yield '<div class="names">' + ''.join(
            f'<span>{n}</span><span>{s}</span>' for n, s in zip(PHASES, short)) + '</div>'
        yield '<div class="plot">'
        yield '<div class="axis">' + ''.join(f'<span>{step * j}{unit}</span>' for j in range(4, -1, -1)) + '</div>'
        yield f'<svg viewBox="0 0 960 240" preserveAspectRatio="none" role="img" aria-label="{label} over 24 seconds">'
        yield '<path class="grid" d="M0 0H960 M0 60H960 M0 120H960 M0 180H960 M0 240H960 M160 0V240 M320 0V240 M480 0V240 M640 0V240 M800 0V240"/>'
        for i in reversed(range(len(runs))):
            # Each value is the interval ending at this timestamp. Draw
            # straight segments with no smoothing or invented intermediate peaks.
            points = ' '.join(f'{min(960, raw[0] / 25):.1f},{240 - pt[field] * 60 / step:.2f}'
                              for raw, pt in zip(runs[i]["samples"][1:], stats[i]["series"]))
            yield f'<polyline class="c{i}" points="{points}"><title>{escape(runs[i]["name"])}</title></polyline>'
        yield '</svg></div>'
        yield '<div class="time">' + ''.join(f'<span>{j}s</span>' for j in range(0, 25, 4)) + '</div></div>'


def blocks(data):
    runs = data["terminals"]
    stats = [summarize(run) for run in runs]
    apps = [marker(i, t["name"]) for i, t in enumerate(runs)]
    yield "timeline", '\n'.join(timeline(runs, stats))
    memory = min(range(len(stats)), key=lambda i: stats[i]["peak_mib"])
    cpu = min(range(len(stats)), key=lambda i: stats[i]["cpu_pct"])
    speed = max(runs, key=lambda run: run["comparison"]["scroll_MiB_s"])
    yield "summary", (
        f'<p>{escape(runs[memory]["name"])} had the lowest peak resident memory '
        f'at <strong>{stats[memory]["peak_mib"]:.1f} MiB</strong>. '
        f'On this run, {escape(runs[cpu]["name"])} used the least CPU and '
        f'{escape(speed["name"])} scrolled the most data per second.</p>')
    yield "totals", table("Total resource use", ["Terminal", "Mean CPU", "CPU time", "Peak RSS", "RSS change", "Switches"], [
        [app, f'{d["cpu_pct"]:.2f}%', f'{d["cpu_ms"]:,.0f} ms', f'{d["peak_mib"]:.1f} MiB',
         f'{d["growth_mib"]:+.2f} MiB', f'{d["switches"]:,}'] for app, d in zip(apps, stats)])
    phase_tables = []
    for title, field, suffix in [("Mean CPU", "cpu_pct", "%"), ("Peak RSS in MiB", "peak_mib", "")]:
        phase_tables.append(f"<h4>{title}</h4>" + table(title, ["Terminal", *PHASES], [
            [app] + [f'{d["phases"][p][field]:.2f}{suffix}' for p in PHASES]
            for app, d in zip(apps, stats)]))
    yield "phases", '\n'.join(phase_tables)
    rates = [t["comparison"]["scroll_MiB_s"] for t in runs]
    yield "bars", '<div class="bars">\n' + '\n'.join(
        f'<div class="bar c{i}"><span>{escape(runs[i]["name"])}</span>'
        f'<svg viewBox="0 0 1000 12" preserveAspectRatio="none" aria-hidden="true">'
        f'<rect width="{1000 * rates[i] / max(rates):.2f}" height="12"/></svg>'
        f'<b>{rates[i]:.1f} MiB/s</b></div>'
        for i in sorted(range(len(runs)), key=rates.__getitem__, reverse=True)
    ) + '</div>'
    times = ("median", "p95", "p99", "worst")
    responses = []
    for key, (field, _, description) in WORK.items():
        rows = [[app] + [f'{t["comparison"][field][k]:.3f}' for k in times]
                for app, t in zip(apps, runs)]
        responses.append(f'<div class="response {key}-view"><p>{description} All times in ms.</p>'
                         + table(description, ["Terminal", "Median", "p95", "p99", "Slowest"], rows) + '</div>')
    yield "responses", '\n'.join(responses)
    yield "versions", table("Tested versions", ["App", "Version", "Window"], [
        [a, escape(t["app_version"]), ' × '.join(map(str, t["grid"]))] for a, t in zip(apps, runs)])
    yield "agents", table("Real client input in Termy", ["Client", "Ready", "Key median", "Key p95", "Pixels changed"], [
        [escape(t["name"]), f'{t["ready_ms"]:.0f} ms', f'{t["key_ms"]:.1f} ms', f'{t["key_p95_ms"]:.1f} ms',
         '–'.join(map(str, sorted({min(t['changed_pixels']), max(t['changed_pixels'])})))] for t in data["clients"]])
    m = data["local"]["metrics"]
    first, stream = (m[k]["median"] for k in ("Assistant message to frame", "Assistant streamed frame"))
    yield "assistant", (f'<p>In the offline test, Termy submitted the first response frame in <strong>{first:.2f} ms</strong> '
                        f'and subsequent updates in <strong>{stream:.2f} ms</strong> at the median. '
                        'This isolates terminal interaction from model and network delays.</p>')
    pairs = [("CPU frame", "CPU full frame", "CPU single row", "Full", "One row"),
             ("Frame encode", "Full redraw", "Streaming row", "Full", "One row"),
             ("Tab to prompt", "Cold prompt", "Prewarmed prompt", "Cold", "Prewarmed")]
    yield "rendering", table("Paired Termy workloads", ["Workload", "Baseline", "Comparison", "Time saved"], [
        [title, f'{left} · {m[a]["median"]:.3f} ms', f'{right} · {m[b]["median"]:.3f} ms',
         f'{1 - m[b]["median"] / m[a]["median"]:.1%}'] for title, a, b, left, right in pairs])
    yield "all", table("All Termy timings in milliseconds", ["Workload", "Samples", "Median", "p95", "p99", "Max"], [
        [escape(name), item["n"]] + [f'{item[k]:.3f}' for k in ("median", "p95", "p99", "max")]
        for name, item in m.items()])


def render(page, data):
    check(data)
    for name, fragment in blocks(data):
        begin, end = f'<!-- generated:{name} -->', '<!-- end -->'
        rule = re.compile(f'{begin}.*?{end}', re.S)
        page, count = rule.subn(lambda _: f"{begin}\n{fragment}\n        {end}", page)
        if count != 1:
            raise ValueError(f"Missing or duplicated section {name}")
    return page


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Fail on stale charts or tables")
    args = parser.parse_args()
    path = SITE / "comparisons.html"
    original = path.read_text()
    output = render(original, json.loads((SITE / "benchmarks.json").read_text()))
    if args.check:
        if original != output:
            raise SystemExit("Stale benchmark results. Run python3 -B scripts/benchmark_page.py")
    else:
        path.write_text(output)
