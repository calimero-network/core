#!/usr/bin/env bash
# The upgrade path, as ci-checks.yml's `Upgrade path` job runs it: a cluster on the
# release pinned in .github/upgrade-from, rolled onto this tree's merod as mdma rolls a
# Calimero Cloud cluster (crates/node/tests/fault/upgrade_path.py).
#
#   scripts/upgrade-path.sh                 # build this tree, fetch the release, run
#   FROM=1.0.0-rc.15 scripts/upgrade-path.sh
#   GOVERNANCE=granted scripts/upgrade-path.sh   # the nightly run: owner governance, granted deployments
#   NODES=5 scripts/upgrade-path.sh         # five nodes, rolled onto five: organizations held by some nodes only,
#                                           # every request about one sent first to a node holding no copy (relayed)
#
# Steps: read the pinned release (a `hard-cutover:` line reports the cutover and stops, and
# is an error once compat.yaml names a baseline unless the line moves the major; a pin behind
# the newest tag, or a cutover pin whose cut is published, is a warning, and an error with
# PIN_BEHIND_FATAL=true, which the workflow sets on the release-cut PR);
# fetch its merod, meroctl (and mero-sign, for a release that shipped it) and kv fixture (scripts/fetch-release.sh) and build
# its compute fixture from its tag (scripts/build-release-fixtures.sh); build this tree's
# merod and meroctl, and kv with that meroctl (signed as kv 2.0.0, the app upgrade) and the compute
# fixture (signed as 2.0.0, for deep cases seeded after the roll), in the
# background beside the release's fixtures and the test's seed; the test waits for that build
# before the roll.
# A pinned tag that does not exist yet is reported and not run; a tag whose release
# lacks an artifact fails.
#
# Work: $CARGO_TARGET_DIR (default target)/upgrade-from and /upgrade-path; results in
# target/upgrade-path.json. WORKFLOW_PORT_OFFSET moves its ports (7671-7680; 7671-7682 with NODES=5).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$ROOT"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
FROM_DIR="$TARGET/upgrade-from"
BUILD_LOG="$TARGET/upgrade-path-build.log"
BUILD_STATUS="$TARGET/upgrade-path-build.status"
rm -f "$BUILD_STATUS"
BUILD_PID=""

# setup-rust-ci records HEAD in $RUNNER_TEMP/ci-cache-commit/commit as the commit the
# cached target dir was built from, and on master this job saves that cache. That holds
# only once this tree's build has finished: a run that stops before (a `hard-cutover:` or
# untagged pin, a failed or stopped build) forgets the commit, so the next restore counts
# every file as changed instead of trusting an older tree's crates as this one's.
# shellcheck disable=SC2329 # the EXIT trap below runs it
on_exit() {
  if [ -n "$BUILD_PID" ]; then kill "$BUILD_PID" 2>/dev/null || true; fi
  if [ -n "${RUNNER_TEMP:-}" ] && [ "$(cat "$BUILD_STATUS" 2>/dev/null || echo 1)" != 0 ]; then
    rm -f "$RUNNER_TEMP/ci-cache-commit/commit"
  fi
}
trap on_exit EXIT
SUMMARY="${GITHUB_STEP_SUMMARY:-/dev/null}"

# Every case loads and describes itself for the coverage matrix (which the docs site writes
# from them when it builds); fail on one that does not before building anything.
python3 -I crates/node/tests/fault/upgrade_deep.py --matrix >/dev/null
python3 -I crates/node/tests/fault/upgrade_runner_test.py

PIN_FILE="${UPGRADE_FROM_FILE:-.github/upgrade-from}"
COMPAT_FILE="${COMPAT_FILE:-compat.yaml}"
pinned=$(grep -v '^[[:space:]]*#' "$PIN_FILE" | grep -v '^[[:space:]]*$' | head -n 1)
FROM_SET="${FROM:-}"
FROM="${FROM:-$pinned}"

