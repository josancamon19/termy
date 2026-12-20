"""Build the no-script comparisons page from the downloadable measurements."""
import argparse
from html import escape
import json
import math
from pathlib import Path
import re
from statistics import median

import soak
from bench_mac import visible_summary
from profile_terminal import PHASES, HOSTS, check_comparison, summarize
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
    soak.summarize(data["soak"])
    runs = data["terminals"]
    if len(runs) != len(HOSTS) or {t["host"] for t in runs} != HOSTS:
        raise ValueError("Expected one trace per terminal")
    for trace in runs:
        summarize(trace)
        check_comparison(trace)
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


def matched(data):
    """Pool visible edits but give each independent resource run equal weight."""
    versions = [("current", "Termy", 0), ("base", "Termy before", 6), ("ghostty", "Ghostty", 3)]
    echoes, resources, phases, responses = [], [], [], []
    for key, label, color in versions:
        version = data["matched"][key]
        host = "ghostty" if key == "ghostty" else "termy"
        if len(version["resources"]) != 3 or len(version["visible"]) != 3:
            raise ValueError("Need three matched trials per app")
        if any(t["host"] != host or t["grid"] != [80, 24]
               for t in version["visible"] + version["resources"]):
            raise ValueError("Mismatched host or grid")
        echoes.append(visible_summary(version["visible"]))
        results = []
        for trace in version["resources"]:
            check_comparison(trace)
            results.append(summarize(trace))
        app = marker(color, label)

        def mid(field):
            return median(r[field] for r in results)

        comparisons = [r["comparison"] for r in version["resources"]]
        speeds = [r["scroll_MiB_s"] for r in comparisons]
        speed = median(speeds)
        responses.append([app] + [
            f'{median(r[metric]["median"] for r in comparisons):.3f} ms'
            for metric in ("cursor_ms", "redraw_ms", "scroll_ms")
        ] + [f'{min(speeds):.1f}–{max(speeds):.1f} MiB/s'])
        resources.append([app, f"{mid('cpu_pct'):.2f}%", f"{mid('energy_mj'):.1f} mJ",
                          f"{mid('peak_mib'):.1f} MiB", f"{mid('switches'):,}", f"{speed:.1f} MiB/s"])
        phases.append([app] + [f'{median(r["phases"][p]["cpu_pct"] for r in results):.2f}%'
                               for p in PHASES])
    scale = 10 * math.ceil(max(d["p95"] for e in echoes for d in e.values()) / 10)
    html = []
    for metric, title in (("streaming_ms", "Typing during output"), ("edits_ms", "Typing at rest")):
        rows = []
        html.append(f'<div class="echo {metric}"><div class="ranges" aria-hidden="true">')
        for (key, label, color), summary in zip(versions, echoes):
            d = summary[metric]
            per_run = [median(run[metric]) for run in data["matched"][key]["visible"]]
            x, y = [100 * d[k] / scale for k in ("median", "p95")]
            html.append(f'<div class="range c{color}"><span>{label}</span>'
                        f'<svg viewBox="0 0 1000 16" preserveAspectRatio="none">'
                        f'<rect width="{y*10:.2f}" height="16" opacity=".32"/>'
                        f'<rect width="{x*10:.2f}" height="16"/></svg>'
                        f'<span>{d["median"]:.1f} <i>/</i> {d["p95"]:.1f} ms</span></div>')
            rows.append([marker(color, label)] +
                        [f'{d[k]:.1f} ms' for k in ("median", "p95", "p99", "worst")] +
                        [f'{min(per_run):.1f}–{max(per_run):.1f} ms'])
        html.append('</div><details><summary>Percentiles and variation between runs</summary>'
                    + table(title, ["Terminal", "Median", "p95", "p99", "Slowest", "Run medians"], rows)
                    + '<p>The first four values use all 90 edits. With 90 samples the 99th percentile '
                      'is the slowest edit. The last column shows the range of the three separate '
                      '30-key medians. Differences of a few milliseconds can vary across runs.</p>'
                      '</details></div>')
    html.append('<h3>Resource use and scroll speed</h3>'
                '<p>The median of three runs per build on the same M1 Max, with the same 80 × 24 grid '
                'and 14 pt Menlo. Each 24-second trace was followed by seven scroll bursts.</p>')
    html.append(table("Matched process measurements",
                      ["Terminal", "CPU", "Energy", "Peak RSS", "Switches", "Scrolling"], resources))
    html.append('<p class="caption">CPU is relative to one core. Energy is the macOS estimate for the '
                'main process in millijoules. Child processes, display power and total system energy '
                'are outside this measurement.</p>')
    html.append('<details><summary>Cursor replies, repaints and scroll range</summary>'
                + table("Matched cursor reports", ["Terminal", "Move", "Repaint", "Scroll burst",
                                                   "Scroll range"], responses)
                + '<p>Each run timed 350 cursor moves, 210 colored repaints and seven 3.875 MiB bursts. '
                  'We show the median of the three run medians and the range of scroll rates. '
                  'These timers stop when the program reads a correct cursor reply. '
                  'The typing charts above wait for the window to change.</p></details>')
    html.append('<details><summary>CPU by workload and test conditions</summary>'
                + table("Matched CPU by phase", ["Terminal", *PHASES], phases)
                + '<p>We rotated the launch order on each pass. The terminal programs ran directly, '
                  'with prewarming off and no user config. The visible test ran separately. '
                  'Each key had to reach its own PTY and change the marker before the next key. '
                  'Each streaming trial also repainted eight rows roughly every 2 ms. '
                  'WindowServer polling adds overhead and stops before physical display scanout.</p>'
                + '<p>' + ' · '.join(f'{label} {escape(data["matched"][key]["version"])}'
                                      for key, label, _ in versions) + '</p></details>')
    return "\n".join(html)


