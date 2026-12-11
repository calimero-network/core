#!/usr/bin/env bash
#
# Tests that scripts/upgrade-path.sh forgets setup-rust-ci's cache commit
# ($RUNNER_TEMP/ci-cache-commit/commit) when it stops before this tree's build has
# finished: a run on a `hard-cutover:` pin builds nothing, and the cache it saves on
# master must not claim to be built from this checkout (the cache that left #6069's
# build linking an older calimero-app-wit).
#
#   bash scripts/tests/upgrade-path-cache-marker.test.sh

set -uo pipefail

REPO="$(cd "$(dirname "$0")/../.." && pwd -P)"
PASS=0
FAIL=0
ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT

check() { # name, condition exit status
  if [ "$2" -eq 0 ]; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL: $1"; fi
}

run() { # case dir, extra env...; runs the script on a hard-cutover pin
  local dir="$1"
  shift
  env "$@" CARGO_TARGET_DIR="$dir/target" GITHUB_STEP_SUMMARY="$dir/summary" \
    FROM="hard-cutover: a test cutover" bash "$REPO/scripts/upgrade-path.sh" >"$dir/out" 2>&1
}

# A hard-cutover pin: the run stops before building and forgets the recorded commit.
C="$ROOT/cutover"
mkdir -p "$C/temp/ci-cache-commit" "$C/target"
echo deadbeef >"$C/temp/ci-cache-commit/commit"
run "$C" RUNNER_TEMP="$C/temp"
check "a hard-cutover pin exits 0" $?
grep -q "The upgrade path is not run" "$C/summary"
check "the cutover is reported in the summary" $?
[ ! -e "$C/temp/ci-cache-commit/commit" ]
check "a run that built nothing forgets the cache commit" $?

# A build status left by an earlier run does not count as this run's build.
S="$ROOT/stale"
mkdir -p "$S/temp/ci-cache-commit" "$S/target"
echo deadbeef >"$S/temp/ci-cache-commit/commit"
echo 0 >"$S/target/upgrade-path-build.status"
run "$S" RUNNER_TEMP="$S/temp"
[ ! -e "$S/temp/ci-cache-commit/commit" ]
check "an earlier run's build status does not keep the cache commit" $?

# Outside CI (no RUNNER_TEMP) the run is unchanged.
L="$ROOT/local"
mkdir -p "$L/target"
run "$L" -u RUNNER_TEMP
check "a run without RUNNER_TEMP still exits 0" $?

echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
