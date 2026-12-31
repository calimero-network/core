//! Fetch and Sigstore-verify signed mero-tee release assets.
//!
//! mero-tee publishes its release trust assets keyless-signed with cosign
//! under a GitHub Actions workflow identity. This crate downloads an asset
//! with its detached signature and Sigstore bundle and verifies both against
//! the expected workflow, for the two uses core has: a node checking the KMS
//! it takes its storage key from (`Release mero-kms`), and a client or peer
//! checking a node's quote against the node release it names
//! (`Release mero-tee`).
//!
//! The pipeline, one module per step:
//!
//! 1. `version`: validate the release version a caller was given.
//! 2. `fetch`: download the asset, its `.sig` and its `.bundle.json`.
//! 3. `sigstore_verify`: check them against the signing workflow.
//! 4. `node`: parse a node release's `published-mrtds.json` and match quotes.
//!
//! Spec: [What a node trusts its KMS on](https://calimero-network.github.io/core/protocol/tee-attestation/#what-a-node-trusts-its-kms-on),
//! [What the verifier checks](https://calimero-network.github.io/core/protocol/tee-attestation/#what-the-verifier-checks).
//! Crate guide: [`crates/tee-release/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/tee-release/AGENTS.md).

mod fetch;
mod node;
mod sigstore_verify;
mod version;

pub use fetch::{
    fetch_verified_asset, fetch_verified_asset_if_published, ReleaseUnreachable, CONNECT_TIMEOUT,
    MERO_TEE_RELEASE_BASE,
};
pub use node::{
    fetch_node_release, firmware_pairs, is_accepted_tcb_list, pair_list, FirmwarePair, NodeRelease,
    ProfileMeasurements, NODE_RELEASE_TAG_PREFIX, PUBLISHED_MRTDS_ASSET,
};
pub use sigstore_verify::{WorkflowIdentity, KMS_RELEASE_IDENTITY};
pub use version::{compare_release_versions, normalize_release_version};
