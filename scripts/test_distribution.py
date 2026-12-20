"""Exercise the macOS packages exactly as shipped, outside the build tree."""
import argparse
import json
import os
from pathlib import Path
import platform
import plistlib
import subprocess
import tempfile


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def check_app(app):
    check(app.is_dir() and not app.is_symlink(), f"Expected a self-contained app at {app}")
    subprocess.run(["codesign", "--verify", "--strict", app], check=True)
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    check(info.get("CFBundlePackageType") == "APPL"
          and info.get("CFBundleIdentifier") == "com.josancamon19.termy"
          and info.get("CFBundleExecutable") == "termy"
          and not info.get("LSBackgroundOnly") and not info.get("LSUIElement"),
          f"Not a launchable Termy app: {app}")
    binary = app / "Contents/MacOS/termy"
    check(binary.is_file() and not binary.is_symlink() and os.access(binary, os.X_OK)
          and b"Mach-O" in subprocess.check_output(["file", "-b", binary]),
          f"Expected a native executable in {app}")
    return binary


def terminal_pids():
    result = subprocess.run(["pgrep", "-x", "Terminal"], capture_output=True)
    check(result.returncode in (0, 1), "Could not check for Apple Terminal")
    return set(result.stdout.splitlines())


def launch(app, work):
    """Use Launch Services with no app arguments and an isolated, short-lived shell."""
    config, trace, parent = work / "config.toml", work / "startup.log", work / "parent"
    shell = """
        test -t 0 && test -t 1 && test "$TERM_PROGRAM" = termy || exit 1
        /bin/ps -ww -p "$PPID" -o tty= -o comm= > "$1"
        echo 'Termy PTY ready'
        /bin/sleep 1
    """
    args = ["-c", shell, "sh", str(parent)]
    config.write_text('[shell]\nprewarm = false\nprogram = "/bin/sh"\nargs = ' + json.dumps(args))
    before = terminal_pids()
    subprocess.run(["/usr/bin/open", "-n", "-g", "-W", "--stderr", trace,
                    "--env", "TERMY_TRACE_STARTUP=1", "--env", f"TERMY_CONFIG={config}", app],
                   check=True, timeout=30)
    check(not terminal_pids() - before, "Opening Termy started Apple Terminal")
    log = trace.read_text()
    check("] first frame" in log and "] first output" in log, f"Missing startup frames: {log}")
    check(parent.is_file(), "The shell did not run on a Termy PTY")
    tty, program = parent.read_text().strip().split(maxsplit=1)
    check(tty == "??" and Path(program).samefile(app / "Contents/MacOS/termy"),
          f"Expected the installed GUI app to host its own shell, got {tty} {program}")
    print("Installed Termy rendered a frame and hosted its own PTY without starting Terminal.")


def contents(folder):
    return {entry.name for entry in folder.iterdir() if not entry.name.startswith(".")}


def verify(release, work, test_launch, source_install):
    name = f"Termy-{platform.machine()}"
    for extension in ("dmg", "zip"):
        subprocess.run(["shasum", "-a", "256", "-c", f"{name}.{extension}.sha256"],
                       cwd=release, check=True)
    mounted = work / "disk"
    installed = work / "Applications/Termy.app"
    subprocess.run(["hdiutil", "attach", "-quiet", "-readonly", "-nobrowse", "-noautoopen",
                    "-mountpoint", mounted, release / f"{name}.dmg"], check=True)
    try:
        check(contents(mounted) == {"Termy.app", "Applications"}, "Unexpected disk image contents")
        check(os.readlink(mounted / "Applications") == "/Applications", "Wrong install shortcut")
        check(not (mounted / "Termy.app").is_symlink(), "App cannot be a shortcut")
        subprocess.run(["ditto", mounted / "Termy.app", installed], check=True)
    finally:
        subprocess.run(["hdiutil", "detach", mounted], check=True)

    unpacked = work / "ZIP"
    subprocess.run(["ditto", "-x", "-k", release / f"{name}.zip", unpacked], check=True)
    check(contents(unpacked) == {"Termy.app"}, "ZIP must contain only Termy.app")
    shipped = check_app(installed).read_bytes()
    check(check_app(unpacked / "Termy.app").read_bytes() == shipped,
          "The disk image and ZIP contain different executables")
    if source_install:
        check(contents(source_install) == {"Termy.app"}, "Expected only Termy.app after source install")
        check(check_app(source_install / "Termy.app").read_bytes() == shipped,
              "The source install differs from the packaged app")
    if test_launch:
        launch(installed, work)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release", type=Path)
    parser.add_argument("--source-install", type=Path, help="Also verify a clean source installation")
    parser.add_argument("--launch", action="store_true", help="Open the installed app on a Metal Mac")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="Termy install ") as directory:
        verify(options.release.resolve(), Path(directory), options.launch, options.source_install)
