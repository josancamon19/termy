#!/bin/bash
# Run the same release tests locally and on GitHub. Always report GPU coverage.
set -euo pipefail
cd "$(dirname "$0")/.."
unset TERMY_AGENT_TESTS TERMY_CLIPBOARD_TESTS TERMY_TRACE_KEYS TERMY_TRACE_STARTUP
mkdir -p target/ci
python3 -B scripts/test_report.py
python3 -B scripts/test_bench_mac.py
python3 -B scripts/test_soak.py
python3 -B scripts/test_profile_terminal.py
python3 -B scripts/test_benchmark_page.py
python3 -B scripts/benchmark_page.py --check
cargo fmt --all --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --bin termy --no-default-features -- -D warnings
metal=$(xcrun swift -e 'import Metal; print(MTLCreateSystemDefaultDevice() == nil ? "no" : "yes")')
echo "$metal" > target/ci/metal
args=(--release --locked --all-features --no-fail-fast)
tests=(--workspace)
# Avoid multiple simultaneous AppKit/Metal clients competing for a VM GPU.
skip=(--test-threads=2)
timed=(--lib --test session)
if [[ $metal == yes ]]; then
  timed+=(--test app --test render)
elif [[ $metal == no ]]; then
  if [[ ${TERMY_SOAK_SECONDS:-10} != 10 ]]; then
    echo 'Extended session test requires Metal.' >&2
    exit 1
  fi
  echo 'No Metal device. Running CPU, CoreText, PTY, memory and probe checks.'
  tests=(--lib --bins --test session --test memory --test watch --test probe --test agents)
  skip+=(--skip render::metal:: --skip platform::layer:: --skip app::tab:: --skip app::renderers::
        --skip the_command_line_saves_a_picture_of_the_screen
        --skip a_config_file_and_a_scale_change_the_picture_and_the_cell_size_programs_see
        --skip a_font_that_is_not_installed_is_said_and_the_probe_goes_on_with_another)
else
  echo "Metal detection failed" >&2
  exit 1
fi
# Build even the targets that cannot execute in a VM without a GPU.
cargo test "${args[@]}" --no-run
cargo test "${args[@]}" "${tests[@]}" -- "${skip[@]}" 2>&1 | tee target/ci/tests.log
cargo test "${args[@]}" "${timed[@]}" -- --ignored --test-threads=1 --nocapture \
  latency in_time streaming_frame 2>&1 | tee target/ci/measurements.log
if [[ $metal == yes ]]; then
  # Run the test executable before the distribution build removes automation.
  rm -f target/ci/profile.json target/ci/soak.json
  printf '[window]\ncolumns=80\nrows=24\n[shell]\nprewarm=false\n' >target/ci/profile.toml
  target/release/termy --hidden --config "$PWD/target/ci/profile.toml" -- \
    /usr/bin/python3 -B -E -s "$PWD/scripts/profile_terminal.py" "$PWD/target/ci/profile.json" --compare
  test -s target/ci/profile.json
  python3 -B scripts/soak.py target/ci/soak.json --seconds "${TERMY_SOAK_SECONDS:-10}"
fi
scripts/bundle.sh
unpacked=$(mktemp -d target/ci/unpacked.XXXXXX)
trap 'rm -rf "$unpacked"' EXIT
zip="Termy-$(uname -m).zip"
ditto -x -k "target/release/$zip" "$unpacked"
codesign --verify --strict "$unpacked/Termy.app"
(cd target/release && shasum -a 256 -c "$zip.sha256")
python3 -B scripts/report.py target/ci
