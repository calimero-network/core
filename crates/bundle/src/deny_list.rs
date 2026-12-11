//! The signed deny-list: release versions a publisher never promoted, which no node may install
//! or newly run.
//!
//! A release is signed once and published to the staging registry; a version that never
//! reaches production is yanked there and added to its signer's deny-list. The registry serves
//! every signer's list at `GET /api/deny-list` exactly as signed, so the registry cannot strip an
//! entry: the list is signed, and a node keeps the highest sequence it accepted from each signer
//! and refuses an older one.
//!
//! Document (one per signer), as the registry checks it ([app-registry#506](https://github.com/calimero-network/app-registry/pull/506))
//! and the apps repository signs it ([apps#1138](https://github.com/calimero-network/apps/pull/1138)):
//!
//! ```json
//! {
//!   "kind": "calimero.registry.deny-list",
//!   "schema": 1,
//!   "signerId": "did:key:z6Mk...",
//!   "sequence": 3,
//!   "entries": [{ "package": "com.calimero.chat", "version": "3.1.2", "reason": "never promoted" }],
//!   "signature": { "algorithm": "ed25519", "publicKey": "<b64url>", "signature": "<b64url>" }
//! }
//! ```
//!
//! The signature is Ed25519 over `sha256(DENY_LIST_SIGNING_DOMAIN || RFC 8785 canonical JSON of
//! the document without `signature` and `_`-prefixed keys)`: a manifest's construction under its
//! own domain tag, so a manifest signature never stands in for a list and the other way round.

use std::collections::BTreeSet;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use eyre::{bail, ensure, eyre, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::signature::{
    canonicalize_manifest, decode_public_key, decode_signature, derive_signer_id_did_key,
    verify_ed25519,
};

/// Prefixed to the canonical bytes before signing; the registry's and the apps repo's tag.
pub const DENY_LIST_SIGNING_DOMAIN: &[u8] = b"calimero.registry.deny-list.v1\0";

/// The document's `kind`.
pub const DENY_LIST_KIND: &str = "calimero.registry.deny-list";

/// The one `schema` a node reads; a later one is refused rather than read as this one.
pub const DENY_LIST_SCHEMA: u64 = 1;

/// The most entries a list may carry, as the registry bounds it.
pub const MAX_DENY_LIST_ENTRIES: usize = 10_000;

/// One denied release. An unknown field is refused: a later shape comes with a later schema.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DenyEntry {
    pub package: String,
    pub version: String,
    /// Why, for the refusal a node answers; optional in the format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A deny-list whose signature verified: what a node keeps of it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DenyList {
    /// The did:key of the key that signed it, checked against the signature.
    pub signer_id: String,
    pub sequence: u64,
    pub entries: Vec<DenyEntry>,
}

impl DenyList {
    /// The entry denying `package@version`, if any.
    #[must_use]
    pub fn denies(&self, package: &str, version: &str) -> Option<&DenyEntry> {
        self.entries
            .iter()
            .find(|e| e.package == package && e.version == version)
    }
}

/// The document as signed, for its shape; the signature is checked over the raw JSON. An
/// unknown field is refused, besides the unsigned `_` ones the format strips.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    kind: String,
    schema: u64,
    signer_id: String,
    sequence: u64,
    entries: Vec<DenyEntry>,
    /// Read by [`verify_deny_list`] field by field.
    #[serde(rename = "signature")]
    _signature: serde_json::Value,
}

/// The digest Ed25519 signs: `sha256(DENY_LIST_SIGNING_DOMAIN || canonical document)`.
fn signing_payload(doc: &serde_json::Value) -> Result<[u8; 32]> {
    // The same view a manifest signs: without `signature` and `_` keys.
    let canonical = canonicalize_manifest(doc)?;
    let mut hasher = Sha256::new();
    hasher.update(DENY_LIST_SIGNING_DOMAIN);
    hasher.update(&canonical);
    Ok(hasher.finalize().into())
}

/// Verifies a signed deny-list document on its own: its shape, its Ed25519 signature, and that
/// `signerId` is the signing key's did:key. Whether that signer is trusted, and whether the
/// sequence moves forward, is the caller's to judge.
pub fn verify_deny_list(doc: &serde_json::Value) -> Result<DenyList> {
    let mut shape = doc.clone();
    if let Some(obj) = shape.as_object_mut() {
        obj.retain(|k, _| !k.starts_with('_'));
    }
    let parsed: Document =
        serde_json::from_value(shape).map_err(|e| eyre!("not a deny-list document: {e}"))?;
    ensure!(
        parsed.kind == DENY_LIST_KIND,
        "deny-list kind is '{}', expected '{DENY_LIST_KIND}'",
        parsed.kind
    );
    ensure!(
        parsed.schema == DENY_LIST_SCHEMA,
        "deny-list schema {} is not {DENY_LIST_SCHEMA}",
        parsed.schema
    );
    ensure!(
        parsed.sequence >= 1,
        "deny-list sequence must be at least 1"
    );
    ensure!(
        parsed.entries.len() <= MAX_DENY_LIST_ENTRIES,
        "a deny-list holds at most {MAX_DENY_LIST_ENTRIES} entries"
    );
    let mut seen = BTreeSet::new();
    for e in &parsed.entries {
        ensure!(
            seen.insert((&e.package, &e.version)),
            "duplicate deny-list entry {}@{}",
            e.package,
            e.version
        );
    }

    let signature = doc
        .get("signature")
        .ok_or_else(|| eyre!("deny-list is missing its signature"))?;
    let field = |name: &str| {
        signature
            .get(name)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| eyre!("deny-list signature is missing '{name}'"))
    };
    let algorithm = field("algorithm")?;
    ensure!(
        algorithm == "ed25519",
        "unsupported deny-list signature algorithm '{algorithm}'"
    );
    let public_key = decode_public_key(field("publicKey")?)?;
    let signature = decode_signature(field("signature")?)?;
    let signer_id = derive_signer_id_did_key(&public_key);
    if parsed.signer_id != signer_id {
        bail!(
            "deny-list signerId '{}' is not its signing key's ({signer_id})",
            parsed.signer_id
        );
    }
    verify_ed25519(&signature, &public_key, &signing_payload(doc)?)?;

    Ok(DenyList {
        signer_id,
        sequence: parsed.sequence,
        entries: parsed.entries,
    })
}

/// Signs `sequence` and `entries` as a deny-list document with `signing_key`, as the apps
/// repo's `scripts/deny-list.mjs sign` does.
pub fn sign_deny_list(
    sequence: u64,
    entries: &[DenyEntry],
    signing_key: &ed25519_dalek::SigningKey,
) -> Result<serde_json::Value> {
    use ed25519_dalek::Signer;

    let public_key = signing_key.verifying_key();
    let mut doc = serde_json::json!({
        "kind": DENY_LIST_KIND,
        "schema": DENY_LIST_SCHEMA,
        "signerId": derive_signer_id_did_key(public_key.as_bytes()),
        "sequence": sequence,
        "entries": entries,
    });
    let signature = signing_key.sign(&signing_payload(&doc)?);
    doc["signature"] = serde_json::json!({
        "algorithm": "ed25519",
        "publicKey": URL_SAFE_NO_PAD.encode(public_key.as_bytes()),
        "signature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
    });
    Ok(doc)
}

#[cfg(test)]
mod tests;
