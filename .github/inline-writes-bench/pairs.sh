#!/usr/bin/env bash
# Runs both benches: a warm-up, then five pairs in alternating order. pairs.sh BIN_DIR OUT_DIR
# A bench that crashes after it wrote its report is counted in exits.txt, not lost. One that dies
# on a signal leaves its core, binary and stacks in $RUNNER_TEMP/crashes/<side>-<pair>-<suite>.
set -euo pipefail
bin=$1 out=$2
declare -A full=(
  [writes]="--n 300 --clients 1,16,64 --secs 15"
  [followers]="--follower-load --n 2000 --beside 1500 --secs 15"
  [reads]="--read-load --secs 10"
  [metrics1]="--metrics-load --apps 1 --n 200 --secs 45"
  [metrics1000]="--metrics-load --apps 1000 --n 100 --secs 45"
  [heavy]="--heavy-load --secs 15"
)
declare -A warm=(
  [writes]="--n 50 --clients 16 --secs 5"
  [followers]="--follower-load --n 100 --beside 200 --secs 3"
  [reads]="--read-load --secs 2"
  [metrics1]="--metrics-load --apps 1 --n 10 --secs 3"
  [metrics1000]="--metrics-load --apps 1000 --n 10 --secs 3"
  [heavy]="--heavy-load --secs 1"
)
cores=/tmp/cores
keep_crash() { # SIDE NAME CODE
  local dir="$RUNNER_TEMP/crashes/$2" core
  echo "::error title=Bench crash::side $1, run $2 (side-pair-suite), died on SIG$(kill -l "$3")"
  mkdir -p "$dir"
  cp "$bin/bench-$1" "$dir/"
  core=$(find "$cores" -type f -name 'core.*' | head -1)
  if [ -z "$core" ]; then echo "::error title=Bench crash::no core was written for $2"; return; fi
  gdb -batch -ex 'p $_siginfo' -ex 'info registers' -ex 'x/6i $pc' -ex 'bt 60' -ex 'info threads' \
    -ex 'thread apply all bt 30' "$bin/bench-$1" "$core" >"$dir/stacks.txt" 2>&1 || echo "gdb failed on $2"
  zstd -q -T0 --rm "$core" -o "$dir/core.zst"
  grep -m16 '^#' "$dir/stacks.txt" || echo "no stack in $dir/stacks.txt"
}
run() { # SIDE REPORT ARGS...
  local side=$1 report=$2 code=0
  shift 2
  [ "$side" = base ] || set -- "$@" ${PR_ARGS:-}
  (cd "$RUNNER_TEMP/$side/crates/node" && "$bin/bench-$side" --bench --sys-read-lease-ms 50 --out "$report" "$@") || code=$?
  [ "$code" = 0 ] || echo "$side $(basename "$report") exit $code" | tee -a "$out/exits.txt"
  [ "$code" -le 128 ] || keep_crash "$side" "$(basename "$report" .json)" "$code"
  [ -s "$report" ]
}
mkdir -p "$out" "$cores"
ulimit -c unlimited
touch "$out/exits.txt"
for suite in $SUITES; do
  for side in base pr; do run "$side" "$RUNNER_TEMP/warm-$side-$suite.json" ${warm[$suite]}; done
done
# Both sides hold a worker equally long: as many times as the base's warm-up found for 3 ms.
if [ -s "$RUNNER_TEMP/warm-base-heavy.json" ]; then
  full[heavy]+=" --linger-times $(jq .heavy.lingerTimes "$RUNNER_TEMP/warm-base-heavy.json")"
fi
for i in 1 2 3 4 5; do
  if [ $((i % 2)) = 1 ]; then order="base pr"; else order="pr base"; fi
  for suite in $SUITES; do
    for side in $order; do
      echo "== pair $i, $side, $suite"
      vmstat -n 1 >"$out/$side-$i-$suite.vmstat" &
      watch=$!
      run "$side" "$out/$side-$i-$suite.json" ${full[$suite]}
      kill "$watch"
    done
  done
done
