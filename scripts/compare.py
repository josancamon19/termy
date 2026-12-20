#!/usr/bin/env python3
"""Run inside each terminal. Measure processing up to verified cursor reports."""
import json
import math
import os
import re
import select
import statistics
import sys
import termios
import time
import tty
from pathlib import Path


def report(values):
    ordered = sorted(values)
    return dict(n=len(values), median=statistics.median(values),
                p95=ordered[math.ceil(len(values) * .95) - 1],
                p99=ordered[math.ceil(len(values) * .99) - 1], worst=max(values))


def send(data):
    pending = memoryview(data)
    while pending:
        pending = pending[os.write(1, pending):]


def transact(data, expected):
    # A device status report acts as a barrier for the parser. It cannot
    # tell us when the compositor or display finished presenting an image.
    request = data + b"\x1b[6n"
    start = time.monotonic_ns()
    send(request)
    reply = b""
    while not reply.endswith(b"R"):
        if len(reply) > 32 or not select.select([0], [], [], 5)[0]:
            raise TimeoutError("No valid cursor report")
        chunk = os.read(0, 64)
        if not chunk:
            raise EOFError("Terminal closed before its cursor report")
        reply += chunk
    elapsed = time.monotonic_ns() - start
    match = re.fullmatch(rb"\x1b\[(\d+);(\d+)R", reply)
    if not match or tuple(map(int, match.groups())) != expected:
        raise ValueError(f"Unexpected cursor position, expected {expected}")
    return elapsed / 1_000_000


def run():
    size = os.get_terminal_size()
    if size.columns < 72 or size.lines < 20:
        raise ValueError("Use at least 72 columns and 20 rows")
    original = termios.tcgetattr(0)
    try:
        tty.setraw(0)
        send(b"\x1b[?1049h\x1b[2J\x1b[?25l")
        # Same active region on every host, no line wrapping.
        paint = b"".join(f"\x1b[{row};1H\x1b[3{row % 7 + 1}m".encode()
                         + b"x" * 70 for row in range(1, 21)) + b"\x1b[0m"
        bulk = (b"0123456789" * 6 + b"\r\n") * 65536
        time.sleep(.35)
        for _ in range(12):
            transact(paint, (20, 71))
        idle, redraw, scroll = [], [], []
        for trial in range(7):
            for i in range(50):
                row = i % 20 + 1
                idle.append(transact(f"\x1b[{row};11H".encode(), (row, 11)))
            for i in range(30):
                redraw.append(transact(paint.replace(b"x", bytes([65 + i % 26])), (20, 71)))
            # Fix the scrolling region so different window heights do the same work.
            scroll.append(transact(b"\x1b[1;20r\x1b[1;1H" + bulk, (20, 1)))
            send(b"\x1b[r")
            time.sleep(.1)
        return dict(terminal=os.environ.get("TERM_PROGRAM"), grid=list(size),
                    cursor_ms=report(idle), redraw_ms=report(redraw),
                    scroll_ms=report(scroll), scroll_bytes=len(bulk),
                    scroll_MiB_s=len(bulk) * 1000 / (1024**2 * statistics.median(scroll)))
    finally:
        try:
            send(b"\x1b[0m\x1b[r\x1b[?25h\x1b[?1049l")
        finally:
            termios.tcsetattr(0, termios.TCSADRAIN, original)


if __name__ == "__main__":
    try:
        result = run()
    except Exception as exc:
        result = {"error": str(exc)}
    summary = json.dumps(result, indent=2)
    if len(sys.argv) > 1:
        Path(sys.argv[1]).write_text(summary + "\n")
    else:
        print(summary)
    sys.exit(int("error" in result))
