# Checking Termy performance

Run `scripts/ci.sh` on an otherwise idle Mac. It checks formatting, lints both
builds, compiles all tests, runs functional tests before timings, then verifies
the distribution ZIP. Read `target/ci/report.md` or use the statistics in
`target/ci/metrics.json`. The GitHub job summary and each CI prerelease use
the same report. A failed check stops publication.

CI shows the median change from the last green main release for matching
Metal coverage and sample counts. Supply `TERMY_BASELINE=/path/to/metrics.json`
to make the same comparison locally. Cross-machine changes are informational.
The tests enforce time budgets and compare paired workloads on the same Mac.

## What the measurements cover

- A paired snapshot test alternates full and single-row conversions on a
  379 × 78 grid. All 200 pairs must match cell for cell and the single row
  must save at least 25%. A parser-only test feeds 16,384 lines in 16 KiB
  chunks, independent of PTY transfer, glyph lookup and Metal. It alternates
  the ordinary VTE path with a plain-text path and requires at least a 10%
  improvement. Differential tests compare the cursor, replies, grid and
  scrollback after reads split inside Unicode and control sequences.
- CPU rendering compares complete draw lists for each of 200 paired updates on
  a 379 × 78 grid. A single-row edit must beat rebuilding by at least 10%.
  The Metal test also alternates the order within 200 pairs, keeping both
  workloads exposed to the same runner load. It times encoding and waits
  for GPU completion, then compares pixels from both kinds of update with
  a fresh renderer after warmup and at the end.
- The PTY test checks the final marker and the last 10,000 lines of an 8 MiB
  stream. The resize test measures both the caller and the reader through
  reflow of 10,000 and 100,000 lines from 160 to 80 columns. Every caller
  sample must finish within 16 ms. History and reported PTY size are checked.
- Hidden windows use isolated homes and pasteboards. Tests measure opening
  frames, readiness of a zsh prompt with 270 ms of startup work, individual
  key events, and numbered key acknowledgments during synchronized streaming.
  Submission ends at Metal command submission. The streaming test includes
  socket polling and requires the exact acknowledgment in a submitted frame.
  For 100 keys, the median must be under 25 ms, p95 at most 60 ms, and
  at most one echo may exceed 100 ms.
- CI detects Metal. On a VM without a device it builds every target and runs
  CPU rendering, CoreText, session, input, memory, filesystem, configuration
  and nongraphical probe checks. Such a report leaves out window, GPU and
  interactive timings. Run the same script on real hardware for those.
  Live agent subscriptions, the personal clipboard and visible windows are
  outside these automated checks.

## Comparing matched windows

To compare the same app builds twice, pass paths to two different release
binaries, both named `termy`. Keep the original binary before rebuilding. The
third path below points to the executable inside Ghostty.app. Each command
creates a new directory and rotates the starting app on every pass.

```sh
python3 -B scripts/bench_mac.py resources before/termy after/termy /Applications/Ghostty.app/Contents/MacOS/ghostty
python3 -B scripts/bench_mac.py visible before/termy after/termy /Applications/Ghostty.app/Contents/MacOS/ghostty --visible
```

Run from an idle desktop. Leave each benchmark window visible and avoid
typing. Both apps use Menlo Regular 14 at 80 × 24 with the program supplied
directly. The visible test needs Screen Recording and Accessibility access
for the launcher. It checks the launched process against the PTY parent and
sends synthetic A keys only to that PID. Each received byte changes a marker
between red and green. The driver samples a 4-point square in that window
and waits for the expected color before posting the next event. It stores
timings and a stream count. No images or keystroke logs are saved.

We tested 30 keys at rest and 30 with eight other lines changing roughly
every 2 ms per run, for 90 observations per condition in each build. Times
include macOS event dispatch, the PTY, terminal work, compositing and polling.
The endpoint is an observed WindowServer image. It does not measure physical
scanout. Separate resource runs avoid charging the capture work to either
app. Each main-process statistic is the median of three trials. Energy
comes from the change in Darwin's `rusage_info_v6.ri_energy_nj` counter
when available. It is an estimate for one process. Battery runtime also
depends on the rest of the system.

On an M1 Max with macOS 15.7.3, the following are the matched window
results. Both visible columns show median / p95 in milliseconds. Scroll
speed is in MiB/s. The CPU and energy columns cover the six phases,
excluding the separate latency and burst tests.

