# calimero-tee-release - Signed mero-tee Release Assets

Downloads a mero-tee release asset with its detached cosign signature and
Sigstore bundle, and verifies both against the GitHub Actions workflow that must
have signed it. Consumers:

- **The KMS check** (`calimero-kms-client`, `policy.rs`, which merod runs in
  process) checks the KMS a node takes its storage key from against the
  `Release mero-kms` workflow's `kms-attestation-policy.<profile>.json`,
  falling back to the generic `kms-attestation-policy.json` for releases
  without one (`fetch_verified_asset_if_published` + `KMS_RELEASE_IDENTITY`).
- **The quote check** (`calimero-client`'s `attest`, a `Measurements::Release`
  policy, which clients and peers share) checks a node's quote against the
  `Release mero-tee` workflow's `published-mrtds.json` for the release the node
  names (`fetch_node_release`, `NodeRelease`, `ProfileMeasurements`), and refuses
  a release below a floor (`normalize_release_version`,
  `compare_release_versions`).
- **The node**: the consent page binds a release approval to its
  measurements (`consent_page.rs`: `fetch_node_release`,
  `MERO_TEE_RELEASE_BASE`, `PUBLISHED_MRTDS_ASSET`), and a leader compares a
  job node's release (`node/job.rs`: `compare_release_versions`).

## Package Identity

- **Crate**: `calimero-tee-release`
- **Entry**: `src/lib.rs`
- **Key deps**: `sigstore` (keyless verification: Fulcio certificate, Rekor
  inclusion, workflow identity extensions), `reqwest` (release downloads, its TLS `calimero-utils-tls`'s, offering
  `X25519MLKEM768` first; sigstore's own TUF fetch runs on aws-lc-rs too),
  `x509-cert`, `tokio` (the per-process release cache)

## Commands

```bash
cargo test -p calimero-tee-release
```

The tests are offline: they cover version handling, `published-mrtds.json`
parsing and profile matching, bundle decoding, and which fetch outcomes count
as "not published" (against a local axum server). Nothing here fetches from
GitHub under test.

## Files

| File | What it holds |
| --- | --- |
| `src/version.rs` | `normalize_release_version` (strips a tag prefix, validates semver shape), `compare_release_versions` (pre-release before release, build metadata ignored) |
| `src/sigstore_verify.rs` | `WorkflowIdentity`, the two identities, `verify_signed_asset` |
| `src/fetch.rs` | `fetch_verified_asset`: asset + `.sig` + `.bundle.json`, bounded retries on transient errors only. `fetch_verified_asset_if_published`: the same, but a 404 on the asset itself is `Ok(None)` so a caller can fall back; a missing `.sig`/`.bundle.json` is still an error |
| `src/node.rs` | `NodeRelease` / `ProfileMeasurements`, `matching_profile`, `fetch_node_release` (cached, successes only) |

## Gotchas

- **The identity is the check.** A valid signature from any other workflow,
  repository or ref is refused. The node-release identity does not pin the
  workflow trigger, because mero-tee releases are also dispatched by hand.
- **The file must name its release.** `NodeRelease::from_published_mrtds`
  refuses a file whose `tag` is not the requested version, so one release's
  signed file cannot be served under another's tag.
- **A profile missing MRTD, RTMR1, RTMR2 or RTMR3 is dropped**, never matched on
  fewer registers: RTMR3 names the image only when the kernel and initrd before
  it are pinned. RTMR0 is compared only when the profile pins it.
- **Releases without a `.bundle.json` cannot be verified.** mero-tee started
  publishing bundles for node releases after 2.3.71.
- **The cache is bounded (32) and holds only successes**: the version comes
  from the node being checked, and a GitHub outage is not a property of a
  release.
