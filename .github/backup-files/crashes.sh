#!/usr/bin/env bash
# Keeps the core, binary and stacks of every process that died on a signal, and counts it in
# exits.txt. crashes.sh CORES_DIR BIN_DIR CRASHES_DIR EXITS_FILE
set -euo pipefail
cores=$1 bin=$2 kept=$3 exits=$4
for core in "$cores"/core.*; do
  [ -f "$core" ] || continue
  name=${core##*!} # core.!path!to!merod-base.PID.SIGNAL
  signal=${name##*.} name=${name%.*}
  binary=$bin/${name%.*} dir=$kept/$name
  side=${name%.*} side=${side#merod-}
  echo "::error title=Bench crash::$name died on SIG$(kill -l "$signal")"
  echo "$side $name SIG$(kill -l "$signal")" >>"$exits"
  mkdir -p "$dir"
  cp "$binary" "$dir/"
  gdb -batch -ex 'p $_siginfo' -ex 'info registers' -ex 'x/6i $pc' -ex 'bt 60' -ex 'info threads' \
    -ex 'thread apply all bt 30' "$binary" "$core" >"$dir/stacks.txt" 2>&1 || echo "gdb failed on $name"
  zstd -q -T0 --rm "$core" -o "$dir/core.zst"
  grep -m16 '^#' "$dir/stacks.txt" || echo "no stack in $dir/stacks.txt"
done