def submission(data):
    old, new = data["before_echo"], data["local"]["metrics"]["Streaming echo incl socket"]
    rows = []
    for label, key, stats in (("Termy before", "base", old), ("Termy", "current", new)):
        values = [stats[k] for k in ("median", "p95", "p99", "max")]
        if (stats["n"] != 100 or values != sorted(values)
                or not all(0 < v < math.inf for v in values)):
            raise ValueError("Expected 100 valid streaming echoes")
        version = data["matched"][key]["version"]
        rows.append([f'{label} · {escape(version)}'] + [f'{v:.3f} ms' for v in values])
    return table("Echo through frame submission",
                 ["Build", "Median", "p95", "p99", "Slowest"], rows)


def sessions(run):
    info = soak.summarize(run)
    points = run["samples"]
    elapsed = points[-1][0]
    cpu = [(p[0], 100 * (p[1] - prev[1]) / (p[0] - prev[0]))
           for prev, p in zip(points, points[1:])]
    rss = [(p[0], p[2]) for p in points]
    html = [f'<p>Ten hidden tabs submitted <strong>{info["updates"]:,} frames</strong> while '
            'streaming code and Japanese text. Each tab returned its own final response. '
            f'Over {run["seconds"]} seconds the app averaged <strong>{info["cpu"]:.2f}%</strong> '
            f'of one core and reached <strong>{info["peak"]:.1f} MiB</strong> of resident memory.</p>',
            '<div class="traces">']
    for name, unit, color, series, low in [
            ("CPU", "%", 0, cpu, 0),
            ("Resident memory", " MiB", 3, rss, math.floor(min(v for _, v in rss)) - 1)]:
        high = math.floor(max(v for _, v in series)) + 1
        path = "M" + " L".join(f'{t * 1000 / elapsed:.1f},{100 * (high-v)/(high-low):.2f}'
                               for t, v in series)
        html.append(f'<figure class="c{color}"><figcaption>{name}'
                    f'<span>{low}{unit} – {high}{unit}</span></figcaption>'
                    f'<svg viewBox="0 0 1000 100" preserveAspectRatio="none" role="img" '
                    f'aria-label="{name} from 0 to {run["seconds"]} seconds, '
                    f'minimum {min(v for _, v in series):.2f}{unit}, '
                    f'maximum {max(v for _, v in series):.2f}{unit}">'
                    f'<path d="{path}"/></svg><div>0 s<span>{run["seconds"]} s</span></div></figure>')
    html.append('</div><p class="caption">One sample per second. Each chart shows its own vertical '
                'range. These measurements include test capture buffers and exclude child processes. '
                'The hidden test renders every tab. Covered windows can skip frames in normal use.</p>')
    return "\n".join(html)


def blocks(data):
    yield "matched", matched(data)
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
    pairs = [("16,384 lines", "VTE 16384 lines", "Parser 16384 lines", "VTE", "Plain text"),
             ("Snapshot", "Full snapshot", "Single row snapshot", "Full", "One row"),
             ("CPU frame", "CPU full frame", "CPU single row", "Full", "One row"),
             ("Frame encode", "Full redraw", "Streaming row", "Full", "One row"),
             ("Tab to prompt", "Cold prompt", "Prewarmed prompt", "Cold", "Prewarmed")]
    yield "rendering", table("Paired Termy workloads", ["Workload", "Baseline", "Comparison", "Time saved"], [
        [title, f'{left} · {m[a]["median"]:.3f} ms', f'{right} · {m[b]["median"]:.3f} ms',
         f'{1 - m[b]["median"] / m[a]["median"]:.1%}'] for title, a, b, left, right in pairs])
    yield "submission", submission(data)
    yield "sessions", sessions(data["soak"])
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