# The newest published version tag, the newest final one, and whether the pin is behind the
# newest tag; a fourth line says `failed` when GitHub is unreachable.
tags=$(git ls-remote --tags --refs "https://github.com/${REPO:-calimero-network/core}.git" |
  awk -F/ '{print $3}' | python3 -I -c '
import re, sys
def key(v):
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)(?:-rc\.(\d+))?", v)
    return None if not m else (int(m[1]), int(m[2]), int(m[3]), 1 if m[4] is None else 0, int(m[4] or 0))
tags = [t.strip() for t in sys.stdin if key(t.strip())]
newest = max(tags, key=key) if tags else ""
finals = [t for t in tags if key(t)[3]]
pin = key(sys.argv[1])
print(newest)
print(max(finals, key=key) if finals else "")
print("behind" if newest and pin and key(newest) > pin else "")
print("found")' "$pinned") ||
  { echo "::warning::The newest-release lookup failed, so the check that the pin is not behind it is skipped." >&2; tags=$'\n\n\nfailed'; }
{ read -r newest; read -r final; read -r behind; read -r lookup_failed; } <<<"$tags"

# The baseline rule reads the newest final release: with a final 1.0.0 or later published, a
# baseline that is null or from an earlier major is a warning, and an error on the release-cut
# PR, as is a failed lookup.
fatal=()
[ "${PIN_BEHIND_FATAL:-}" = true ] && fatal=(--fatal)
lookup=(--newest "$final")
[ "$lookup_failed" = failed ] && lookup=()
python3 -I scripts/release/compat.py --compat "$COMPAT_FILE" baseline ${lookup[@]+"${lookup[@]}"} ${fatal[@]+"${fatal[@]}"}

case "$FROM" in
  hard-cutover:*)
    # A cutover pin is refused once compat.yaml names a baseline unless the line moves the
    # major. Once the cut that carries it is published it is due to move to a version: a
    # warning, and an error on the release-cut PR (PIN_BEHIND_FATAL=true), as a pin behind
    # the newest tag is, so every PR is not red between a cut's tag and its pin PR.
    if [ "${PIN_BEHIND_FATAL:-}" = true ]; then
      python3 -I scripts/release/compat.py --compat "$COMPAT_FILE" cutover-pin --newest "$newest" --published-fatal
    else
      python3 -I scripts/release/compat.py --compat "$COMPAT_FILE" cutover-pin --newest "$newest"
    fi
    msg="The upgrade path is not run: $PIN_FILE declares ${FROM}. Existing clusters are recreated, not rolled; the next release puts a version back."
    echo "::warning::$msg"
    echo "$msg" >>"$SUMMARY"
    exit 0
    ;;
esac

# The pin (not an explicit FROM, which runs another build on purpose) should be the newest
# published version tag: a warning, and an error on the release-cut PR (PIN_BEHIND_FATAL=true,
# set by the workflow).
if [ -z "$FROM_SET" ] && [ "$behind" = behind ]; then
  msg="$PIN_FILE pins $pinned, and $newest is tagged: set the pin to it (RELEASING.md, \"The upgrade path pin\")."
  if [ "${PIN_BEHIND_FATAL:-}" = true ]; then
    echo "::error::$msg"
    exit 1
  fi
  echo "::warning::$msg"
fi

rc=0
scripts/fetch-release.sh "$FROM" "$FROM_DIR" || rc=$?
if [ "$rc" = 3 ]; then
  msg="The upgrade path is not run: $FROM, pinned in .github/upgrade-from, is not tagged yet. It runs once the tag exists, and fails if its release then lacks an artifact."
  echo "::warning::$msg"
  echo "$msg" >>"$SUMMARY"
  exit 0
