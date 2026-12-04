# calimero-bundle - signed app packages (`.mpk`)

Everything about a Calimero app package that is not the node: the `manifest.json` schema, its RFC 8785 (JCS) canonical bytes, the Ed25519 and hybrid (`ed25519+ml-dsa-65`) signatures and `did:key` signer id, reading the archive so that only digest-checked bytes ever come out, and the rules a node enforces on what a manifest declares (frontend, outbound, secrets, uses, policies).
It is the one place both sides agree on: `meroctl app pack`/`sign` writes packages through it, and `calimero-node` installs them through it.

Spec: [What a release carries](https://calimero-network.github.io/core/protocol/applications/#what-a-release-carries), [Packaging & signing](https://calimero-network.github.io/core/build/packaging-signing/), [Frontends](https://calimero-network.github.io/core/protocol/applications/#frontends).

```bash
cargo build -p calimero-bundle
cargo test -p calimero-bundle --all-features   # `html` adds the HTML lint and its tests
cargo clippy -p calimero-bundle --all-targets --all-features -- -D warnings
```

## The package at a glance

An `.mpk` is a gzipped tar with `manifest.json` at its root and every file the manifest lists beside it.
The manifest names each file with its SHA-256 and size, and carries a signature over itself, so one signature covers every byte of the package.

```text
app.mpk (tar.gz)
├── manifest.json            signed; lists every file below with { path, hash, size }
├── app.wasm                 wasm      (or services[i].wasm for a multi-service bundle)
├── abi.json                 abi       (optional)
├── compute.wasm             compute   (optional: the component job nodes run)
├── pipelines/*.yaml         pipelines (at most 16, 64 KiB each)
├── recipes/<name>.yaml      recipes   (at most 32, 64 KiB each; never interpreted)
└── frontend/**              frontend.files (32 MiB in all; served per version)
```

```mermaid
flowchart LR
    subgraph producer["meroctl app pack / sign"]
        M[manifest JSON] --> C[canonicalize_manifest<br/>drop signature and _fields,<br/>RFC 8785]
        C --> P[compute_signing_payload<br/>sha256 of domain tag + bytes]
        P --> S[Ed25519 sign]
        S --> W["write signerId + signature<br/>(sign_manifest_json)"]
    end
    W --> MPK[(app.mpk)]
    subgraph node["calimero-node install"]
        MPK --> E[extract_bundle_manifest<br/>bounded scan, shape, paths,<br/>limits, minRuntimeVersion]
        E --> V[verify_manifest_signature<br/>key derives to signerId]
        V --> VB[VerifiedBundle]
        VB --> CT["contents() / wasm()<br/>one walk, every digest checked"]
        CT --> OK[verified bytes]
    end
```

## Module map

```mermaid
flowchart TD
    lib[lib.rs<br/>re-exports only]
    lib --> archive[archive.rs<br/>.mpk reading, VerifiedBundle]
    lib --> signature[signature.rs<br/>JCS, hashes, Ed25519, hybrid, did:key]
    signature --> hybrid[hybrid.rs<br/>ed25519+ml-dsa-65]
    lib --> manifest[manifest.rs<br/>BundleManifest + nested shapes]
    lib --> policy[policy.rs<br/>upgrades, instanceOrg, guests,<br/>lineage]
    lib --> url[url.rs<br/>web links, outbound prefixes]
    lib --> uses[uses.rs<br/>references to other apps]
    lib --> secrets[secrets.rs<br/>credential bindings]
    lib --> frontend[frontend.rs<br/>web build rules, MIME]
    lib --> html["html.rs (feature html)<br/>build-time HTML lint"]
    lib --> update[update.rs<br/>green / red update classifier]
    archive --> signature
    archive --> manifest
    archive --> frontend
    secrets --> url
    secrets --> update
    update --> manifest
```

| File | What it holds |
| --- | --- |
| `src/lib.rs` | The crate doc and the public re-exports; no logic |
| `src/archive.rs` | `extract_bundle_manifest`, `is_bundle_blob`, path validators, `VerifiedBundle` (`open`, `wasm`, `contents`), `fuzz_api` |
| `src/signature.rs` | `canonicalize_manifest`, `compute_bundle_hash`, `compute_signing_payload`, `compute_hybrid_signing_payload`, `sign_manifest_json`, `verify_manifest_signature`, `HybridSignatureRequired`, `derive_signer_id_did_key`, `DEV_SIGNER_ID` |
| `src/hybrid.rs` | The `ed25519+ml-dsa-65` primitive (`HybridSigner`, `verify_hybrid`, `hybrid_public_key`) |
| `src/manifest.rs` | `BundleManifest`, `BundleArtifact`, `BundleService`, the other nested shapes, `artifacts()`, `wasm_artifacts()`, the package limits |
| `src/policy.rs` | `UpgradeAuthority`, `InstanceOrg`, `GuestPolicy`, `Lineage` and `BundleBytes` |
| `src/url.rs` | `is_web_url`, `is_outbound_url`, `outbound_host`, `MAX_OUTBOUND_URL_BYTES` |
| `src/approval.rs` | `Approval`, `merge_approval`, `MAX_OUTBOUND_APPROVALS`: what an approver approved of the declared prefixes (the control plane keeps it, `calimero-outbound` checks runs against it) |
| `src/uses.rs` | `BundleUse`, `UseMode`, `BundleManifest::check_uses`, `UsesError` and the name rules |
| `src/secrets.rs` | `BundleSecret`, `SecretPlacement`, `BundleManifest::check_secrets`, `path_covers`, `describe`/`narrows`, the limits |
| `src/frontend.rs` | `BundleFrontend::validate`, `verify_frontend_file`, `is_connect_origin`, `mime_type`, `FrontendError` |
| `src/html.rs` | `check_frontend_html` (feature `html`, which only `meroctl` enables) |
| `src/update.rs` | `classify`, `Release`, `Unit`, `Reason`, `covers`: the update classifier; its rules are the module docs |
| `src/test_support.rs` | Test-only fixtures every test file shares: `manifest_json`, `merged`, `artifact`, `pack`, `signed_bundle`, `open`, `refused`, `assert_signature_covers` |

Tests live beside the module they test, one file per module: `src/<module>/tests.rs` (declared `#[cfg(test)] mod tests;` at the bottom of `src/<module>.rs`).
The archive's are split by kind of artifact under `src/archive/tests/` (`compute.rs`, `pipelines.rs`, `recipes.rs`, `sparse_entry.rs`).
Build manifests and archives with `test_support`, never a private copy of the same helper.

## Signing

```text
manifest JSON
  │  drop "signature" and every "_"-prefixed key (_binary, _overwrite, ...)
  ▼
canonical bytes  (RFC 8785: sorted keys, canonical numbers)
  ├─► sha256(bytes)                                   = bundle hash   (identity, VerifiedBundle::manifest_hash)
  └─► sha256("calimero.bundle.manifest.v1\0" ‖ bytes) = signing payload ──► Ed25519 ──► signature.signature
```

- `sign_manifest_json` always overwrites `signerId` with the `did:key` of the signing key, then signs; `verify_manifest_signature` refuses a manifest whose `signerId` is not what its key derives to, so a manifest cannot claim another signer.
- The two hashes differ only by the domain tag (`MANIFEST_SIGNING_DOMAIN`): a signature over the bare hash is refused, and a bundle's identity does not depend on the tag.
- Verification is strict Ed25519 (`verify_strict`): small-order keys and non-canonical signatures are refused.
- `DEV_SIGNER_ID` is the public development key's signer (`meroctl app sign --dev`); a node without `--allow-unsigned-bundles` refuses it.
- The same vector is pinned in the registry's verifier (`the_signing_payload_matches_the_cross_implementation_vector`), so the implementations cannot drift.
- `sign_manifest_json` also writes `signature.hybrid` (`BundleHybridSignature`, `ed25519+ml-dsa-65`, made from the same seed by `src/hybrid.rs`) over `compute_hybrid_signing_payload` (domain `MANIFEST_HYBRID_SIGNING_DOMAIN`, `calimero.bundle.manifest.v2\0`). `verify_manifest_signature` requires it (its Ed25519 half must be `publicKey`, both halves must verify) and returns the key as `ManifestVerification::hybrid_key` (`VerifiedBundle::hybrid_key`); a manifest signed with Ed25519 alone is refused `HybridSignatureRequired`, whatever its signer, which the node answers `403 HYBRID_SIGNATURE_REQUIRED` ([Hybrid publisher signatures](https://calimero-network.github.io/core/protocol/applications/#hybrid-publisher-signatures)). Test: `a_manifest_without_a_hybrid_signature_is_refused`.
- The crate is published, so `src/hybrid.rs` is its own copy of `calimero_identity::hybrid`, held to the shared vector `crates/identity/tests/fixtures/hybrid-signature-v1.json`. Its ML-DSA-65 half signs with FIPS 204's deterministic variant (RustCrypto `ml-dsa`; aws-lc-rs verifies), so a release signed again is the same bytes and a node's reinstall check (`OTHER_CONTENTS`) still takes it (test `signing_again_gives_the_same_signature`). The manifest vector is `tests/fixtures/hybrid-manifest-v1.json` (`UPDATE_HYBRID_MANIFEST=1`), which mero-js and the registry repeat.

## Reading an archive

`VerifiedBundle::open(data, runtime_version)` is the only constructor, and every accessor checks digests first, so unverified artifact bytes have no type to live in.

1. `extract_bundle_manifest` scans at most 8 MiB decompressed for a top-level `manifest.json` (at most `MAX_MANIFEST_BYTES`, 1 MiB), parses it and runs `validate_manifest`: package and version safe as path components, every artifact path relative with no `..`, the pipeline and recipe limits, and `minRuntimeVersion` not above the running node.
2. `verify_manifest_signature` checks the signature and signer.
3. Only then `ensure_single_manifest` walks the whole archive (bounded by `MAX_ARCHIVE_BYTES`, 512 MiB) and refuses a second `manifest.json`.
4. `contents()` reads every declared file in one walk: frontend rules first, each read bounded by its declared size (a wasm or compute component is read whole), each declaration checked against its own digest.

## The manifest's declarations

| Field | Type | What it says | Enforced by |
| --- | --- | --- | --- |
| `wasm`/`abi`/`compute`/`pipelines` or `services` | `BundleArtifact`, `BundleService` | The code: one service at the top, or named services (a non-empty `services` wins) | `artifacts()`, `contents()` |
| `recipes` | `Vec<BundleArtifact>` | `recipes/<name>.yaml`, signed bytes never interpreted | `validate_recipes` |
| `frontend` | `BundleFrontend` | The static web build, its entry and `connect` origins | `BundleFrontend::validate`, `verify_frontend_file` |
| `outbound` | `Vec<String>` | `https://` prefixes the app's requests may go under | `is_outbound_url`; `calimero-outbound` at run time |
| `secrets` | `BTreeMap<String, BundleSecret>` | Credentials: one host, path prefixes, one header or body field | `check_secrets` |
| `uses` | `BTreeMap<String, BundleUse>` | Other apps it calls, their range, lock and delegated methods | `check_uses` |
| `upgrades`, `instanceOrg`, `guests`, `lineage` | `policy.rs` enums | Who upgrades, where instances go, guests, pinning | The node, from `PackageVersion` |
| `files` | the removed declaration, kept as raw JSON | Nothing: a manifest with a `files` block is refused | `BundleManifest::check_removed` (`RemovedError`, `REMOVED_DECLARATION`) |
| `bytes` | `BundleBytes` | `egress`: the release's views may stream bytes to callers outside the owner and the organization once the owner turns it on (`deny_unknown_fields`); the node keeps it on `PackageVersion::bytes_egress`, and `update::Release::bytes_egress` and the red reason `bytesEgress` carry it into the classifier | The node |
| `metadata`, `links`, `frontendAliases`, `handlers`, `buildInfo`, `interfaces` | display shapes | What a person sees; none of them moves an app's id | `is_web_url` where a URL |

Every optional field is left out when absent, so a manifest that does not use a newer field signs exactly as before the field existed; an older node ignores fields it does not know.
A policy word or a secret/use shape it does not know fails to parse, so a bundle is refused rather than read with a rule it did not declare.

### `check_secrets`, step by step

```mermaid
flowchart TD
    A[secrets] -->|"> MAX_SECRETS (16)"| X1[TooMany]
    A --> B["each binding: BundleSecret::check<br/>name A-Z0-9_, description ≤ 256,<br/>1..8 well-formed paths, stream pointer,<br/>exactly one header (+format) or body field"]
    B --> C["check_declared<br/>host is an outbound prefix's host,<br/>each path under an outbound prefix"]
    C --> D["shares_place<br/>no two on one host's same place<br/>on a path both cover"]
    D --> OK[Ok]
```

`describe` words a binding for the consent page and `update`; `narrows` (fewer paths, same host and place) keeps an update green.

### The update classifier

`update::classify(before, after)` judges an instance's move from one unit of releases (the app and every app it created through `uses` mode `create`) to another: **green** when nothing new can leave, **red** with `reasons` otherwise (`egressAdded`, `signerChanged`, `stateVersionChanged`, `memberAdded`/`memberRemoved` with egress, `delegatedMethodsAdded`, `secretBindingChanged`, `pinsLineage`, `bytesEgress`; `unclassified` is the node's to say).
A release's egress is its `outbound` prefixes, `<origin>/` for each `frontend.connect` origin, and `https://<host>/` for a secret's host no prefix names; `covers` (same authority, a `*.` origin covering the hosts below it, then `path_covers`) decides what a destination already allowed.
The full rules are the module docs in `src/update.rs`.

## Invariants and gotchas

- **No `..` in `BundleManifest::artifacts()`.** The destructure names every field, so a new field does not compile until it is listed as an artifact or ignored on purpose. The node's tests build a `BundleManifest` literal with no `..Default::default()`, so a new field must be handled there too.
- **Every artifact is signed and digest-checked**, the compute component, pipelines and recipes included. What a compute component or pipeline may contain is the engine's, the pipeline crate's and the node's rule, not this crate's.
- **One walk, whole paths.** `extract_bundle_files` reads every wanted path in a single pass and matches whole archive paths (a leading `./` aside); a duplicated entry at a wanted path refuses the archive. A sparse or other non-regular entry is refused, since `tar` would expand its holes without reading the capped stream.
- **`is_bundle_blob` mirrors `extract_bundle_manifest`'s walk and predicate.** Where they disagree, one path installs a verified bundle the other serves as raw bytes.
- **`_`-prefixed fields never reach the signed bytes.** Never add a signed field with a leading underscore.
- **`outbound` is the app's half of the outbound gate.** The node keeps it on the release record and `calimero-outbound` sends a request only under a prefix listed there, to a host its operator also allows. A prefix has no query or fragment and is at most `MAX_OUTBOUND_URL_BYTES`.
- **Secrets go only where data already goes.** A secret's host must be an `outbound` prefix's host and each of its paths under a prefix; the app never places or reads one (`calimero-outbound` attaches it and refuses a request that sets that place).
- **`handlers`, `buildInfo` and `frontendAliases` are siblings, on purpose.** `handlers` and `buildInfo` sit beside `metadata`, and an app's id derives from `package` and `signerId` only (`ApplicationId::for_bundle` in `calimero-primitives`). `frontendAliases` sits beside `links` because the registry refuses any `links` value that is not one URL; the node's sign-in page trusts a login callback to them (`login_origins`).
- **A frontend path has one spelling.** `frontend/` then non-empty components of `A-Za-z0-9._~@+-` (no `.` or `..`), compared ASCII-case-insensitively, so the archive entry, the manifest and a served URL cannot name different files.
- **The node enforces paths, sizes, hashes and the MIME allowlist; the HTML lint is build-time feedback.** The serve-time boundary is the per-app origin (`{label}.{base_domain}`) and the CSP below. `html5ever` is behind the `html` feature, absent from the node's dependency tree.
- **HTML is checked with the spec tokenizer, never by substring or a tree build.** It reads decoded attributes, so entity-encoded schemes are caught. The tokenizer's duplicate-attribute scan is quadratic in one tag's attributes and `check_frontend_html` has no size cap: bound the input before running it on anything untrusted.
- **Raw-text elements hide their content, except after an `svg`, `math` or `select`.** There everything is scanned as markup, and any tag or comment inside a raw-text element (or any CDATA comment) is refused, so a browser's reading and ours cannot disagree.
- **The static check mirrors the serving contract.** Each app is served under `/{version}/` of its own origin, so root-absolute or climbing resource URLs and any `<base>` (`FRONTEND_ESCAPING_URL`), remote resources (`FRONTEND_REMOTE_RESOURCE`) and inline code including `srcdoc` (`FRONTEND_INLINE_SCRIPT`) are refused. SVG files are left to the CSP.
- **The server sends this CSP with the frontend:** `default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'`, with `connect-src` naming the page's own origin, the attestation mirror, the cluster's nodes and the release's `frontend.connect` origins. Loosening it without loosening `check_frontend_html` refuses bundles that would work; tightening it without the lint ships pages that break.
- **`FrontendError::code()` is stable** (`FRONTEND_*`, also printed in the message); tooling matches the code, never the message.
- **Secrets' current shape is a hard cutover.** The `{ hosts }` shape with `{{secret:NAME}}` placeholders was replaced in 1.0.0-rc.37; a manifest in it does not parse (`deny_unknown_fields`).

Part of [crates/](../AGENTS.md).
