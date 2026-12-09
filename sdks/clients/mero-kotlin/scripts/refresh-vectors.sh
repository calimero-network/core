#!/usr/bin/env bash
# Copies the vectors core's crates/client builds (crates/client/tests/fixtures/, in this same
# tree) into mero-core/src/test/resources/fixtures/, which ReceiptsTest and StreamTest check
# mero-kotlin against. Part of `sdk.json` `generate`; never edit the copies by hand.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"

for name in receipt-vectors stream-vectors; do
  src="$root/../../../crates/client/tests/fixtures/$name.json"
  python3 -c 'import json, sys; json.load(open(sys.argv[1]))' "$src" \
    || { echo "not JSON: $src" >&2; exit 1; }
  cp "$src" "$root/mero-core/src/test/resources/fixtures/$name.json"
  echo "mero-core/src/test/resources/fixtures/$name.json: crates/client/tests/fixtures/$name.json"
done
