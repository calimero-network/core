#!/usr/bin/env bash
# Run one fuzz target until it crashes, or for [seconds]:
#
#   scripts/fuzz.sh bundle_open 600
set -euo pipefail

CARGO_FUZZ_VERSION=0.13.2 # pinned so CI and local runs build targets the same way

target=${1:?usage: scripts/fuzz.sh <target> [seconds] [libfuzzer flags...]}
seconds=${2:-0}
cd "$(git rev-parse --show-toplevel)"

rustup toolchain list | grep -q '^nightly' || rustup toolchain install nightly --profile minimal
command -v cargo-fuzz >/dev/null || cargo +nightly install cargo-fuzz --version "$CARGO_FUZZ_VERSION" --locked
cp Cargo.lock fuzz/Cargo.lock

mkdir -p "fuzz/corpus/$target"
seeds=()
[ -d "fuzz/seeds/$target" ] && seeds=("fuzz/seeds/$target")
# Each target is its own feature (fuzz/Cargo.toml), so it compiles only its own dependencies.
# cargo-fuzz's own default is one codegen unit per crate (better inlining, a faster
# fuzzer), which compiles calimero-node on one core for most of an hour and needs more
# memory than a 16 GB machine has. 16 builds system_apply in about 27 minutes on four
# cores at ~10.5 GB; FUZZ_CODEGEN_UNITS=1 restores cargo-fuzz's default. Build and run
# must agree, or the run rebuilds everything.
build=("$target" --features "$target" --codegen-units "${FUZZ_CODEGEN_UNITS:-16}")
SECONDS=0
cargo +nightly fuzz build "${build[@]}"
echo "fuzz.sh: built $target in ${SECONDS}s"
SECONDS=0
run=(cargo +nightly fuzz run "${build[@]}" "fuzz/corpus/$target" ${seeds[@]+"${seeds[@]}"} --
    -max_total_time="$seconds" "${@:3}")
# With FUZZ_LOG set, the run's output, which shows any failing input, goes there instead.
status=0
if [ -n "${FUZZ_LOG:-}" ]; then "${run[@]}" >"$FUZZ_LOG" 2>&1 || status=$?; else "${run[@]}" || status=$?; fi
echo "fuzz.sh: ran $target for ${SECONDS}s"
exit "$status"
