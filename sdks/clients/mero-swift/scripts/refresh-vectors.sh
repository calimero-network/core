#!/usr/bin/env bash
# Copies core's stream vectors (crates/client/tests/fixtures/, in the core checkout
# this SDK sits in) into Tests/MeroKitTests/Fixtures/, which StreamTests checks
# MeroKit against (ReceiptTests reads receipt-vectors.json from crates/client in place). Part of sdk.json's
# `generate`; never edit the copies by hand.
#
#   scripts/refresh-vectors.sh          copy them
#   scripts/refresh-vectors.sh check    exit 1 if a copy differs
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/../../../crates/client/tests/fixtures"
DEST="$ROOT/Tests/MeroKitTests/Fixtures"
VECTORS=(streams/stream-vectors)

for vector in "${VECTORS[@]}"; do
  file="$SRC/$(basename "$vector").json"
  [ -f "$file" ] || { echo "refresh-vectors: no vectors at $file: run this inside calimero-network/core" >&2; exit 1; }
  python3 -c 'import json, sys; json.load(open(sys.argv[1]))' "$file" || { echo "not JSON: $file" >&2; exit 1; }
done

case "${1:-generate}" in
  generate)
    for vector in "${VECTORS[@]}"; do
      mkdir -p "$DEST/$(dirname "$vector")"
      cp "$SRC/$(basename "$vector").json" "$DEST/$vector.json"
      echo "Tests/MeroKitTests/Fixtures/$vector.json: crates/client/tests/fixtures/$(basename "$vector").json"
    done
    ;;
  check)
    for vector in "${VECTORS[@]}"; do
      cmp -s "$SRC/$(basename "$vector").json" "$DEST/$vector.json" \
        || { echo "refresh-vectors: $vector.json is stale: run scripts/refresh-vectors.sh" >&2; exit 1; }
    done
    echo "the vectors match crates/client/tests/fixtures"
    ;;
  *)
    sed -n '2,9p' "$0" >&2
    exit 2
    ;;
esac
