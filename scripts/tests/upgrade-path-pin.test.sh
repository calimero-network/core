#!/usr/bin/env bash
#
# Tests the pin rules of scripts/upgrade-path.sh: a pin behind the newest published tag
# warns, and is an error on a release cut (PIN_BEHIND_FATAL=true). A `hard-cutover:` pin is
# an error once compat.yaml names a baseline unless the line moves the major. Once the cut that
# carries the cutover is published, the pin warns, and is an error on a release cut. GitHub is a local bare repository (url.insteadOf).
#
#   bash scripts/tests/upgrade-path-pin.test.sh

set -uo pipefail

REPO="$(cd "$(dirname "$0")/../.." && pwd -P)"
PASS=0
FAIL=0
ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT

check() { # name, condition exit status
  if [ "$2" -eq 0 ]; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL: $1"; fi
}

# A remote tagged 1.0.0-rc.1 and 1.0.0-rc.2.
GH="$ROOT/gh/calimero-network/core.git"
git init -q --bare "$GH"
git init -q "$ROOT/src"
git -C "$ROOT/src" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -q --allow-empty -m x
for t in 1.0.0-rc.1 1.0.0-rc.2; do git -C "$ROOT/src" -c tag.gpgsign=false tag "$t"; done
git -C "$ROOT/src" push -q "$GH" --tags

compat() { # file, baseline, version, breaks (YAML list items, may be empty)
  cat >"$1" <<YAML
schema: 1
version: "$3"
baseline: $2
support_window_days: 90
upgrade_from: []
downgrade_to: null
breaks: [$4]
YAML
}
compat "$ROOT/before.yaml" null 1.0.0 ""
compat "$ROOT/minor.yaml" '"1.0.0"' 1.1.0 ""
compat "$ROOT/published.yaml" null 1.0.0 '{since: "1.0.0-rc.2", kind: hard-cutover, ref: "", why: "x"}'
compat "$ROOT/unpublished.yaml" null 1.0.0 '{since: "1.0.0-rc.3", kind: hard-cutover, ref: "", why: "x"}'
compat "$ROOT/major.yaml" '"1.0.0"' 2.0.0 '{since: "1.1.0-rc.1", kind: hard-cutover, ref: "", why: "x"}'

run() { # pin line, compat file, extra env...; the script's output lands in $ROOT/out
  local pin="$1" compat_file="$2"
  shift 2
  echo "$pin" >"$ROOT/pin"
  env -u FROM GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0="url.$ROOT/gh/.insteadOf" GIT_CONFIG_VALUE_0="https://github.com/" \
    UPGRADE_FROM_FILE="$ROOT/pin" COMPAT_FILE="$compat_file" CARGO_TARGET_DIR="$ROOT/target" \
    GITHUB_STEP_SUMMARY="$ROOT/summary" "$@" bash "$REPO/scripts/upgrade-path.sh" >"$ROOT/out" 2>&1
}

# rc.0 is behind rc.2 and untagged: an ordinary PR goes on to a fetch that finds no tag.
run "1.0.0-rc.0" "$ROOT/before.yaml"
rc=$?
[ "$rc" -eq 0 ] && grep -q "::warning::.*1.0.0-rc.2 is tagged" "$ROOT/out" && ! grep -q "::error" "$ROOT/out" &&
  grep -q "not tagged yet" "$ROOT/summary"
check "a pin behind the newest tag warns and goes on, on an ordinary PR" $?

run "1.0.0-rc.0" "$ROOT/before.yaml" PIN_BEHIND_FATAL=true
rc=$?
[ "$rc" -eq 1 ] && grep -q "::error::.*1.0.0-rc.2 is tagged" "$ROOT/out" && ! grep -q "fetch-release" "$ROOT/out"
check "a pin behind the newest tag fails on the release-cut PR" $?

# The pin is the newest tag: the run reaches the download, which the stub curl refuses.
mkdir "$ROOT/bin"
printf '#!/bin/sh\nexit 22\n' >"$ROOT/bin/curl"
chmod +x "$ROOT/bin/curl"
run "1.0.0-rc.2" "$ROOT/before.yaml" PIN_BEHIND_FATAL=true PATH="$ROOT/bin:$PATH"
grep -q "could not be downloaded" "$ROOT/out" && ! grep -q "is tagged" "$ROOT/out"
check "a current pin passes the pin rule on the release-cut PR" $?

