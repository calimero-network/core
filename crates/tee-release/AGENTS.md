# calimero-tee-release - Signed mero-tee Release Assets

Downloads a [mero-tee](https://github.com/calimero-network/mero-tee) release asset with its detached cosign signature and Sigstore bundle, and verifies both against the GitHub Actions workflow that must have signed it.
Nothing it returns has skipped that check.

Spec: [What a node trusts its KMS on](https://calimero-network.github.io/core/protocol/tee-attestation/#what-a-node-trusts-its-kms-on), [What the verifier checks](https://calimero-network.github.io/core/protocol/tee-attestation/#what-the-verifier-checks).

```bash
cargo test -p calimero-tee-release
cargo clippy -p calimero-tee-release --all-targets -- -D warnings
```

The tests are offline: nothing fetches from GitHub, and the fetch tests run against a local axum server.

## Why it exists

A TDX node proves what it runs with a quote: a set of measurement registers (MRTD, RTMR0-3).
A quote is only useful next to a list of values it should have, and that list comes from the release that built the image.
mero-tee's release workflows publish those lists, and sign them keyless with cosign: there is no long-lived release key, only a short-lived certificate that GitHub's OIDC issuer and Sigstore's Fulcio issue to one workflow run, logged in Rekor.
So "is this list genuine?" becomes "was this file signed by the `Release mero-tee` workflow on `master` of `calimero-network/mero-tee`?", and this crate answers that.

## Who uses it

```mermaid
flowchart LR
    subgraph tee["calimero-tee-release"]
        FVA[fetch_verified_asset<br/>_if_published]
        FNR[fetch_node_release]
        VER[normalize_release_version<br/>compare_release_versions]
    end
    KMS["calimero-kms-client<br/>policy.rs"] -->|"kms-attestation-policy.&lt;profile&gt;.json<br/>KMS_RELEASE_IDENTITY"| FVA
    CLIENT["calimero-client<br/>attest.rs"] -->|"published-mrtds.json<br/>Measurements::Release"| FNR
    CLIENT --> VER
    NODE["calimero-node<br/>consent_page.rs, node/job.rs"] --> FNR
    NODE --> VER
    FNR --> FVA
```

| Consumer | What it checks | What it calls |
| --- | --- | --- |
| **The KMS check** (`calimero-kms-client`, `policy.rs`, run in process by `merod`) | The KMS a node takes its storage key from, against the `Release mero-kms` workflow's `kms-attestation-policy.<profile>.json`, falling back to the generic `kms-attestation-policy.json` for releases without one | `fetch_verified_asset_if_published`, `KMS_RELEASE_IDENTITY`, `normalize_release_version` |
| **The quote check** (`calimero-client`'s `attest`, shared by clients and peers) | A node's quote against the `published-mrtds.json` of the release the node names, refusing a release below a floor | `fetch_node_release`, `NodeRelease::matching_profile`, `compare_release_versions`, `ReleaseUnreachable` |
| **The node** | The consent page binds a release approval to its measurements; a leader compares a job node's release with its own | `fetch_node_release`, `MERO_TEE_RELEASE_BASE`, `PUBLISHED_MRTDS_ASSET`, `NODE_RELEASE_TAG_PREFIX`, `compare_release_versions` |

## How a fetch works

```mermaid
sequenceDiagram
    autonumber
    participant C as caller
    participant F as fetch.rs
    participant GH as GitHub release
    participant S as sigstore_verify.rs
    participant TR as Sigstore TUF

    C->>F: fetch_verified_asset(tag, asset, identity)
    F->>GH: GET asset
    alt 404 on the asset
        GH-->>F: 404
        F-->>C: "not published" (Ok(None) from _if_published)
    end
    F->>GH: GET asset.sig
    F->>GH: GET asset.bundle.json
    Note over F,GH: a transient answer retries all three<br/>(3 attempts, 250ms doubling)
    F->>S: verify_signed_asset(body, sig, bundle, identity)
    S->>TR: trust root (Fulcio CA, Rekor keys)
    S->>S: Rekor signed entry timestamp
    S->>S: detached .sig == bundle signature
    S->>S: signature over body, with the certificate's key
    S->>S: certificate chain + workflow identity
    S-->>F: ok
    F-->>C: body
```

### What each answer means

The fetch sorts every failure into one of two errors, because a caller treats them differently: the quote check maps `ReleaseUnreachable` to "try again later", and everything else to "refused".

| Answer | Result | Retried? |
| --- | --- | --- |
| 2xx on all three files | the body, once verified | - |
| 404 on the asset itself | not published: an error, or `Ok(None)` from `fetch_verified_asset_if_published` | no |
| 404 on `.sig` or `.bundle.json` | refused: a published asset without its proof is a broken release | no |
| 5xx, 408, 425, 429, a 403 with `Retry-After` or `x-ratelimit-remaining: 0`, a network error | `ReleaseUnreachable` | yes, 3 attempts |
| any other 4xx (including a plain 403) | refused | no |
| the Sigstore trust root cannot be fetched | `ReleaseUnreachable` | no |
| any verification failure | refused | no: a bad signature does not become good |

`CONNECT_TIMEOUT` is split across a host's addresses, so one that never answers is passed over for the next; when none answers, the error says which hosts to allow.

### What the signature check proves

`verify_signed_asset` runs these in order; any failure refuses the asset.

1. **Rekor** - `SignedArtifactBundle::new_verified` checks the bundle's signed entry timestamp against the trust root's Rekor keys: the signature was logged while the certificate was valid.
2. **Detached signature** - the `.sig` file equals the signature in the bundle, so the two files cannot disagree.
3. **Signature over the asset** - checked with the public key in the bundle's certificate.
4. **Certificate and identity** - the bundle is translated into the Sigstore bundle format (`to_sigstore_bundle`) and handed to `sigstore`'s verifier with a policy built from the `WorkflowIdentity`:

| Certificate field | `KMS_RELEASE_IDENTITY` | `NODE_RELEASE_IDENTITY` |
| --- | --- | --- |
| OIDC issuer | `https://token.actions.githubusercontent.com` | same |
| SAN (`signer_uri`) | `https://github.com/calimero-network/mero-tee/.github/workflows/release-kms.yaml@refs/heads/master` | `https://github.com/calimero-network/mero-tee/.github/workflows/release-node-image-gcp.yaml@refs/heads/master` |
| Workflow name | `Release mero-kms` | `Release mero-tee` |
| Repository | `calimero-network/mero-tee` | same |
| Ref | `refs/heads/master` | same |
| Trigger | `push` | any (releases are re-run by hand) |

## A node release

`fetch_node_release(version)` fetches `published-mrtds.json` from tag `mero-tee-v<version>`, verifies it under `NODE_RELEASE_IDENTITY`, parses it into a `NodeRelease` and caches it.

```text
published-mrtds.json                       NodeRelease { version: "2.3.72", profiles }
{                                          │
  "tag": "mero-tee-v2.3.72",  ── must ──▶  ├─ version  (the tag must name the release asked for)
  "profiles": {                            │
    "locked-read-only": {                  ├─ "locked-read-only": ProfileMeasurements {
      "mrtd": "…",                         │     allowed_mrtd:  [lowercase hex, no 0x]
      "allowed_rtmr3": ["0x…", "…"],       │     allowed_rtmr0: []  ← not pinned: not compared
      …                                    │     allowed_rtmr1/2/3: [...]
    },                                     │  }
    "no-rtmr3": { "mrtd": "…", … }  ─────▶ ✗  dropped: does not pin the image
  }
}
```

- **Each register** comes as a single value (`mrtd`) or a list (`allowed_mrtd`); a non-empty list wins.
  Every value is normalised to 96 lowercase hex characters (48 bytes) without `0x`, the form a verified quote renders, so matching is `==`.
- **A profile must pin the image**: MRTD, RTMR1, RTMR2 and RTMR3 all non-empty.
  RTMR3 names the image only when the firmware, kernel and initrd before it are pinned too, so a profile that skips one is dropped with a warning, never matched on fewer registers.
- **RTMR0 is optional**: it varies with the VM's shape, so it is compared only when the profile pins it.
- **Firmware pairs**: `allowed_firmware: [{"mrtd", "rtmr0"}, ...]` (1 to 32) admits a quote only when its MRTD and RTMR0 are one listed pair, so two firmware rollouts cannot be mixed.
  When present it replaces `allowed_mrtd` and `allowed_rtmr0` (which then hold the pairs' unique values), and RTMR0 is always compared since a pair carries it.
  A present list that is empty, too long or malformed fails the parse instead of falling back to the legacy lists.
- **`matching_profile`** returns the first of the caller's allowed profiles whose lists contain every register of the quote. A release's `debug` profile is in the file, but a verifier that allows only `locked-read-only` never matches it.

## Versions

A version reaches this crate from outside (the node being checked names its release) and ends up in a URL, so `normalize_release_version` refuses anything that is not `MAJOR.MINOR.PATCH[-pre][+build]` instead of escaping it, after stripping a tag prefix (`mero-tee-v2.3.72` -> `2.3.72`).

`compare_release_versions` orders by semver precedence: `2.3.9 < 2.3.68`, `2.3.72-rc.1 < 2.3.72`, `rc.9 < rc.10`, and build metadata is ignored. It returns `None` for an invalid version, so "cannot compare" is never mistaken for "older".

## Module map

```mermaid
flowchart TD
    lib["lib.rs<br/>re-exports only"]
    lib --> version["version.rs<br/>validate, strip prefix, order"]
    lib --> fetch["fetch.rs<br/>three files, retries, error classes"]
    lib --> sig["sigstore_verify.rs<br/>WorkflowIdentity, Rekor, certificate, policy"]
    lib --> node["node.rs<br/>NodeRelease, ProfileMeasurements, cache"]
    node --> fetch
    node --> version
    fetch --> sig
```

| File | What it holds |
| --- | --- |
| `src/lib.rs` | The crate docs and the public API, re-exported |
| `src/version.rs` | `normalize_release_version`, `compare_release_versions` |
| `src/fetch.rs` | `fetch_verified_asset`, `fetch_verified_asset_if_published`, `ReleaseUnreachable`, the retry loop (`fetch_signed`) and the answer classes (`Answer`, `is_transient`) |
| `src/sigstore_verify.rs` | `WorkflowIdentity` and its two values, `verify_signed_asset`, the cosign-to-Sigstore bundle translation |
| `src/node.rs` | `NodeRelease`, `ProfileMeasurements`, `fetch_node_release` and its cache, the `published-mrtds.json` shape |

Each module's tests live beside it in `src/<module>/tests.rs` (`#[cfg(test)] mod tests;`), so the module file holds only the code.

## Gotchas

- **The identity is the check.** A valid signature from any other workflow, repository or ref is refused. Adding a consumer of another mero-tee asset means adding a `WorkflowIdentity` for the workflow that signs it.
- **The file must name its release.** `NodeRelease::from_published_mrtds` refuses a file whose `tag` is not the requested version, so one release's signed file cannot be served under another's tag.
- **Releases without a `.bundle.json` cannot be verified.** mero-tee publishes bundles for node releases after 2.3.71.
- **The cache is bounded (32) and holds only successes**, and is cleared whole when full: the version comes from the node being checked, and a GitHub outage is not a property of a release.
- **The trust root is fetched on every verification** (Sigstore's TUF repository); a caller that verifies often relies on `fetch_node_release`'s cache.
- **Trust boundary.** This crate is in `TRUST_BOUNDARY_PATHS` ([`scripts/check-trust-boundary.py`](../../scripts/check-trust-boundary.py)); a PR touching it answers the PR template's Trust boundary block.
