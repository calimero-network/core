#!/usr/bin/env bash
# scripts/pinned-release.sh: the first line that is not a comment or blank.
#
#   bash scripts/tests/pinned-release-test.sh
set -euo pipefail

SCRIPT="$(cd "$(dirname "$0")/.." && pwd)/pinned-release.sh"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

expect() { # WANT FILE-CONTENT
  printf '%b' "$2" >"$TMP/pin"
  got=$("$SCRIPT" "$TMP/pin")
  [ "$got" = "$1" ] || { echo "want '$1', got '$got'" >&2; exit 1; }
}

expect "1.0.0-rc.40" "# note\n\n1.0.0-rc.40\n"
expect "hard-cutover: 1 why" "# note\n  # more\nhard-cutover: 1 why\nhard-cutover: 2 why\n"
[ "$("$SCRIPT")" = "$("$SCRIPT" .github/upgrade-from)" ] || { echo "default file differs" >&2; exit 1; }
echo ok
