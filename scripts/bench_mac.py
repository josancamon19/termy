#!/usr/bin/env python3
"""Rotate isolated macOS terminal launches, optionally observing key echoes in one window."""
import argparse
import ctypes as c
import json
import math
import os
from pathlib import Path
import plistlib
import select
import subprocess
import sys
import tempfile
import termios
import time
import tty

import compare
import profile_terminal as profile

EDITS = 30
HERE = Path(__file__).resolve().parent


def order(names, rounds):
    return [names[(i + j) % len(names)] for i in range(rounds) for j in range(len(names))]


def matches(rgb, number):
    r, g, b = rgb
    high, low = (g, r) if number % 2 else (r, g)
    return high > 170 and max(low, b) < 110


def visible_summary(runs):
    keys = ("edits_ms", "streaming_ms")
    for run in runs:
        if (run["grid"] != [80, 24] or run["host"] != runs[0]["host"]
                or run["host"] not in ("termy", "ghostty") or run["ticks"] <= 0
                or any(len(run[k]) != EDITS or not all(0 < v < math.inf for v in run[k])
                       for k in keys)):
            raise ValueError("Incomplete window or input trace")
    return {k: compare.report([v for run in runs for v in run[k]]) for k in keys}


def marker(n):
    color = "20;240;20" if n % 2 else "240;20;20"
    return (f"\033[48;2;{color}m" + "".join(f"\033[{y};22H" + " " * 38
                                           for y in range(8, 17)) + "\033[0m").encode()


def echo(folder):
    """A local interactive PTY. A new color follows exactly one received key."""
    host, name = profile.host_process()
    grid = list(os.get_terminal_size())
    if grid != [80, 24]:
        raise ValueError(f"Expected 80 × 24, found {grid}")
    original = termios.tcgetattr(0)
    try:
        tty.setraw(0)
        compare.send(b"\033[?1049h\033[?25l\033[2J" + marker(0))
        (folder / "ready").write_text(json.dumps([host, name, grid]))
        end = time.monotonic() + 40
        n = tick = 0
        while time.monotonic() < end:
            if n == 2 * EDITS:
                (folder / "ticks").write_text(str(tick))
                while not (folder / "done").exists() and time.monotonic() < end:
                    time.sleep(.01)
                return
            if n >= EDITS:
                tick += 1
                compare.send(b"\033[?2026h" + b"".join(
                    f"\033[{y};1H\033[36m{tick:08}  ".encode() + b"x" * 60
                    for y in (2, 3, 4, 5, 18, 19, 20, 21)) + b"\033[0m\033[?2026l")
            if select.select([0], [], [], .002 if n >= EDITS else .1)[0]:
                if os.read(0, 1) != b"a":
                    raise ValueError("Unexpected input during the trial")
                n += 1
                compare.send(marker(n) + f"\033[6;1HEdit {n:02}".encode())
        raise TimeoutError("No benchmark driver")
    finally:
        compare.send(b"\033[?25h\033[?1049l")
        termios.tcsetattr(0, termios.TCSADRAIN, original)


class Rect(c.Structure):
    _fields_ = [(key, c.c_double) for key in ("x", "y", "width", "height")]


class Window:
    """Read a 4-point square from the test process's only normal window."""
    def __init__(self, pid):
        self.pid = pid
        cg = c.CDLL("/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")
        cf = c.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
        if not cg.CGPreflightScreenCaptureAccess() or not cg.CGPreflightPostEventAccess():
            raise PermissionError("The visible test needs Screen Recording and Accessibility access")

        def bind(lib, name, result, *args):
            fn = getattr(lib, name)
            fn.restype, fn.argtypes = result, args
            return fn

        ptr, uint, size = c.c_void_p, c.c_uint32, c.c_size_t
        self.release = bind(cf, "CFRelease", None, ptr)
        self.data = bind(cf, "CFDataGetBytePtr", c.POINTER(c.c_ubyte), ptr)
        length = bind(cf, "CFDataGetLength", size, ptr)
        info = bind(cg, "CGWindowListCopyWindowInfo", ptr, uint, uint)(1, 0)
        raw = bind(cf, "CFPropertyListCreateData", ptr, ptr, ptr, size, size, ptr)(
            None, info, 200, 0, None)
        self.release(info)
        if not raw:
            raise RuntimeError("Cannot enumerate benchmark windows")
        windows = plistlib.loads(c.string_at(self.data(raw), length(raw)))
        self.release(raw)
        window, = [w for w in windows if w["kCGWindowOwnerPID"] == pid
                   and w["kCGWindowLayer"] == 0 and w["kCGWindowBounds"]["Width"] > 480
                   and w["kCGWindowBounds"]["Height"] > 260 and w["kCGWindowAlpha"] > 0]
        self.number = window["kCGWindowNumber"]
        bounds = window["kCGWindowBounds"]
        self.center = Rect(bounds["X"] + bounds["Width"] / 2 - 2,
                           bounds["Y"] + bounds["Height"] / 2 - 2, 4, 4)
        self.image = bind(cg, "CGWindowListCreateImage", ptr, Rect, uint, uint, uint)
        self.provider = bind(cg, "CGImageGetDataProvider", ptr, ptr)
        self.copy = bind(cg, "CGDataProviderCopyData", ptr, ptr)
        self.bits = bind(cg, "CGImageGetBitsPerPixel", size, ptr)
        self.key = bind(cg, "CGEventCreateKeyboardEvent", ptr, ptr, c.c_uint16, c.c_bool)
        self.post = bind(cg, "CGEventPostToPid", None, c.c_int, ptr)
        self.flags = bind(cg, "CGEventSetFlags", None, ptr, c.c_uint64)

    def type_a(self):
        for down in (True, False):
            event = self.key(None, 0, down)
            if not event:
                raise RuntimeError("Could not create key event")
            self.flags(event, 0)
            self.post(self.pid, event)
            self.release(event)

    def rgb(self):
        image = self.image(self.center, 8, self.number, 1)
        if not image:
            raise RuntimeError("Benchmark window unavailable")
        try:
            if self.bits(image) != 32:
                raise RuntimeError("Expected BGRA window pixels")
            pixels = self.copy(self.provider(image))
            if not pixels:
                raise RuntimeError("Window data unavailable")
            try:
                b, g, r = self.data(pixels)[:3]
                return r, g, b
            finally:
                self.release(pixels)
        finally:
            self.release(image)


