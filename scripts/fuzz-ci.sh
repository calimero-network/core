#!/usr/bin/env bash
# scripts/fuzz.sh for CI, whose log is public: a failing input is named only by
# its target and SHA-256, never shown or uploaded.
set -euo pipefail

target=${1:?usage: scripts/fuzz-ci.sh <target> <seconds>}
seconds=${2:?usage: scripts/fuzz-ci.sh <target> <seconds>}
cd "$(git rev-parse --show-toplevel)"

log=$(mktemp)
status=0
FUZZ_LOG=$log scripts/fuzz.sh "$target" "$seconds" || status=$?
# Lines that carry no input, each with its second (scripts/fuzz.sh): whether and why
# cargo rebuilt anything, when the fuzzer started, finished and exited.
{ grep -E '^\[ *[0-9]+ s\] +(Compiling|Finished|Running) |^\[ *[0-9]+ s\] (INFO: (Running with|Loaded|seed corpus)|#[0-9]+[[:space:]]+(INITED|DONE)|Done [0-9]+ runs)' "$log" || true
  grep -oE '^\[ *[0-9]+ s\]|(fingerprint dirty for [^ ]+ [^ ]+|stale: changed "[^"]+")' "$log" | grep -B1 -E 'dirty|stale' | grep -v '^--$' | paste -d' ' - - | head -20 || true
} | head -80
echo "fuzz-ci.sh: the run's log ends at $(tail -n1 "$log" | cut -d']' -f1)]"
[ "$status" -eq 0 ] && exit 0

shopt -s nullglob
inputs=(fuzz/artifacts/"$target"/*)
[ ${#inputs[@]} -eq 0 ] && echo "::error::fuzz target $target failed without writing an input"
for input in "${inputs[@]}"; do
    echo "::error::fuzz target $target failed on an input with SHA-256 $(sha256sum "$input" | cut -d' ' -f1)"
done
exit 1
