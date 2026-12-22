#!/usr/bin/env bash
# Starts, loads and exits both benches over and over; counts how each exit went and keeps the
# stacks of any that crashed. exits.sh BIN_DIR OUT_DIR SECONDS
set -uo pipefail
bin=$1 out=$2 until=$((SECONDS + $3))
mkdir -p "$out" /tmp/cores
ulimit -c unlimited
one() {
  local side=$1 lane=$2 n=$3 code
  (cd "$RUNNER_TEMP/$side/crates/node" && exec "$bin/bench-$side" --bench --follower-load \
    --sys-read-lease-ms 50 --n 50 --beside 50 --secs 1) >"/tmp/run-$lane.log" 2>&1 &
  local pid=$!
  wait "$pid"; code=$?
  local reported=no; grep -q followerWrites "/tmp/run-$lane.log" && reported=yes
  echo "$side $code $reported" >>"$out/exits-$lane.txt"
  if [ "$code" != 0 ]; then
    tail -c 3000 "/tmp/run-$lane.log" >"$out/$side-$lane-$n.log"
    local core="/tmp/cores/core.$pid"
    if [ -f "$core" ]; then
      gdb -batch -ex 'p $_siginfo' -ex 'info threads' -ex 'info proc mappings' -ex 'x/6i $pc' -ex 'info registers' \
        -ex 'bt 40' -ex 'thread apply all bt 25' "$bin/bench-$side" "$core" >"$out/$side-$lane-$n.gdb" 2>&1
      rm -f "$core"
    fi
  fi
}
lane() {
  local n=0
  while [ $SECONDS -lt "$until" ]; do
    n=$((n + 1))
    if [ $(((n + $1) % 2)) = 0 ]; then one base "$1" "$n"; one pr "$1" "$n"; else one pr "$1" "$n"; one base "$1" "$n"; fi
  done
}
lane 1 & lane 2 & wait
cat "$out"/exits-*.txt | sort | uniq -c
