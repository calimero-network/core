#!/usr/bin/env bash
# Tests the SQLite recipe of `#[app::at_build]` (crates/app-engine-wasmtime/tests/sqlite_guest).
# SQLite is C, so it needs the wasi-sdk, fetched under DIR and checked against its SHA-256.
#
#   scripts/test-sqlite-guest.sh [DIR]     (default: $RUNNER_TEMP, else $TMPDIR or /tmp)
set -euo pipefail

VERSION=25
case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) asset=x86_64-linux sha=52640dde13599bf127a95499e61d6d640256119456d1af8897ab6725bcf3d89c ;;
  Linux/aarch64) asset=arm64-linux sha=47fccad8b2498f2239e05e1115c3ffc652bf37e7de2f88fb64b2d663c976ce2d ;;
  Darwin/arm64) asset=arm64-macos sha=e1e529ea226b1db0b430327809deae9246b580fa3cae32d31c82dfe770233587 ;;
  *) echo "no pinned wasi-sdk for $(uname -s)/$(uname -m)" >&2; exit 1 ;;
esac

cd "$(dirname "$0")/.."
sdk="${1:-${RUNNER_TEMP:-${TMPDIR:-/tmp}}}/wasi-sdk-$VERSION"
if [ ! -x "$sdk/bin/clang" ]; then
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 -o "$tmp/sdk.tar.gz" \
    "https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-$VERSION/wasi-sdk-$VERSION.0-$asset.tar.gz"
  echo "$sha  $tmp/sdk.tar.gz" | shasum -a 256 -c - >/dev/null
  mkdir -p "$sdk"
  tar -xzf "$tmp/sdk.tar.gz" -C "$sdk" --strip-components 1
fi

export CC_wasm32_wasip2="$sdk/bin/clang"
export AR_wasm32_wasip2="$sdk/bin/llvm-ar"
export CFLAGS_wasm32_wasip2="--target=wasm32-wasip2 --sysroot=$sdk/share/wasi-sysroot"
cargo test -p calimero-app-engine-wasmtime --test engine -- --ignored --exact \
  at_build::every_run_of_a_prepared_sqlite_draws_its_own_random_bytes
