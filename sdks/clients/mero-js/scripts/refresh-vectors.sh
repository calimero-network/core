#!/usr/bin/env bash
# Copies the vectors core's crates/client builds (crates/client/tests/fixtures/, in this same
# tree) into src/client/fixtures/, which receipts.test.ts and view-stream.test.ts check
# mero-js against. Part of `pnpm generate`; never edit the copies by hand.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"

for name in receipt-vectors stream-vectors; do
  src="$root/../../../crates/client/tests/fixtures/$name.json"
  node -e 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"))' "$src" \
    || { echo "not JSON: $src" >&2; exit 1; }
  cp "$src" "$root/src/client/fixtures/$name.json"
  echo "src/client/fixtures/$name.json: crates/client/tests/fixtures/$name.json"
done
