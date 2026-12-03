#!/usr/bin/env bash
# The first line of .github/upgrade-from (or of the file given) that is neither a comment
# nor blank: a release tag, or a `hard-cutover:` line when this tree is a hard cutover.
set -euo pipefail

FILE="${1:-$(dirname "$0")/../.github/upgrade-from}"
grep -v '^[[:space:]]*#' "$FILE" | grep -v '^[[:space:]]*$' | head -n 1
