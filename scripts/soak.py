#!/usr/bin/env python3
"""Run ten independent offline PTY streams in one Termy automation build."""
import argparse
import json
import math
import os
from pathlib import Path
import select
import socket
import subprocess
import sys
import tempfile
import time
import tty

import compare
from profile_terminal import MIB, sampler

TABS = 10


def summarize(trace):
    points, seconds, frames = trace["samples"], trace["seconds"], trace["frames"]
    if (type(seconds) is not int or seconds < 1 or len(frames) != TABS
            or any(type(n) is not int or n < 3 * seconds for n in frames)
            or len(points) != seconds + 1 or points[0][:2] != [0, 0]):
        raise ValueError("Incomplete ten-tab workload")
    for i, point in enumerate(points):
        if (len(point) != 4 or not all(math.isfinite(v) and v >= 0 for v in point)
                or abs(point[0] - 1000 * i) >= 1000 or point[2] == 0
                or i and (point[0] <= points[i-1][0] or any(
                    point[k] < points[i-1][k] for k in (1, 3)))):
            raise ValueError("Incomplete or invalid process samples")
    return dict(cpu=100 * points[-1][1] / points[-1][0], peak=max(p[2] for p in points),
                growth=points[-1][2] - points[0][2], switches=points[-1][3],
                updates=sum(frames))


def stream():
    tty.setraw(0)
    compare.send(b"\033[?1049h\033[?25l\033[2J\033[HREADY")
    token = os.read(0, 1)
    n = 0
    while True:
        n += 1
        compare.send(b"\033[?2026h\033[HSession " + token +
                     f" {n:06}\033[4;1H\033[36m│ 日本語 │ let n = {n}; │\033[0m".encode() +
                     b"\033[6;1H\033[K" + b"=" * (n % 60) + b"\033[?2026l")
        if select.select([0], [], [], .1)[0]:
            if os.read(0, 1) != b"!":
                raise ValueError("Wrong stop token")
            compare.send(b"\033[H\033[KFinished " + token + f" {n:06}".encode())
            os.read(0, 1)
            return


def measure(app, path, seconds):
    def ask(cmd, **args):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(10)
            client.connect(str(path))
            client.sendall(json.dumps(dict(cmd=cmd, **args)).encode() + b"\n")
            reply = json.loads(client.makefile("rb").readline())
            if not reply["ok"]:
                raise RuntimeError(reply["output"])
            return reply["output"]

    def submitted(prefix):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            window = json.loads(ask("window"))
            row = window["submitted_row"]
            if row.startswith(prefix):
                return window["frames"], int(row.split()[2])
            time.sleep(.01)
        raise TimeoutError(f"Missing submitted frame for {prefix}")

    deadline = time.monotonic() + 15
    while not path.exists():
        if app.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError("Cannot start Termy with --features automation")
        time.sleep(.02)
    starts = []
    for i in range(TABS):
        if i:
            ask("action", name="new_tab")
        ask("wait", pattern="READY", timeout_ms=5000)
        key = chr(65 + i)
        ask("send", text=key)
        starts.append(submitted("Session " + key + " ")[0])
    read = sampler(app.pid)
    start, cpu0, rss, sw0, _ = read()
    points = [[0, 0, rss / MIB, 0]]
    for i in range(seconds):
        time.sleep(max(0, i + 1 - (time.monotonic_ns() - start) / 1e9))
        now, cpu, rss, sw, _ = read()
        points.append([round((now-start)/1e6, 3), round(cpu-cpu0, 3), rss/MIB, sw-sw0])
    counts = []
    for i in range(TABS):
        ask("select", tab=i + 1)
        ask("send", text="!")
        frames, updates = submitted("Finished " + chr(65 + i) + " ")
        if frames - starts[i] - 1 < seconds * 3 or updates < seconds * 3:
            raise ValueError(f"Session {i+1} stalled")
        counts.append(frames - starts[i] - 1)
    ask("kill")
    return dict(seconds=seconds, frames=counts, samples=points)


def run(binary, seconds):
    with tempfile.TemporaryDirectory(prefix="termy-", dir="/tmp") as tmp:
        folder = Path(tmp)
        path = folder / "test.sock"
        config = folder / "test.toml"
        args = ["-E", "-s", "-B", str(Path(__file__).resolve()), "--stream"]
        config.write_text('[window]\ncolumns=80\nrows=24\n[shell]\nprewarm=false\n'
                          'program="/usr/bin/python3"\nargs=' + json.dumps(args) + "\n")
        app = subprocess.Popen([binary, "--hidden", "--automation", path, "--pasteboard",
                                folder.name, "--", "/usr/bin/python3", *args], cwd=tmp,
                               env={**os.environ, "HOME": tmp, "TERMY_CONFIG": str(config),
                                    "TERMY_TRACE_KEYS": "1"}, stdin=subprocess.DEVNULL)
        try:
            trace = measure(app, path, seconds)
            if app.wait(timeout=10):
                raise RuntimeError("Termy exited abnormally")
            return trace
        finally:
            if app.poll() is None:
                app.terminate()
                app.wait(timeout=10)


if __name__ == "__main__":
    if sys.argv[1:] == ["--stream"]:
        stream()
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("output", type=Path)
        parser.add_argument("--seconds", type=int, default=1800)
        parser.add_argument("--binary", type=Path, default=Path("target/release/termy"))
        options = parser.parse_args()
        if options.seconds < 1 or options.output.exists():
            parser.error("Use a positive duration and a new file")
        trace = run(options.binary.resolve(), options.seconds)
        print(summarize(trace))
        with options.output.open("x") as f:
            json.dump(trace, f, allow_nan=False)