| Build | At rest | While streaming | Scroll | Mean CPU | Peak RSS | Process energy |
|---|---:|---:|---:|---:|---:|---:|
| Termy before (`08c35bf`) | 27.6 / 38.9 | 26.3 / 35.4 | 79.6 | 2.39% | 65.0 MiB | 153.0 mJ |
| Termy updated (`528addf`) | 28.9 / 41.7 | 27.1 / 35.8 | 97.0 | 2.17% | 65.1 MiB | 103.9 mJ |
| Ghostty 1.4.0 | 31.0 / 42.3 | 25.5 / 31.9 | 199.7 | 4.24% | 105.8 MiB | 178.3 mJ |

Termy scrolled 22% faster and used 9% less CPU in this sample. Visible
typing medians increased by 1.3 ms at rest and 0.7 ms under load. The
individual run medians overlap. The smaller cursor and repaint reply
tests slowed from 0.043 and 0.055 ms to 0.067 and 0.091 ms. Ghostty led
on scroll throughput and visible input during streaming. Its process
CPU differs substantially between this and the earlier six-terminal
test below. The launch conditions and fonts differ across those tests.

#### Repeating a comparison

The launch order is before, after, Ghostty on the first pass, after,
Ghostty, before on the second and Ghostty, before, after on the third.
For the two directories in the example above, file numbers 00, 05 and 07
belong to the original build, 01, 03 and 08 to the updated build, and 02,
04 and 06 to Ghostty. Each JSON file contains a single launch. The website
groups files under `matched.base`, `matched.current` and `matched.ghostty`
in `site/benchmarks.json`. Each group has a version, three `resources` traces
and three `visible` traces. The visible percentiles pool all 90 observations
per condition. With this sample size the reported p99 equals the maximum.

#### Isolating the terminal engine

