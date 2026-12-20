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

- CPU rendering compares complete draw lists for each of 200 paired updates on
  a 379 × 78 grid. A single-row edit must beat rebuilding by at least 10%.
  Metal runs also read back pixels, time encoding and wait for GPU completion.
- The PTY test checks the final marker and the last 10,000 lines of an 8 MiB
  stream. The resize test measures both the caller and the reader through
  reflow of 10,000 and 100,000 lines from 160 to 80 columns. Every caller
  sample must finish within 16 ms. History and reported PTY size are checked.
- Hidden windows use isolated homes and pasteboards. Tests measure opening
  frames, readiness of a zsh prompt with 270 ms of startup work, individual
  key events, and numbered key acknowledgments during synchronized streaming.
  Submission ends at Metal command submission. The streaming test includes
  socket polling and requires the exact acknowledgment in a submitted frame.
- CI detects Metal. On a VM without a device it builds every target and runs
  CPU rendering, CoreText, session, input, memory, filesystem, configuration
  and nongraphical probe checks. Such a report leaves out window, GPU and
  interactive timings. Run the same script on real hardware for those.
  Live agent subscriptions, the personal clipboard and visible windows are
  outside these automated checks.

## Comparing terminals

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
| Claude Code 2.1.353 | 396 ms | 8.6 ms | 25.3 ms | 734–751 |
| Codex CLI 0.178.0 | 830 ms | 11.0 ms | 66.1 ms | 713 |
