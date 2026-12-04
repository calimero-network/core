# Crates - AI Agent Guidance

The workspace's library and binary crates. Each has its own
`AGENTS.md` (with a `CLAUDE.md` symlink beside it) where one exists; read it
before working in the crate. How they connect:
[architecture](../docs/src/content/docs/contribute/architecture.mdx); the same
list with more detail: [crate guide](../docs/src/content/docs/contribute/crate-guide.mdx).

## Binaries

- [merod](merod/AGENTS.md) (`merod`) - the node: `init`, `run`, `config`, `local`, `inspect`, `kms disk-key`, `attest`; turns `NodeArgs` into `calimero_node::Config`.
- [meroctl](meroctl/AGENTS.md) (`meroctl`) - the command line for nodes, over the attested, sealed client.

## The node

- [node](node/AGENTS.md) (`calimero-node`) - the node itself: system group, app groups, routing, the HTTP and Ops API, packages, blobs, files and compute runs, the job node, presence, search, app frontends, backups, storage key. Its `AGENTS.md` is the node's mental model.
- [control-plane](control-plane/AGENTS.md) (`calimero-control-plane`) - the system group's state, commands, `authorize`, `apply`, `prejudge`, effects, cluster versions, records (`types`) and proofs, with no clock, network or log engine; the node runs its machine in the log.
- [log](log/AGENTS.md) (`calimero-log`) - multi-group Raft (openraft) over one RocksDB per node on the TD's encrypted data disk; sealed snapshots.
- [sealed](sealed/AGENTS.md) (`calimero-sealed`) - the sealed HTTP transport (wire format v2), server middleware and client; byte-compatible with mero-js.
- [identity](identity/AGENTS.md) (`calimero-identity`) - WebAuthn passkeys, session tokens, API keys, confirm challenges.
- [client](client/AGENTS.md) (`calimero-client`) - the Rust client; `attest::verify` is the one quote check clients and peers share; its route layer is generated from the node's OpenAPI document (`crates/client/gen`).
- [kms-client](kms-client/AGENTS.md) (`calimero-kms-client`) - the mero-kms client: release policy, key release, `kms disk-key`.
- [outbound](outbound/AGENTS.md) (`calimero-outbound`) - the gated outbound HTTPS client and secrets for runs.
- [search](search/AGENTS.md) (`calimero-search`) - per-app full-text search (tantivy), derived in memory.

## Attestation and releases

- [tee-attestation](tee-attestation/AGENTS.md) (`calimero-tee-attestation`) - TDX quote generation and DCAP verification; `mock-attestation` for tests.
- [tee-release](tee-release/AGENTS.md) (`calimero-tee-release`) - fetch and Sigstore-verify signed mero-tee release assets.

## Packages

- [bundle](bundle/AGENTS.md) (`calimero-bundle`) - the `.mpk` manifest, JCS canonicalization, Ed25519 and hybrid `ed25519+ml-dsa-65` signatures.
- [pipeline](pipeline/AGENTS.md) (`calimero-pipeline`) - the pipeline YAML language: compile, canonical JSON, apply-time checks, worst-case fuel.
- [app-downloader](app-downloader/AGENTS.md) (`calimero-app-downloader`) - fetching signed releases from a package registry.

## The app engine (`calimero:app` components on wasmtime)

- [app-wit](app-wit/AGENTS.md) (`calimero-app-wit`) - the `calimero:app` WIT world.
- [app-host](app-host/AGENTS.md) (`calimero-app-host`) - the host core of `calimero:app`.
- [app-engine-wasmtime](app-engine-wasmtime/AGENTS.md) (`calimero-app-engine-wasmtime`) - the wasmtime engine for `calimero:app`.
- [sdk](sdk/AGENTS.md) (`calimero-sdk`) - the Rust app SDK runtime for components.
- [collections](collections/AGENTS.md) (`calimero-collections`) - the SDK's storage half with no host bindings: the key and value encoding, the `Store` trait, tables with indexes and the nestable collections; `calimero-sdk` re-exports it on the host's store, and the node keeps its system state in it.
- [sdk-macros](sdk-macros/AGENTS.md) (`calimero-sdk-macros`) - the `app` attributes.
- [app-build](app-build/AGENTS.md) (`calimero-app-build`) - Rust guest to `calimero:app` component; behind `meroctl app build <crate-dir> --out <file>`, `meroctl app codegen` and `meroctl app abi diff`.
- [app-abi](app-abi/AGENTS.md) (`calimero-app-abi`) - an app's ABI for clients: its OpenAPI document, typed TS/Python clients, breaking-change checks.