The optional `scripts/compare_vt.c` runs the same bytes through
[libghostty-vt 1.1.0](https://lib.ghostty.org/vt/installing.html). From
the Termy checkout, set `slice` to the macOS directory in the extracted
XCFramework and build the separate comparison program.

```sh
slice=/path/to/ghostty-vt.xcframework/macos-arm64_x86_64
clang -O3 -I"$slice/Headers" scripts/compare_vt.c "$slice/libghostty-vt.a" -o /tmp/compare-vt
/tmp/compare-vt
cargo test --release --locked --all-features --lib parser_latency -- --ignored --nocapture
```

Both tests time 16,384 lines of 60 ASCII digits and CRLF in 16 KiB blocks
on an 80 × 24 grid, with 100 lines of history. Each creates a fresh terminal
outside the timed section, checks the cursor and a final cell and discards
one warmup before collecting 13 samples in milliseconds. This workload
omits the PTY, Termy’s metadata tap, text shaping, rendering and window
system. The separate C executable is an experiment. The distributed app
continues to use the Rust terminal engine.

Three alternating launches per implementation on the same M1 Max gave
the following medians in milliseconds. We reversed the launch order on
the second pass. The Rust harness also alternates its two paths internally.

| Engine path | Run 1 | Run 2 | Run 3 | Median of runs |
|---|---:|---:|---:|---:|
| Termy through VTE | 3.984 | 4.025 | 3.996 | 3.996 |
| Termy plain text | 2.097 | 2.145 | 2.108 | 2.108 |
| libghostty-vt 1.1.0 | 0.774 | 0.766 | 0.752 | 0.766 |

The C library finished this particular input faster. The test says nothing
about the cost of copying its grid into Termy, handling agent events or
matching behavior on mixed Unicode and control sequences.

### Ten independent sessions

```sh
cargo build --release --locked --features automation --bin termy
python3 -B scripts/soak.py ten-tabs.json --seconds 1800
```

The same test runs for ten seconds on each Metal-enabled CI build. It opens
ten hidden tabs with isolated offline children. Each receives a unique letter,
streams synchronized frames with code and Japanese text at approximately 10 Hz,
then confirms that letter in its final submitted frame. A missing, stalled or
crossed session fails the check. Each child must produce and each tab must
submit at least three updates per second on average. The JSON includes process samples at one-second
intervals (elapsed ms, CPU ms, RSS MiB and cumulative context switches), plus
per-tab submitted frame counts between each start and stop acknowledgment.
All hidden tabs render for these checks. Real covered windows can defer work.
These numbers include automation capture buffers and exclude the children.

To repeat the longer test on GitHub, open **Actions → Termy CI → Run workflow**
and enable the 30-minute option. The manual run includes the complete trace
in `metrics.json` and leaves the release tags alone. The default on pushes
and pull requests is ten seconds. Both durations require all ten sessions
to pass on a machine with Metal.

## Comparing terminals

The [interactive comparison](https://termy.web.app/comparisons.html) shows
six terminal processes on one M1 Max. The
[downloadable measurements](../site/benchmarks.json) include each trace,
reply statistics and local Termy timings. The page is a fixed snapshot.
The rolling release measures the current Termy build on a separate Mac.

### Record a resource trace

In each app, open a fresh local terminal around 80 × 24. Leave the window
visible, avoid other work, and let the test finish without typing or resizing.
Choose a new filename each time. Use macOS and Python 3.9 or later.

```sh
python3 scripts/profile_terminal.py run.json --compare
```

Without `--compare` the script stops after the resource trace. A warmup and
cursor check precede 96 quarter-second intervals. Every four seconds the
workload changes. Each phase ends with a verified cursor position.

| Phase | Work within four seconds |
|---|---|
| Idle | Wait with the alternate screen clear |
| Typing | Draw 48 incremental prompt edits |
| Streaming | Write 120 partial replies with Japanese text and code |
| Redraw | Replace 70 × 20 colored cells 120 times |
| Scrolling | Write 120 batches of 512 lines of 64 bytes each |
| Recovery | Stop producing output and watch the process settle |

The sampler follows the parent process chain to the terminal. Run outside
tmux and SSH. Darwin's `proc_pidinfo` supplies cumulative user and system
time, RSS, context switches and thread count. The CPU percentage is CPU time
divided by actual elapsed time after the Mach timebase conversion. One fully
occupied core reads 100%. The JSON samples start at zero and contain elapsed
ms, CPU ms, resident bytes, cumulative context switches and current threads.
The first sample supplies the baseline. RSS change is end minus start.

The main process can include other tabs and shared memory. Its counters
exclude child processes, helper processes, WindowServer and GPU work.
Low process CPU alone cannot establish energy efficiency. Neither the typing
simulation nor the status reports measure physical key-to-display latency.

### Results from the six-terminal run

Each row uses one complete trace followed by a separate reply test on
macOS 15.7.3. All six used the same active area. iTerm2 had one additional
unused row. Termy ran the production build at `bf20f59` with shell prewarming
off and a command supplied directly. Ghostty, kitty and Alacritty used
temporary copies with default settings. The macOS apps used their installed
profiles. These results include differences in fonts, process age and
scheduling. Interrupted and overlapping attempts were discarded.

| App | Mean CPU | Peak RSS (MiB) | Cursor (ms) | Repaint (ms) | Scroll (MiB/s) |
|---|---:|---:|---:|---:|---:|
| Termy 0.1.0 | 2.38% | 70.7 | 0.037 | 0.057 | 71.9 |
| Apple Terminal 2.14 | 10.59% | 92.3 | 0.165 | 0.232 | 12.3 |
| iTerm2 3.7.10 | 22.35% | 193.9 | 7.079 | 13.573 | 4.6 |
| Ghostty 1.4.0 | 1.29% | 105.7 | 0.072 | 0.102 | 125.8 |
| Alacritty 0.17.0 | 4.16% | 79.4 | 0.061 | 0.064 | 95.4 |
| kitty 0.51.1 | 0.77% | 117.8 | 0.575 | 3.661 | 63.5 |

Termy used the least peak resident memory and had the shortest median cursor
and repaint replies. Ghostty led scrolling and kitty used the least main
process CPU. Compare the earlier run below to see how much results can vary.

After replacing measurements in `site/benchmarks.json`, regenerate the page
with `python3 -B scripts/benchmark_page.py`. CI runs the same command with
`--check` to reject stale tables and charts. Metal-enabled CI also runs the
24-second profile inside a hidden Termy window. The release report summarizes
each phase and `metrics.json` includes the raw trace under `resources`.

### Earlier development comparisons

Run `python3 scripts/compare.py` in a new 80 × 24 window in each app. Leave the
keyboard alone until it finishes. The script restores terminal modes and
reports JSON. It times 350 cursor moves, 210 colored 70 × 20 repaints and
seven 3.875 MiB bursts within a 20-line scrolling region. Each request
must produce the expected cursor position. A reply confirms parser progress.
Display presentation, input latency and shell startup require other tests.

Measurements on one M1 Max running macOS 15.7.3 with the installed profiles
are below. Each cell is a median, with throughput derived from the median
burst time. Compare machines and profiles separately. Some terminals delay
status replies, which can dominate these results.

| App | Cursor reply (ms) | Repaint + reply (ms) | Scroll (MiB/s) |
|---|---:|---:|---:|
| Termy at 9c22834 | 0.047 | 0.066 | 69.2 |
| Termy with these changes | 0.045 | 0.065 | 72.4 |
| Apple Terminal 2.14 | 0.078 | 0.116 | 33.2 |
| iTerm2 3.7.10 | 34.312 | 68.238 | 4.4 |

The Termy rows take the median of three original and four updated runs.
One earlier updated run stopped at an unexpected cursor reply and produced
no timings. The other apps each supplied one matched run. A second iTerm2
run at its default 80 × 25 produced similar results. The variation between
Termy runs is larger than the small difference in scrolling throughput.

In a separate test with two already-running Termy processes, a first
attempt at fast ASCII writes dropped scrolling from 83.6 to 74.6 MiB/s.
It was discarded. Updating the cell in place gave 83.9, 88.0 and 84.4 MiB/s
against 79.9, 86.2 and 82.5 in three sets of 40 alternating pairs. The
guard test compares the cursor, grid and events with the original terminal
engine after each input byte, including wrap and wide-character boundaries.

## Local implementation checkpoints

| Workload in a release build | Initial median (ms) | Updated median (ms) |
|---|---:|---:|
| Ultrawide encode | 1.56 | 0.389 |
| Ultrawide including GPU | 2.60 | 0.907 |
| Changing a single row | 1.436 | 0.132 |
| Tab prompt with simulated shell setup | 332.4 cold | 56.8 warm |
| UI work for a 100,000-line reflow | 91.96 | 0.004 |

These are samples from development, separate from the per-build report.
The initial single-row test preceded the glyph and row caches. After the
glyph change alone it took 0.355 ms. Initial resize was one observation.
The final reflow still took 95.7 ms to settle on the reader. First-frame
and idle-key timings varied with load. p95 and p99 of short series often
equal the maximum and should be read with the sample count.

Ten paired launches alternating the original and updated binaries gave
114.2 → 109.9 ms from main to first frame, 34.9 → 36.0 ms for a new tab's
first frame (30 tabs) and 0.615 → 0.534 ms from key to submission (300 keys).
Key p95 was 2.10 → 2.33 ms. The tab result and key p95 moved in the other
direction in a previous run. The clear benefit of prewarming is time to
a usable prompt when shell setup is expensive.

### Input while output is arriving

In two separate local builds on the same Mac we ran
`streaming_key_latency` with 100 keys each. The child repaints 18 lines
and acknowledges each key with a distinct number. This test ends when
the automation socket reports the submitted frame with that number.

| Build | Median | p95 | p99 | Worst |
|---|---:|---:|---:|---:|
| Termy before (`08c35bf`) | 32.919 ms | 36.829 ms | 38.922 ms | 42.933 ms |
| Termy updated (`528addf`) | 8.203 ms | 10.661 ms | 13.213 ms | 17.050 ms |

The window is hidden and there is no wait for the compositor in this test.
The visible benchmark uses eight changing rows, synthetic key events,
and a WindowServer readback. Use the visible results to compare apps.

## Assistant workloads

Every CI run drives a deterministic child through 12 typed messages. It
checks the exact sequence of progress, table, code and clear operations.
The PTY test inspects cell attributes and verifies the original screen comes
back. The Metal run also waits for each marker in a submitted frame. A
separate two-turn check reads back PNGs and verifies that the progress,
table and code rows change and then return to their original pixels. The
child waits for an acknowledgment before advancing. No accounts, API keys
or model traffic are needed.

For the real apps, install and sign in to both clients and run this single
test. It uses their usual local setup in scratch directories. It types
`quickcheck` into each composer, verifies the typed text in the submitted
frames and counts changed pixels on the input row. It clears the text and
exits without submitting a prompt. Screenshots stay in the disposable
test directory unless `TERMY_MATRIX_PICTURES` is set.

```sh
TERMY_AGENT_TESTS=1 cargo test --release --locked --all-features --test matrix -- \
  --ignored --exact --nocapture live_composer_latency
```

Local M1 Max measurements include process and CLI startup until a ready
composer and an Idle event, then 30 edits timed through the automation socket.
The key timing includes client processing up to the submitted frame.

| Client | Ready median (3 starts) | Key median | Key p95 | Changed input pixels |
|---|---:|---:|---:|---:|
| Claude Code 2.1.353 | 394 ms | 8.8 ms | 33.6 ms | 749–751 |
| Codex CLI 0.178.0 | 817 ms | 16.3 ms | 60.3 ms | 713 |