def observe(app, folder, host):
    deadline = time.monotonic() + 10
    ready = folder / "ready"
    while not ready.is_file() or not ready.stat().st_size:
        if app.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError("Benchmark child did not start")
        time.sleep(.02)
    pid, name, grid = json.loads(ready.read_text())
    if (pid, name) != (app.pid, host):
        raise RuntimeError("Refusing to target a different terminal process")
    time.sleep(.4)
    window = Window(pid)
    values = []
    for n in range(2 * EDITS + 1):
        if app.poll() is not None:
            raise RuntimeError("Benchmark terminal exited")
        start = time.monotonic_ns()
        if n:
            window.type_a()
        while not matches(window.rgb(), n):
            if time.monotonic_ns() - start > 2e9:
                raise TimeoutError(f"No visible marker for edit {n}")
            time.sleep(.001)
        if n:
            values.append((time.monotonic_ns() - start) / 1e6)
        # Avoid phase-locking the keystrokes to the display refresh.
        time.sleep(.035 + (n * 13 % 17) / 1000)
    ticks = int((folder / "ticks").read_text())
    (folder / "done").touch()
    return dict(host=host, grid=grid, edits_ms=values[:EDITS], streaming_ms=values[EDITS:], ticks=ticks)


def trial(path, visible):
    host = path.name
    if host not in ("termy", "ghostty"):
        raise ValueError("Supply the executable named termy or ghostty")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        if host == "termy":
            config = root / "bench.toml"
            config.write_text('[window]\ncolumns=80\nrows=24\n[shell]\nprewarm=false\n'
                              '[font]\nfamily="Menlo"\nstyle="Regular"\nsize=14.0\n')
            args = [path, "--config", config, "--"]
        else:
            args = [path, "--config-default-files=false", "--font-family=Menlo", "--font-size=14",
                    "--window-width=80", "--window-height=24", "--shell-integration=none",
                    "--quit-after-last-window-closed=true", "--window-save-state=never", "--auto-update=off", "-e"]
        output = root / "trace.json"
        task = ([HERE / "bench_mac.py", "--echo", root] if visible else
                [HERE / "profile_terminal.py", output, "--compare"])
        app = subprocess.Popen([*args, "/usr/bin/python3", "-B", "-E", "-s", *task])
        try:
            if visible:
                trace = observe(app, root, host)
            else:
                deadline = time.monotonic() + 48
                while not output.exists() or not output.stat().st_size:
                    if app.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("No completed benchmark trace")
                    time.sleep(.1)
            # Some Ghostty builds keep the app open after its last child exits.
            try:
                if app.wait(timeout=2):
                    raise RuntimeError("The benchmark process failed")
            except subprocess.TimeoutExpired:
                if host != "ghostty":
                    raise
            if not visible:
                trace = json.loads(output.read_text())
                profile.summarize(trace)
                if trace["host"] != host or trace["grid"] != [80, 24]:
                    raise ValueError("Unexpected terminal or grid")
            return trace
        finally:
            if app.poll() is None:
                app.terminate()
                try:
                    app.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    app.kill()
                    app.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("binaries", nargs="+", type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--visible", action="store_true", help="Type into the isolated test processes and verify WindowServer marker changes")
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("Choose a positive number of rounds")
    args.folder.mkdir(exist_ok=False)
    for i, path in enumerate(order(args.binaries, args.rounds)):
        result = trial(path.resolve(), args.visible)
        out = args.folder / f"{i:02}-{path.name}.json"
        with out.open("x") as f:
            json.dump(result, f, allow_nan=False)
        print(out, visible_summary([result]) if args.visible else
              (profile.summarize(result)["cpu_pct"], result["comparison"]["scroll_MiB_s"]), flush=True)


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--echo":
        echo(Path(sys.argv[2]))
    else:
        main()
