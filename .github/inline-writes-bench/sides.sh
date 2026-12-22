#!/usr/bin/env bash
# Makes $RUNNER_TEMP/{base,pr}: one node commit, this branch's bench, and the SQLite app in the
# place of the kv one; the base's app is built without its at-build setup.
set -euo pipefail
. .github/inline-writes-bench/pair.env
sdk=$RUNNER_TEMP/wasi-sdk
curl -fsSL -o "$RUNNER_TEMP/wasi-sdk.tgz" https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-25/wasi-sdk-25.0-x86_64-linux.tar.gz
echo "52640dde13599bf127a95499e61d6d640256119456d1af8897ab6725bcf3d89c  $RUNNER_TEMP/wasi-sdk.tgz" | sha256sum -c
mkdir "$sdk" && tar xzf "$RUNNER_TEMP/wasi-sdk.tgz" -C "$sdk" --strip-components 1
{
  echo "CC_wasm32_wasip2=$sdk/bin/clang"
  echo "AR_wasm32_wasip2=$sdk/bin/llvm-ar"
  echo "CFLAGS_wasm32_wasip2=--target=wasm32-wasip2 --sysroot=$sdk/share/wasi-sysroot"
} >>"$GITHUB_ENV"
for side in base pr; do
  tree=$RUNNER_TEMP/$side
  git worktree add --detach "$tree" "$PR"
  rm -rf "$tree/apps/fixture-kv"
  cp -R .github/inline-writes-bench/sqlite-app "$tree/apps/fixture-kv"
  cp crates/node/benches/request_latency.rs "$tree/crates/node/benches/"
  sed -i 's/^calimero-app-build.workspace = true/calimero-app-build = { workspace = true, features = ["at-build"] }/' "$tree/crates/node/Cargo.toml"
  grep -q 'at-build' "$tree/crates/node/Cargo.toml"
done
sed -i '/^#\[app::at_build\]/d' "$RUNNER_TEMP/base/apps/fixture-kv/src/lib.rs"
[ "$(cat "$RUNNER_TEMP"/{base,pr}/apps/fixture-kv/src/lib.rs | grep -c '^#\[app::at_build\]')" = 1 ]
