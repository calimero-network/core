# mero-js - agent guide

> mero-js lives in calimero-network/core under `sdks/clients/mero-js` and ships
> with core: one version (core's root `VERSION`), one tag, one release. Read
> [sdks/AGENTS.md](../../AGENTS.md) (the SDK rules) and core's
> [RELEASING.md](../../../RELEASING.md) before committing or titling a PR. Never
> edit `version` in `package.json` by hand (`python3 scripts/sdks.py version-sync`).

`@calimero-network/mero-js` is the JavaScript/TypeScript client for Calimero 1.0
(browser and Node 18+): `CalimeroClient` verifies a node's TDX attestation, seals
every request to it, signs people in with passkeys and machines with API keys, and
calls apps. See [README.md](README.md) and its guides on core's docs site (`docs/src/content/docs/clients/mero-js/`, built with the rest of `docs/`).

## Layout

- `src/runtime/`: attestation, directory, passkey and transport.
- `src/sealed/`: the sealed channel (Noise, and `hybrid.ts`: the ML-KEM-1024 half of the hybrid handshake, `postQuantum`) and release checks. `tests/support/sealed-handshake.ts` is the node's half of both handshakes for the stand-in nodes (`classicOnly` answers as a release before the hybrid one, and its sealed heads name no `x-calimero-pq`). After a refused hybrid handshake, `createSealedFetch` sends a sealed `GET /health` in the classic session before the caller's request and throws `DowngradeDetectedError` when the answer's head names `x-calimero-pq: handshake` (`CAPABILITIES_HEADER`; [Downgrade protection](https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)); tests in `sealed.test.ts` (`forgedRefusal` stands something on the path in front of a current node).
- `src/package/`: building and signing a compute-only `.mpk` (golden vectors in `fixtures/` come from core's `calimero-bundle`); signed from a seed it also writes `signature.hybrid` and checks it when present (`fixtures/hybrid-manifest-v1.json` is a copy of core's `crates/bundle/tests/fixtures/hybrid-manifest-v1.json`).
- `src/crypto/`: `hybrid-signature.ts` checks core's hybrid signature `ed25519+ml-dsa-65`, `hybrid-signer.ts` makes it from a 32-byte secret (publisher keys, the organization recovery seed's `recoveryHybridPublicKey`/`signRecoveryV2`; `client/fixtures/org-recovery-v2.json` is a copy of core's `crates/identity/tests/fixtures/org-recovery-v2.json`).
- `src/routes/`: the route client the generated methods call through.
- `src/client/`: `CalimeroClient` and its helpers. `receipts.ts` mirrors core's `calimero-client` receipt checks; its vectors, `fixtures/receipt-vectors.json`, are a copy of core's `crates/client/tests/fixtures/receipt-vectors.json` made by `pnpm generate`, never hand-edited. `verifyAppCluster` asks every replica with `hybrid: true` and `pipelineReceipt` sends `x-calimero-signatures: ed25519+ml-dsa-65` (a route's `options.headers`; `transportFetch` forwards only that header), so a replica that attested a hybrid receipt key (`receipt-key.v4`) must sign its receipt with both halves (`hybridSignature`).
- `src/crypto/hybrid-signature.ts`: `verifyHybrid`, core's `ed25519+ml-dsa-65` (WebCrypto Ed25519 and `@noble/post-quantum` `ml_dsa65`); `hybrid-signature-v1.json` is a copy of core's `crates/identity/tests/fixtures/hybrid-signature-v1.json`, which core's `hybrid_vector` test holds equal.
- `src/recovery/`: the recovery disk's files on the holder's device (`backup-files.ts`, core's `calimero_client::recovery`): X-Wing key pairs by default (`@noble/post-quantum`'s `ml_kem768_x25519`), format 1 (X25519), format 2 (X-Wing) and format 3 (X-Wing, signed by the hybrid receipt key, `crypto/hybrid-signature.ts`) opened. `rust-fixture.json`, `rust-fixture-v2.json`, `rust-fixture-v3.json` and `x-wing-vectors.json` are copies of core's `crates/client/tests/fixtures/recovery-v1.json`, `recovery-v2.json`, `recovery-v3.json` and `x-wing-draft-06.json`, written by core's `UPDATE_RECOVERY_VECTORS=1 cargo test -p calimero-client --lib recovery::tests`, never hand-edited.
- `src/generated/`: **generated, do not edit** (see below).
- `src/products/kv/`: the Confidential KV's client, **generated, do not edit**, from `sdks/abi/kv.abi.json` (see below); `src/products/calimero.ts` is `Calimero.fromEnv()`, which binds it.
- `tests/cluster/`: the cluster suite (`vitest.cluster.config.ts`); `tests/consumer/` is what `typecheck:consumer` compiles; unit tests sit beside the code as `src/**/*.test.ts`, and `typecheck:tests` (`tsconfig.test.json`) compiles them with `tests/cluster` and `tests/support`.
- `examples/`: one directory per example (see below).
- `sdk.json`: how core's CI treats this SDK (`scripts/sdks.py`).

## Build, test, lint

The package is a member of the pnpm workspace in `sdks/` (pnpm and its version
come from `sdks/package.json`; the one lockfile is `sdks/pnpm-lock.yaml`). Node 20
in CI. These are the steps `.github/workflows/sdk-mero-js.yml` runs:

```bash
cd sdks && pnpm install --frozen-lockfile && cd clients/mero-js
pnpm check:api            # regenerates (pnpm generate) and fails on any diff
pnpm build
pnpm build:examples
pnpm test:unit
pnpm typecheck
pnpm typecheck:consumer   # tests/consumer against the built dist/, strict NodeNext
pnpm typecheck:tests      # tsconfig.json excludes *.test.ts; this checks them
pnpm lint                 # eslint; pnpm lint:fix to fix
```

## Generated code: core's OpenAPI document

`src/generated/api.ts` and `src/generated/methods.ts` are generated from the node
API document in this same tree, `docs/public/openapi.json` (read as
`../../../docs/public/openapi.json`, no network, no vendored copy). Never
hand-edit them.

- `pnpm generate` (what `sdk.json`'s `generate` runs, and
  `python3 scripts/sdks.py generate mero-js` from core's root) regenerates
  everything `sdk.json` lists under `generated`: `pnpm gen:api`
  (`openapi-typescript`, then `scripts/gen-methods.mjs`), `pnpm gen:kv` and
  `pnpm refresh:receipt-vectors` (copies core's receipt vectors).
- `pnpm gen:kv` writes `src/products/kv/client.ts`, core's `meroctl app codegen`
  output (`scripts/app-codegen.sh`, so it needs cargo) for the Confidential KV's
  released ABI, vendored once for every SDK at `sdks/abi/kv.abi.json` (its
  origin in `sdks/abi/SOURCE`). A newer KV release replaces that file, then
  regenerates; never edit `client.ts`.
- `pnpm check:api` regenerates and fails when the committed output differs.
- A wrong route, body or type is fixed in the server (which regenerates
  `docs/public/openapi.json`) or in the generator, not in the output. When the
  document changes on master, core's `sdk-regenerate.yml` opens the pull request
  that regenerates every SDK.

## Examples

`examples/node-script/`: a Node script that checks a node's health and calls
core's `apps/kv-store` with an API key. `pnpm build:examples` compiles it with
`tsc` against the built `dist/` (as an outside consumer would, through the
package's own `exports`), so run `pnpm build` first. A new example gets its own
directory and is added to `build:examples`.

## Cluster tests against this tree's merod

`pnpm test:cluster` runs `tests/cluster/` against a real merod: the suite starts
three `merod run --dev` nodes itself (`tests/cluster/cluster.ts`) from
`MEROD_BINARY` and installs the kv component from `KV_STORE_WASM`. Both default
to this tree's build (`target/debug/merod`, `target/app-components/kv.wasm`),
so from core's root:

```bash
cargo build -p merod -p meroctl                             # target/debug/merod, meroctl
cargo run -p calimero-app-build --example build-test-apps   # target/app-components/*.wasm (kv, compute, ...)
cd sdks/clients/mero-js && pnpm build && pnpm test:cluster
```

Against a released merod instead, build the fixtures with its meroctl, as
`e2e.yml` does, and point the suite at them:

```bash
meroctl app build apps/fixture-kv --out target/app-components/kv.wasm
meroctl app build apps/fixture-compute --out target/app-components/compute-app.wasm \
  --compute-out target/app-components/compute.wasm
meroctl app build apps/rooms --out target/app-components/rooms.wasm
cd sdks/clients/mero-js
MEROD_BINARY=<merod> MEROCTL=<meroctl> \
COMPUTE_WASM=$PWD/../../../target/app-components/compute.wasm \
COMPUTE_FIXTURE_DIR=$PWD/../../../apps/fixture-compute MERO_JS_REQUIRE_COMPUTE=1 \
ROOMS_WASM=$PWD/../../../target/app-components/rooms.wasm \
  pnpm test:cluster
```

The nodes take ports the OS picks; `MERO_JS_CLUSTER_PORT_BASE=2900` takes the
first free ones from 2900 up instead (to keep clear of other local clusters).

Optional: `MEROCTL=<meroctl>` starts a job node, and with
`COMPUTE_WASM=target/app-components/compute.wasm`
`COMPUTE_FIXTURE_DIR=apps/fixture-compute` the pipeline test runs
(`MERO_JS_REQUIRE_COMPUTE=1` makes it fail instead of skip); `ROOMS_WASM` runs
the rooms test; `MEROD_V2_LOGS=1` shows the nodes' logs. Core's `e2e.yml`
(`clients`) sets these against its release build.
`scripts/download-released-merod.sh` fetches a released merod and kv fixture
instead, as the old repository's CI did.
