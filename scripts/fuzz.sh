#!/usr/bin/env bash
# Run one fuzz target until it crashes, or for [seconds]:
#
#   scripts/fuzz.sh bundle_open 600
set -euo pipefail

CARGO_FUZZ_VERSION=0.13.2 # pinned so CI and local runs build targets the same way
# A dated nightly, not `nightly`: CI caches the instrumented build per toolchain, and a
# moving nightly would start that cache over every day.
FUZZ_TOOLCHAIN=${FUZZ_TOOLCHAIN:-nightly-2026-11-25}

target=${1:?usage: scripts/fuzz.sh <target> [seconds] [libfuzzer flags...]}
seconds=${2:-0}
cd "$(git rev-parse --show-toplevel)"

rustup toolchain list | grep -q "^$FUZZ_TOOLCHAIN" ||
    rustup toolchain install "$FUZZ_TOOLCHAIN" --profile minimal
command -v cargo-fuzz >/dev/null ||
    cargo "+$FUZZ_TOOLCHAIN" install cargo-fuzz --version "$CARGO_FUZZ_VERSION" --locked
cp Cargo.lock fuzz/Cargo.lock
# The toolchain's own host: a prebuilt cargo-fuzz (a musl build) would target its own.
host=$(rustc "+$FUZZ_TOOLCHAIN" -vV | sed -n 's/^host: //p')

mkdir -p "fuzz/corpus/$target"
seeds=()
[ -d "fuzz/seeds/$target" ] && seeds=("fuzz/seeds/$target")
cargo "+$FUZZ_TOOLCHAIN" fuzz build --target "$host" "$target"
run=(cargo "+$FUZZ_TOOLCHAIN" fuzz run --target "$host" "$target" "fuzz/corpus/$target" ${seeds[@]+"${seeds[@]}"} --
    -max_total_time="$seconds" "${@:3}")
# With FUZZ_LOG set, the run's output, which shows any failing input, goes there instead.
if [ -n "${FUZZ_LOG:-}" ]; then "${run[@]}" >"$FUZZ_LOG" 2>&1; else "${run[@]}"; fi
