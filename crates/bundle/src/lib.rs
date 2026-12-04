//! A signed app package (`.mpk`): the manifest and its schema, RFC 8785 (JCS)
//! canonicalization, Ed25519 signatures and the `did:key` signer id, the archive and its
//! verified contents, frontends and declared secrets. Every producer (`meroctl app sign`,
//! `meroctl-sign`) and consumer (the node's install path) of a package reads it through here.
//!
//! Spec: [What a release carries](https://calimero-network.github.io/core/protocol/applications/#what-a-release-carries),
//! [Packaging & signing](https://calimero-network.github.io/core/build/packaging-signing/).
//! Crate guide: [`crates/bundle/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/bundle/AGENTS.md).
//!
//! Modules, in the order a package is read:
//!
//! - [`archive`]: the `.mpk` itself, and [`VerifiedBundle`], the only way to its bytes;
//! - `signature`: canonical bytes, hashes, Ed25519 and `did:key`;
//! - `manifest`: [`BundleManifest`] and its nested shapes;
//! - `approval`: what an approver approved of an app's declared outbound prefixes;
//! - `policy`, `url`, `uses`, [`secrets`], `frontend`: what a manifest may declare, and the
//!   rules a node enforces on it at install;
//! - [`update`]: whether moving from one release to another changes where data can go.

mod approval;
pub mod archive;
mod frontend;
#[cfg(feature = "html")]
mod html;
mod hybrid;
mod manifest;
mod policy;
pub mod secrets;
mod signature;
pub mod update;
mod url;
mod uses;

#[cfg(test)]
mod test_support;

pub use approval::{merge_approval, Approval, MAX_OUTBOUND_APPROVALS};
pub use archive::{
    extract_bundle_manifest, is_bundle_blob, validate_artifact_path, validate_path_component,
    VerifiedBundle, VerifiedContents, VerifiedWasm, MAX_ARCHIVE_BYTES,
};
pub use frontend::{
    is_connect_origin, mime_type, verify_frontend_file, BundleFrontend, FrontendError,
    FRONTEND_ROOT, MAX_FRONTEND_BYTES, MAX_FRONTEND_CONNECT,
};
#[cfg(feature = "html")]
pub use html::check_frontend_html;
pub use hybrid::{
    hybrid_ed25519_half, hybrid_public_key, verify_hybrid, HYBRID_ALGORITHM,
    HYBRID_PUBLIC_KEY_BYTES, HYBRID_SIGNATURE_BYTES,
};
pub use manifest::{
    BundleArtifact, BundleBuildInfo, BundleHandlers, BundleHybridSignature, BundleInterfaces,
    BundleLinks, BundleManifest, BundleMetadata, BundleService, BundleSignature, RemovedError,
    WasmArtifact, MAX_MANIFEST_BYTES, MAX_PIPELINES_PER_PACKAGE, MAX_PIPELINE_BYTES,
    MAX_RECIPES_PER_PACKAGE, MAX_RECIPE_BYTES, RECIPES_DIR, RECIPE_EXTENSION,
};
pub use policy::{BundleBytes, GuestPolicy, InstanceOrg, Lineage, UpgradeAuthority};
pub use secrets::{
    is_forbidden_header, is_secret_body_field, is_secret_format, is_secret_header, is_secret_name,
    is_secret_path, is_stream_text, path_covers, BundleSecret, BundleStream, SecretPlacement,
    SecretsError, FORBIDDEN_HEADERS, MAX_SECRETS, MAX_SECRET_DESCRIPTION_BYTES,
    MAX_SECRET_FIELD_BYTES, MAX_SECRET_FORMAT_BYTES, MAX_SECRET_NAME_BYTES, MAX_SECRET_PATHS,
    MAX_SECRET_PATH_BYTES, MAX_STREAM_TEXT_BYTES, SECRET_FORMAT_SLOT,
};
pub use signature::{
    canonicalize_manifest, compute_bundle_hash, compute_hybrid_signing_payload,
    compute_signing_payload, decode_public_key, decode_signature, derive_signer_id_did_key,
    format_bundle_hash, is_signer_id_did_key, sign_manifest_json, verify_ed25519,
    verify_manifest_signature, HybridSignatureRequired, ManifestVerification, DEV_SIGNER_ID,
    MANIFEST_SIGNING_DOMAIN,
};
pub use url::{is_outbound_url, is_web_url, outbound_host, MAX_OUTBOUND_URL_BYTES};
pub use uses::{
    is_use_method, is_use_name, BundleUse, UseMode, UsesError, MAX_USES, MAX_USE_FIELD_BYTES,
    MAX_USE_METHODS, MAX_USE_METHOD_BYTES, MAX_USE_NAME_BYTES,
};
