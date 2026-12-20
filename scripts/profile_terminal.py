#!/usr/bin/env python3
"""Pace identical output inside an actual terminal and sample its macOS GUI process."""
import argparse
import ctypes as c
import json
import math
import os
from pathlib import Path
import subprocess
import termios
import time
import tty

import compare

PHASES = ("Idle", "Typing", "Streaming", "Redraw", "Scrolling", "Recovery")
TICKS = 16
INTERVAL = 0.25
HOSTS = {"termy", "Terminal", "iTerm2", "alacritty", "kitty", "ghostty"}
MIB = 1024**2


def host_process():
    # Follow this PTY's parents, including login and iTermServer. Never pick
    # a process by name alone when another copy of an app may be running.
    pid = os.getppid()
    while pid > 1:
        info = subprocess.check_output(
            ["/bin/ps", "-p", str(pid), "-o", "ppid=,comm="], text=True
        ).strip()
        parent, command = info.split(None, 1)
        name = Path(command).name
        if name in HOSTS:
            return pid, name
        pid = int(parent)
    raise RuntimeError("Run directly inside a supported terminal, outside tmux or SSH")


class TaskInfo(c.Structure):
    """Darwin sys/proc_info.h, struct proc_taskinfo (PROC_PIDTASKINFO)."""
    _fields_ = [(name, c.c_uint64) for name in (
        "virtual", "resident", "user", "system", "threads_user", "threads_system"
    )] + [(name, c.c_int32) for name in (
        "policy", "faults", "pageins", "cow", "sent", "received", "mach",
        "unix", "switches", "threads", "running", "priority"
    )]


def sampler(pid):
    lib = c.CDLL("/usr/lib/libproc.dylib", use_errno=True)
    clock = (c.c_uint32 * 2)()
    if c.CDLL(None).mach_timebase_info(c.byref(clock)) != 0:
        raise RuntimeError("No Mach timebase")
    ms = clock[0] / clock[1] / 1e6
    info = TaskInfo()

    def read():
        if lib.proc_pidinfo(pid, 4, 0, c.byref(info), c.sizeof(info)) != c.sizeof(info):
            raise OSError(c.get_errno(), "Cannot read the terminal process counters")
        return (time.monotonic_ns(), (info.user + info.system) * ms, info.resident,
                info.switches & 0xffffffff, info.threads)
    return read


def summarize(trace):
    # Rows contain elapsed ms, cumulative CPU ms, resident bytes, cumulative
    # context switches and the thread count. Use actual elapsed time.
    points = trace["samples"]
    if (trace["version"] != 1 or trace["verified"] != list(PHASES)
            or len(points) != len(PHASES) * TICKS + 1 or points[0][0:2] != [0, 0]):
        raise ValueError("Incomplete or incompatible terminal profile")
    for i, sample in enumerate(points):
        if (len(sample) != 5 or not all(math.isfinite(v) and v >= 0 for v in sample)
                or min(sample[2], sample[4]) <= 0
                or abs(sample[0] - i * INTERVAL * 1000) >= INTERVAL * 1000):
            raise ValueError(f"Invalid terminal sample {i}")

    def interval(rows):
        a, b = rows[0], rows[-1]
        dt, cpu, switches = b[0] - a[0], b[1] - a[1], b[3] - a[3]
        if dt <= 0 or cpu < 0 or switches < 0:
            raise ValueError("Non-monotonic process counters")
        return dict(cpu_pct=100 * cpu / dt, cpu_ms=cpu, rss_mib=b[2] / MIB,
                    growth_mib=(b[2] - a[2]) / MIB, peak_mib=max(p[2] for p in rows) / MIB,
                    switches=switches, switches_s=switches * 1000 / dt, threads=b[4])

    phases = {name: interval(points[i * TICKS:(i + 1) * TICKS + 1])
              for i, name in enumerate(PHASES)}
    return dict(**interval(points), phases=phases,
                series=[interval([a, b]) for a, b in zip(points, points[1:])])


