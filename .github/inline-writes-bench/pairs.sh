#!/usr/bin/env bash
# Runs both benches: a warm-up, then five pairs in alternating order. pairs.sh BIN_DIR OUT_DIR
# The `applied` suite runs ROUNDS rounds of base, pr and base again ("same"), in every order in turn.
# A bench that crashes after it wrote its report is counted in exits.txt, not lost. One that dies
# on a signal leaves its core, binary and stacks in $RUNNER_TEMP/crashes/<side>-<pair>-<suite>.
set -euo pipefail
bin=$1 out=$2
declare -A full=(
  [writes]="--n 300 --clients 1,16,64 --secs 15"
  [followers]="--follower-load --n 2000 --beside 1500 --secs 15"
  [answers]="--answers --secs 4"
  [quiet]="--trickle --secs 30"
  [many]="--trickle --many --apps 1000"
  [applied]="--served-writes --secs 15"
)
declare -A warm=(
  [writes]="--n 50 --clients 16 --secs 5"
  [followers]="--follower-load --n 100 --beside 200 --secs 3"
  [answers]="--answers --secs 1"
  [quiet]="--trickle --secs 5"
  [many]="--trickle --many --apps 50"
  [applied]="--served-writes --secs 2"
)
cores=/tmp/cores
keep_crash() { # SIDE NAME CODE BINARY
  local dir="$RUNNER_TEMP/crashes/$2" core
  echo "::error title=Bench crash::side $1, run $2 (side-pair-suite), died on SIG$(kill -l "$3")"
  mkdir -p "$dir"
  cp "$4" "$dir/"
  core=$(find "$cores" -type f -name 'core.*' | head -1)
  if [ -z "$core" ]; then echo "::error title=Bench crash::no core was written for $2"; return; fi
  gdb -batch -ex 'p $_siginfo' -ex 'info registers' -ex 'x/6i $pc' -ex 'bt 60' -ex 'info threads' \
    -ex 'thread apply all bt 30' "$4" "$core" >"$dir/stacks.txt" 2>&1 || echo "gdb failed on $2"
  zstd -q -T0 --rm "$core" -o "$dir/core.zst"
  grep -m16 '^#' "$dir/stacks.txt" || echo "no stack in $dir/stacks.txt"
}
run() { # SIDE REPORT ARGS...
  local side=$1 report=$2 code=0
  shift 2
  case "$*" in --answers*|--trickle*|--served-writes*)
    python3 -I "$(dirname "$0")/processes.py" --merod "$bin/merod-$side" --bench "$bin/bench-base" --app "$bin/kv.wasm" --out "$report" -- "$@" || code=$?
    [ "$code" = 0 ] || echo "$side $(basename "$report") exit $code" | tee -a "$out/exits.txt"
    [ "$code" -le 128 ] || keep_crash "$side" "$(basename "$report" .json)" "$code" "$bin/merod-$side"
    [ -s "$report" ]
    return ;;
  esac
  (cd "$RUNNER_TEMP/$side/crates/node" && "$bin/bench-$side" --bench --sys-read-lease-ms 50 --out "$report" "$@") || code=$?
  [ "$code" = 0 ] || echo "$side $(basename "$report") exit $code" | tee -a "$out/exits.txt"
  [ "$code" -le 128 ] || keep_crash "$side" "$(basename "$report" .json)" "$code" "$bin/bench-$side"
  [ -s "$report" ]
}
mkdir -p "$out" "$cores"
ulimit -c unlimited
touch "$out/exits.txt"
for suite in $SUITES; do
  for side in base pr; do run "$side" "$RUNNER_TEMP/warm-$side-$suite.json" ${warm[$suite]}; done
done
if [ "$SUITES" = applied ]; then
  orders=("base pr same" "pr same base" "same base pr" "same pr base" "pr base same" "base same pr")
  for i in $(seq 1 "$ROUNDS"); do
    for side in ${orders[$(((i - 1) % 6))]}; do
      echo "== round $i, $side"
      vmstat -n 1 >"$out/$side-$i-applied.vmstat" &
      watch=$!
      run "${side/same/base}" "$out/$side-$i-applied.json" ${full[applied]}
      kill "$watch"
    done
  done
  exit 0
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
