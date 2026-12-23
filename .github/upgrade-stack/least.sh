#!/usr/bin/env bash
# The least worker stack, in KiB, at which test $2 of binary $1 passes; then the frames just below.
set -uo pipefail
bin=$1 test=$2 low=${3:-256} high=${4:-8192}
runs() { RUST_MIN_STACK=$(($1 * 1024)) timeout 170 "$bin" --exact "$test" --test-threads 1 >"$RUNNER_TEMP/run.log" 2>&1; }
runs "$high" || { echo "fails at $high KiB"; tail -20 "$RUNNER_TEMP/run.log"; exit 1; }
while [ $((high - low)) -gt 32 ]; do
  mid=$(((high + low) / 2))
  if runs "$mid"; then high=$mid; how=passes; else low=$mid; how="fails: $(grep -m1 -oE 'overflowed its stack|panicked at.*' "$RUNNER_TEMP/run.log")"; fi
  echo "$mid KiB $how"
done
echo "LEAST $test $high KiB"
RUST_MIN_STACK=$((low * 1024)) timeout 300 gdb -q -batch -x .github/upgrade-stack/frames.py --args "$bin" --exact "$test" --test-threads 1 2>&1 | sed -n '/unwinding\|FRAMES/,$p'
