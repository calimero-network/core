#!/usr/bin/env bash
# Usage: fetch-release.sh TAG OUT. Fetches TAG's merod, meroctl, mero-sign and kv fixture for this host, checked against SHA256SUMS.
# Exit 0 fetched, 3 no such tag, 1 anything else (a missing artifact never passes); REPO overrides calimero-network/core.
set -euo pipefail

TAG="${1:?usage: fetch-release.sh TAG OUT}"
OUT="${2:?usage: fetch-release.sh TAG OUT}"
REPO="${REPO:-calimero-network/core}"
SUPPORTED="x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu aarch64-apple-darwin" # the triples release.yml publishes
BASE="https://github.com/$REPO/releases/download/$TAG"

HOST="$(uname -s) $(uname -m)"
case "$HOST" in
  "Linux x86_64") TRIPLE=x86_64-unknown-linux-gnu ;;
  "Linux aarch64") TRIPLE=aarch64-unknown-linux-gnu ;;
  "Darwin arm64") TRIPLE=aarch64-apple-darwin ;;
  *)
    echo "fetch-release: no release artifacts for host $HOST; the supported triples are: $SUPPORTED" >&2
    exit 1
    ;;
esac

if ! git ls-remote --exit-code --tags "https://github.com/$REPO.git" "refs/tags/$TAG" >/dev/null; then
  echo "fetch-release: $REPO has no tag $TAG" >&2
  exit 3
fi

mkdir -p "$OUT"
DL=$(mktemp -d)
trap 'rm -rf "$DL"' EXIT

fetch() {
  if ! curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 -o "$DL/$1" "$BASE/$1"; then
    echo "::error::fetch-release: release $TAG exists but $1 could not be downloaded from $BASE/$1." \
      "The release workflow (release.yml) publishes it; re-run that workflow for $TAG, or fix the asset." >&2
    exit 1
  fi
}

fetch SHA256SUMS
bins="merod meroctl"
# A release that still shipped mero-sign: its own tools sign with it.
if grep -q " mero-sign_${TRIPLE}.tar.gz\$" "$DL/SHA256SUMS"; then
  bins="$bins mero-sign"
fi
for bin in $bins; do
  fetch "${bin}_${TRIPLE}.tar.gz"
done
fetch kv-store-test-fixture.mpk

(cd "$DL" && sha256sum --check --ignore-missing --strict SHA256SUMS) >&2
for bin in $bins; do
  if ! grep -q " ${bin}_${TRIPLE}.tar.gz\$" "$DL/SHA256SUMS"; then
    echo "::error::fetch-release: SHA256SUMS of $TAG does not list ${bin}_${TRIPLE}.tar.gz" >&2
    exit 1
  fi
  tar -xzf "$DL/${bin}_${TRIPLE}.tar.gz" -C "$OUT" "$bin"
  chmod +x "$OUT/$bin"
done
cp "$DL/kv-store-test-fixture.mpk" "$DL/SHA256SUMS" "$OUT/"

# A release from 1.0.0-rc.45 on prints its cut as build metadata (`1.0.0+rc.45`),
# which is the candidate tag `1.0.0-rc.45`, or, promoted unchanged, the plain tag
# `1.0.0`; an older one prints its tag as it is.
got=$("$OUT/merod" --version | awk '{print $2}')
if [ "$got" != "$TAG" ] && [ "${got/+/-}" != "$TAG" ] && [ "${got%%+*}" != "$TAG" ]; then
  echo "::error::fetch-release: the merod of release $TAG reports version $got" >&2
  exit 1
fi
printf '%s\n' "$TAG" >"$OUT/VERSION"
echo "fetch-release: $TAG -> $OUT ($("$OUT/merod" --version), $("$OUT/meroctl" --version))" >&2