# A behind pin only warns, so an upgrade that then fails to run still fails the job.
run "1.0.0-rc.1" "$ROOT/before.yaml" PATH="$ROOT/bin:$PATH"
rc=$?
[ "$rc" -eq 1 ] && grep -q "::warning::.*1.0.0-rc.2 is tagged" "$ROOT/out" && grep -q "could not be downloaded" "$ROOT/out"
check "a behind pin on an ordinary PR still fails when the upgrade run fails" $?

# A pin ahead of every tag is not behind: it goes on to the fetch, which finds no such tag.
run "1.0.0-rc.9" "$ROOT/before.yaml" PIN_BEHIND_FATAL=true
rc=$?
[ "$rc" -eq 0 ] && ! grep -q "is tagged" "$ROOT/out" && grep -q "not tagged yet" "$ROOT/summary"
check "a pin that is not behind is not an error" $?

run "1.0.0-rc.1" "$ROOT/before.yaml" GIT_CONFIG_KEY_0="url.$ROOT/nowhere/.insteadOf"
grep -q "::warning::.*newest-release lookup failed" "$ROOT/out" && ! grep -q "is tagged" "$ROOT/out"
check "an unreachable remote skips the behind-pin check with a warning" $?

run "1.0.0-rc.1" "$ROOT/before.yaml" FROM=1.0.0-rc.9
rc=$?
[ "$rc" -eq 0 ] && ! grep -q "is tagged" "$ROOT/out"
check "an explicit FROM is not held to the pin rule" $?

run "hard-cutover: 1 x" "$ROOT/before.yaml"
check "a cutover pin passes before a baseline" $?

run "hard-cutover: 1 x" "$ROOT/minor.yaml"
rc=$?
[ "$rc" -eq 1 ] && grep -q "hard-cutover pin is refused" "$ROOT/out"
check "a cutover pin fails after a baseline on a minor" $?

run "hard-cutover: 1 x" "$ROOT/unpublished.yaml"
check "a cutover pin passes while the cut carrying it is unpublished" $?

run "hard-cutover: 1 x" "$ROOT/published.yaml"
rc=$?
[ "$rc" -eq 0 ] && grep -q "::warning.*carries the cutover since 1.0.0-rc.2" "$ROOT/out" && ! grep -q "::error" "$ROOT/out"
check "a cutover pin warns on an ordinary PR once the cut carrying it is published" $?

run "hard-cutover: 1 x" "$ROOT/published.yaml" PIN_BEHIND_FATAL=true
rc=$?
[ "$rc" -eq 1 ] && grep -q "::error.*carries the cutover since 1.0.0-rc.2" "$ROOT/out"
check "a cutover pin fails on the release-cut PR once the cut carrying it is published" $?

run "hard-cutover: 1 x" "$ROOT/minor.yaml" PIN_BEHIND_FATAL=true
rc=$?
[ "$rc" -eq 1 ] && grep -q "hard-cutover pin is refused" "$ROOT/out"
check "a cutover pin after a baseline on a minor fails on the release-cut PR too" $?

run "hard-cutover: 1 x" "$ROOT/major.yaml"
check "a cutover pin passes on a line that moves the major" $?

# A remote whose newest tag is 1.0.0 (the stub curl refuses the download, so a run that passes
# the baseline rule ends there).
GH2="$ROOT/gh2/calimero-network/core.git"
git init -q --bare "$GH2"
git -C "$ROOT/src" -c tag.gpgsign=false tag 1.0.0
git -C "$ROOT/src" push -q "$GH2" --tags
promoted() { run "$1" "$2" GIT_CONFIG_KEY_0="url.$ROOT/gh2/.insteadOf" PATH="$ROOT/bin:$PATH"; }

promoted "1.0.0" "$ROOT/before.yaml"
rc=$?
[ "$rc" -eq 1 ] && grep -q "compat.yaml has no baseline" "$ROOT/out" && ! grep -q "fetch-release" "$ROOT/out"
check "a published 1.0.0 with no baseline fails every PR" $?

promoted "1.0.0" "$ROOT/minor.yaml"
grep -q "could not be downloaded" "$ROOT/out" && ! grep -q "has no baseline" "$ROOT/out"
check "a published 1.0.0 with a baseline passes the baseline rule" $?

echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
