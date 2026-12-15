#!/usr/bin/env bash
#
# Tests scripts/is-release-cut.sh, which e2e.yml and ci-checks.yml share to tell a release-cut
# change from any other, and that ci-checks.yml reads the subject of a queue entry too.
#
#   bash scripts/tests/is-release-cut.test.sh

set -uo pipefail

REPO_DIR="$(cd "$(dirname "$0")/../.." && pwd -P)"
PASS=0
FAIL=0
ROOT=$(mktemp -d)
cd "$REPO_DIR" || exit 1
trap 'rm -rf "$ROOT"' EXIT

check() { # name, condition exit status
  if [ "$2" -eq 0 ]; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL: $1"; fi
}

expect() { # name, wanted verdict, verdict
  if [ "$2" = "$3" ]; then PASS=$((PASS + 1)); else FAIL=$((FAIL + 1)); echo "FAIL: $1"; fi
}

# A `gh` that finds a release (exit 0) or not (exit 1).
mkdir "$ROOT/found" "$ROOT/missing"
printf '#!/bin/sh\nexit 0\n' >"$ROOT/found/gh"
printf '#!/bin/sh\nexit 1\n' >"$ROOT/missing/gh"
chmod +x "$ROOT/found/gh" "$ROOT/missing/gh"

verdict() { # subject, files (one per line), dir with the stub gh
  printf '%s\n' "$2" | PATH="$3:$PATH" SUBJECT="$1" REPO=x/y bash "$REPO_DIR/scripts/is-release-cut.sh"
}

expect "a pull request titled as a cut is a cut" true "$(verdict "chore(release): cut 1.0.0 (#9)" "README.md" "$ROOT/found")"

expect "a queue entry's commit message that opens as a cut is a cut" true "$(verdict "$(printf 'chore(release): cut 1.0.0 (#9)\n\nbody')" "README.md" "$ROOT/found")"

expect "an ordinary change is not a cut" false "$(verdict "fix: x" "README.md" "$ROOT/missing")"

expect "Cargo.toml changed and its version has no release is a cut" true "$(verdict "fix: x" "Cargo.toml" "$ROOT/missing")"

expect "Cargo.toml changed but its version is released is not a cut" false "$(verdict "fix: x" "Cargo.toml" "$ROOT/found")"

# shellcheck disable=SC2016 # the workflow expression is literal text
# ci-checks.yml hands the script a pull request's title and a queue entry's message.
grep -qF 'SUBJECT: ${{ github.event.pull_request.title || github.event.merge_group.head_commit.message }}' \
  "$REPO_DIR/.github/workflows/ci-checks.yml"
check "ci-checks.yml reads the cut subject of a pull request and of a queue entry" $?

# A crashing script must read as a cut for the pin rules (the stricter reading) in both workflows,
# and in ci-checks.yml never as a cut that may move the baseline; the fallbacks are workflow text.
grep -qF 'scripts/is-release-cut.sh || echo true' "$REPO_DIR/.github/workflows/e2e.yml"
check "e2e.yml counts a crash of the cut detection as a cut" $?

grep -qF "printf 'release_cut=true\\nbaseline_cut=false\\n'" "$REPO_DIR/.github/workflows/ci-checks.yml"
check "ci-checks.yml counts a crash of the cut detection as a cut for the pin, not for the baseline" $?

# shellcheck disable=SC2016 # the workflow expression is literal text
grep -qF "RELEASE_CUT: \${{ needs.scope.outputs.baseline_cut == 'true'" "$REPO_DIR/.github/workflows/ci-checks.yml"
check "the compatibility check takes the baseline verdict, not the crash fallback" $?

echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