fi
[ "$rc" = 0 ] || exit "$rc"
# This tree's binaries and fixtures build in the background, from here on beside the release's
# fixtures and then the old cluster's boot and seed (which need only the fetched release); the
# test waits for them before the roll.
build_this_tree() {
  cargo build --release -p merod -p meroctl
  MEROCTL="$TARGET/release/meroctl"
  mkdir -p "$TARGET/app-components" "$TARGET/upgrade-path-fixtures"
  "$MEROCTL" app build apps/fixture-kv --out "$TARGET/app-components/kv.wasm"
  "$MEROCTL" app pack --wasm "$TARGET/app-components/kv.wasm" \
    --package com.calimero.kv-store --app-version 2.0.0 --out "$TARGET/upgrade-path-fixtures/kv-next.mpk"
  # This tree's compute fixture, for a deep case seeded after the roll (its `since` after the release).
  "$MEROCTL" app build apps/fixture-compute --out "$TARGET/app-components/compute-app.wasm" \
    --compute-out "$TARGET/app-components/compute-compute.wasm"
  "$MEROCTL" app pack --wasm "$TARGET/app-components/compute-app.wasm" \
    --compute "$TARGET/app-components/compute-compute.wasm" \
    --package com.calimero.compute-fixture --app-version 2.0.0 --out "$TARGET/upgrade-path-fixtures/compute-next.mpk"
}

# The exit trap leaves the build's exit status where the test looks for it.
( trap 'echo $? >"$BUILD_STATUS"' EXIT; build_this_tree ) >"$BUILD_LOG" 2>&1 &
BUILD_PID=$!
# A failure below ends the script: on_exit stops the build.

scripts/build-release-fixtures.sh "$FROM" "$FROM_DIR"
# The deep cases' components and packages, from the same tag and tools.
scripts/build-upgrade-deep-fixtures.sh "$FROM_DIR"

status=0
python3 -I crates/node/tests/fault/upgrade_path.py --governance "${GOVERNANCE:-open}" --nodes "${NODES:-3}" \
  --from-dir "$FROM_DIR" \
  --to-merod "$TARGET/release/merod" --to-meroctl "$TARGET/release/meroctl" \
  --kv-next "$TARGET/upgrade-path-fixtures/kv-next.mpk" \
  --compute-next "$TARGET/upgrade-path-fixtures/compute-next.mpk" \
  --build-status "$BUILD_STATUS" \
  --workdir "$TARGET/upgrade-path" --json "$TARGET/upgrade-path.json" || status=$?

wait "$BUILD_PID" || true
if [ "$(cat "$BUILD_STATUS" 2>/dev/null || echo 1)" = 0 ]; then
  echo "::group::Build of this tree"
  cat "$BUILD_LOG"
  echo "::endgroup::"
else
  echo "::error::The build of this tree failed:"
  cat "$BUILD_LOG"
  status=1
fi

# Snapshots between the two releases, which no step of the roll sends for certain, and a stop beside
# nodes on the release. Once is enough.
if [ "$(cat "$BUILD_STATUS" 2>/dev/null)" = 0 ] && [ "${NODES:-3}${GOVERNANCE:-open}" = 3open ]; then
  python3 -I crates/node/tests/fault/upgrade_snapshots.py --from-dir "$FROM_DIR" \
    --to-merod "$TARGET/release/merod" --workdir "$TARGET/upgrade-path/snapshots" || status=1
  python3 -I crates/node/tests/fault/upgrade_stops.py --from-dir "$FROM_DIR" \
    --to-merod "$TARGET/release/merod" --workdir "$TARGET/upgrade-path/stops" || status=1
fi

python3 -I - "$TARGET/upgrade-path.json" "$FROM" >>"$SUMMARY" <<'EOF' || true
import json, sys
r = json.load(open(sys.argv[1]))
print(f"### Upgrade path ({r.get('governance', 'open')}, {r.get('nodes', 3)} nodes): {sys.argv[2]} -> this tree\n")
print("Phases: " + ", ".join(f"{k} {v:.0f} s" for k, v in r.get("phases", {}).items()) + "\n")
if r.get("relays"):
    print("Relayed: " + ", ".join(f"{k} {v['relayed']}" for k, v in r["relays"].items()) + "\n")
print("Rollout: " + ", ".join(f"{k} {v:.0f} s" for k, v in r["rollout"].items()) + f"; whole run {r['seconds']:.0f} s\n")
print("| Case | Step | Result | Seconds |\n| --- | --- | --- | ---: |")
for x in r["results"]:
    err = f": {x['error'][:200]}" if x["error"] else ""
    print(f"| {x['case']} | {x['step']} | {x['status']}{err} | {x['seconds']} |")
EOF
exit "$status"
