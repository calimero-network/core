#!/usr/bin/env bash
# Runs both benches: a warm-up, then five pairs in alternating order. pairs.sh BIN_DIR OUT_DIR
# A bench that crashes after it wrote its report is counted in exits.txt, not lost.
set -euo pipefail
bin=$1 out=$2
declare -A full=(
  [writes]="--n 300 --clients 1,16,64 --secs 15"
  [followers]="--follower-load --n 2000 --beside 1500 --secs 15"
  [answers]="--answers --secs 4"
  [quiet]="--trickle --secs 30"
)
declare -A warm=(
  [writes]="--n 50 --clients 16 --secs 5"
  [followers]="--follower-load --n 100 --beside 200 --secs 3"
  [answers]="--answers --secs 1"
  [quiet]="--trickle --secs 5"
)
run() { # SIDE REPORT ARGS...
  local side=$1 report=$2 code=0
  shift 2
  case "$*" in --answers*|--trickle*)
    python3 -I "$(dirname "$0")/processes.py" --merod "$bin/merod-$side" --bench "$bin/bench-base" --app "$bin/kv.wasm" --out "$report" -- "$@" || code=$?
    [ "$code" = 0 ] || echo "$side $(basename "$report") exit $code" | tee -a "$out/exits.txt"
    [ -s "$report" ]
    return ;;
  esac
  (cd "$RUNNER_TEMP/$side/crates/node" && "$bin/bench-$side" --bench --sys-read-lease-ms 50 --out "$report" "$@") || code=$?
  [ "$code" = 0 ] || echo "$side $(basename "$report") exit $code" | tee -a "$out/exits.txt"
  [ -s "$report" ]
}
mkdir -p "$out"
touch "$out/exits.txt"
for suite in $SUITES; do
  for side in base pr; do run "$side" "$RUNNER_TEMP/warm-$side-$suite.json" ${warm[$suite]}; done
done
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