SDK 0.12 (the 0.x `calimero-sdk`, `calimero-storage`, `calimero-runtime` on wasmer, and
its `wasm-abi/1` schema, `calimero-wasm-abi`) is gone, and its crate name now belongs to
the component SDK above; the
node refuses its bundles and answers `410 UNSUPPORTED_ENGINE` for an app it left behind
([node](node/AGENTS.md), "SDK 0.12 apps").

## Shared types

- [primitives](primitives/AGENTS.md) (`calimero-primitives`) - ids, hashes, a cluster's governance, the outbound and search wire types.
- [cbor](cbor/AGENTS.md) (`calimero-cbor`) - the one CBOR codec: deterministic encoding of stored values (the SDK in every app, the host, the search index), a decoder, `Value` and `Tagged`.

## Build and development

- [build-utils](build-utils/AGENTS.md) (`calimero-build-utils`) - `build.rs` helpers that stamp the release version and git source into a binary.
- [git-hooks](git-hooks/AGENTS.md) (`calimero-git-hooks`) - installs `.githooks/pre-commit` on any build.
- `utils/fs` (`calimero-utils-fs`) - writing an owner-only secret file on Unix and Windows; used by `merod`, `meroctl` and `crates/meroctl/sign`.
- `utils/tls` (`calimero-utils-tls`) - the one TLS configuration every HTTPS client builds on: rustls on aws-lc-rs offering the hybrid `X25519MLKEM768` first; [utils](utils/AGENTS.md).

## Tools

Each sits in the directory of the crate it serves; none ships a binary of its own.

- `meroctl/sign` (`meroctl-sign`) - the library `meroctl app sign`, `app signer` and `app pack` sign with (Ed25519 and hybrid `ed25519+ml-dsa-65` over the JCS manifest, the `did:key` signer id, the ABI check against the last release); `--dev` uses the well-known development key, which a public registry refuses. Also fuzzed by `fuzz/`'s `bundle_open`.
- `meroctl/compute` (`meroctl-compute`) - the library behind `meroctl local compute run` (meroctl's `compute` feature, on by default): one compute method of a compute component alone, as a job node would; its `README.md` has the flags and what it leaves out.
- `client/gen` (`calimero-client-gen`) - generates `calimero-client`'s route layer (`client/src/generated/`) from `docs/public/openapi.json`: `cargo run -p calimero-client-gen`. Its test (`the_checked_in_client_is_what_the_document_generates`) fails while the checked-in code differs.
- `search/bench` (`calimero-search-bench`) - `calimero-search`'s engine over the node's `RamDirectory` (and `MmapDirectory`): index size, query latency, memory, a query's host time against the work it reports: `cargo run --release -p calimero-search-bench`. Its `README.md` holds the results; CI's `benchmarks.yml` uploads a report.

These were `tools/mero-sign`, `tools/mero-compute`, `tools/client-gen` and `tools/search-bench`. The binaries `mero-app-build`, `mero-sign`, `mero-compute` and `scripts/pack-component.py` were removed after 1.0.0-rc.24, which shipped them as shims; `meroctl` replaces them. A stopped node's store is inspected with `merod inspect`.

## Removed crates

A crate not listed here does not exist; a document that names one as current
is stale.

## Commands

```bash
cargo build -p merod -p meroctl
cargo test -p <package>                  # e.g. calimero-node, meroctl, calimero-log
cargo test -p calimero-node --test it <module>::   # the node's integration tests are one binary, `it`
cargo clippy -p <package> --all-targets -- -D warnings
```

The node's cluster and CLI tests build their app components on first use; see
[Testing strategy](../docs/src/content/docs/contribute/testing.mdx#fixtures).
Benchmarks and cost gates: [`docs/benchmarking.md`](../docs/benchmarking.md).