def batches():
    """Bytes and expected final cursor per phase, within a 70 × 20 region."""
    edit = [(f"\x1b[3;1H\x1b[2K> " + "render a table of changes "[:i % 24 + 1]).encode()
            for i in range(48)]
    stream = [
        (f"\x1b[5;1H\x1b[32mReply {i + 1:03}/120\x1b[0m"
         f"\x1b[{7 + i % 12};1H\x1b[2K│ 日本語 │ let result = {i * i}; │"
         f"\x1b[19;1H{'=' * (i % 60 + 1)}").encode()
        for i in range(120)
    ]
    paint = [
        b"".join(f"\x1b[{row};1H\x1b[3{row % 7 + 1}m".encode()
                 + bytes([65 + (i + row) % 26]) * 70 for row in range(1, 21)) + b"\x1b[0m"
        for i in range(120)
    ]
    scroll = [(f"{i:03} ".encode() + b"0123456789" * 5 + b"........\r\n") * 512
              for i in range(120)]
    return [([], (1, 1)), (edit, (3, 27)), (stream, (19, 61)),
            (paint, (20, 71)), (scroll, (20, 1)), ([], (20, 1))]


def profile():
    size = os.get_terminal_size()
    if size.columns < 72 or size.lines < 20:
        raise ValueError("Use at least 72 columns and 20 rows")
    pid, name = host_process()
    read, plan = sampler(pid), batches()
    original = termios.tcgetattr(0)
    try:
        tty.setraw(0)
        compare.send(b"\x1b[?1049h\x1b[?25l\x1b[2J\x1b[1;20r\x1b[H")
        time.sleep(1)
        compare.transact(b"\x1b[H", (1, 1))
        start, base_cpu, rss, base_switch, count = read()
        rows = [[0, 0, rss, 0, count]]
        verified = []

        def until(seconds):
            time.sleep(max(0, seconds - (time.monotonic_ns() - start) / 1e9))

        for phase, (blocks, cursor) in zip(PHASES, plan):
            for tick in range(TICKS):
                at = (len(rows) - 1) * INTERVAL
                for i in range(math.ceil(tick * len(blocks) / TICKS), math.ceil((tick + 1) * len(blocks) / TICKS)):
                    until(len(verified) * TICKS * INTERVAL + i * TICKS * INTERVAL / len(blocks))
                    compare.send(blocks[i])
                if tick == TICKS - 1:
                    # Include the final drain and status reply in this interval.
                    compare.transact(b"", cursor)
                until(at + INTERVAL)
                stamp, cpu, rss, switches, threads = read()
                rows.append([round((stamp - start) / 1e6, 3), round(cpu - base_cpu, 4),
                             rss, switches - base_switch, threads])
            if os.get_terminal_size() != size:
                raise RuntimeError("Window resized during measurement")
            verified.append(phase)
        trace = dict(version=1, host=name, grid=list(size), verified=verified, samples=rows)
        summarize(trace)
        return trace
    finally:
        try:
            compare.send(b"\x1b[0m\x1b[r\x1b[?25h\x1b[?1049l")
        finally:
            termios.tcsetattr(0, termios.TCSADRAIN, original)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="New JSON file for the trace")
    parser.add_argument("--compare", action="store_true", help="Also run the cursor-reply tests")
    args = parser.parse_args()
    if args.output.exists():
        parser.error("Choose a new output file")
    trace = profile()
    if args.compare:
        trace["comparison"] = compare.run()
        # TERM_PROGRAM may be inherited from the launcher (e.g. iTerm2
        # launching kitty). The GUI process in the parent chain is definitive.
        trace["comparison"]["terminal"] = trace["host"]
        if trace["grid"] != trace["comparison"]["grid"]:
            raise RuntimeError("Window changed between workloads")
    with args.output.open("x") as out:
        json.dump(trace, out, allow_nan=False)
        out.write("\n")
    print(f"{trace['host']}   CPU (% of one core)   Peak RSS (MiB)   Context switches")
    for name, stats in summarize(trace)["phases"].items():
        print(f"{name:12}{stats['cpu_pct']:12.2f}{stats['peak_mib']:18.1f}{stats['switches']:19}")
    print(f"Verified all six phases. Saved {args.output}")


if __name__ == "__main__":
    main()
