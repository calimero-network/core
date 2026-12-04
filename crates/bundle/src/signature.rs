//! Manifest signature helpers: JCS canonicalization, domain-tagged signing payload,
//! Ed25519 verification and did:key signerId derivation, and the hybrid
//! (`ed25519+ml-dsa-65`) signature every manifest carries beside the Ed25519 one.
//!
//! Spec: [Hybrid publisher signatures](https://calimero-network.github.io/core/protocol/applications/#hybrid-publisher-signatures).

use std::sync::LazyLock;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use eyre::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};

use crate::hybrid::{
    hybrid_ed25519_half, verify_hybrid, HybridSigner, HYBRID_ALGORITHM, HYBRID_PUBLIC_KEY_BYTES,
    HYBRID_SIGNATURE_BYTES,
};

/// Multicodec indicator for ed25519-pub (0xed01, varint encoded).
const ED25519_PUB_MULTICODEC: [u8; 2] = [0xed, 0x01];
/// The length of every Ed25519 did:key: the multicodec's first byte fixes its base58 length.
static DID_KEY_LEN: LazyLock<usize> = LazyLock::new(|| derive_signer_id_did_key(&[0; 32]).len());

/// The one signature algorithm a manifest may name.
const SIGNATURE_ALGORITHM: &str = "ed25519";

/// signerId of the public development key (`meroctl app sign --dev`, `app pack` without `--key`).
/// Anyone can sign as it, so a production node refuses packages it signed.
pub const DEV_SIGNER_ID: &str = "did:key:z6MknF3p5L5FDHJQ7FREUapuX4Wmp4MtF6WrHYaXS2B3eZQd";

/// What a verified signature establishes.
#[derive(Debug, Clone)]
pub struct ManifestVerification {
    /// The derived signerId (did:key format).
    pub signer_id: String,
    /// The bundle hash (SHA-256 of canonical manifest bytes).
    pub bundle_hash: [u8; 32],
    /// The hybrid public key (base64url, 1984 bytes) whose `signature.hybrid` verified.
    pub hybrid_key: String,
}

/// A manifest whose signature carries no `signature.hybrid` (Ed25519 alone, as a signer
/// before hybrid signatures wrote it): refused whatever the signer, and a node answers it
/// `403 HYBRID_SIGNATURE_REQUIRED`
/// ([Hybrid publisher signatures](https://calimero-network.github.io/core/protocol/applications/#hybrid-publisher-signatures)).
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error(
    "the manifest carries no hybrid (ed25519+ml-dsa-65) signature; sign it again with \
     `meroctl app sign` of 1.0.0-rc.41 or later"
)]
pub struct HybridSignatureRequired;

/// did:key of an Ed25519 key: base58btc ('z' multibase) of the 0xed01 multicodec prefix and the
/// 32 key bytes.
pub fn derive_signer_id_did_key(pubkey: &[u8; 32]) -> String {
    let mut multicodec_key = Vec::with_capacity(2 + 32);
    multicodec_key.extend_from_slice(&ED25519_PUB_MULTICODEC);
    multicodec_key.extend_from_slice(pubkey);

    let encoded = bs58::encode(&multicodec_key).into_string();

    format!("did:key:z{encoded}")
}

/// Whether `id` is the did:key of an Ed25519 key, spelled as [`derive_signer_id_did_key`]
/// spells it.
#[must_use]
pub fn is_signer_id_did_key(id: &str) -> bool {
    if id.len() != *DID_KEY_LEN {
        return false;
    }
    let Some(encoded) = id.strip_prefix("did:key:z") else {
        return false;
    };
    let Ok(bytes) = bs58::decode(encoded).into_vec() else {
        return false;
    };
    bytes
        .strip_prefix(&ED25519_PUB_MULTICODEC)
        .and_then(|key| <[u8; 32]>::try_from(key).ok())
        .is_some_and(|key| derive_signer_id_did_key(&key) == id)
}

/// RFC 8785 canonical bytes of the manifest without `signature` and `_`-prefixed fields.
pub fn canonicalize_manifest(manifest_json: &serde_json::Value) -> Result<Vec<u8>> {
    let mut signing_view = manifest_json.clone();
    if let Some(obj) = signing_view.as_object_mut() {
        obj.remove("signature");
        // Unsigned `_` fields (e.g. _binary, _overwrite) are stripped so a field that is signed but
        // ignored at processing time cannot be used for signature confusion or replay.
        obj.retain(|k, _| !k.starts_with('_'));
    }

    let canonical_bytes = serde_json_canonicalizer::to_vec(&signing_view)
        .context("failed to canonicalize manifest JSON")?;

    Ok(canonical_bytes)
}

/// `bundleHash = sha256(canonical_manifest_bytes)`.
pub fn compute_bundle_hash(canonical_bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(canonical_bytes).into()
}

/// Prefixed to the canonical bytes before signing so a manifest signature cannot be replayed
/// as a signature over another message; bump the version when the signed bytes change.
pub const MANIFEST_SIGNING_DOMAIN: &[u8] = b"calimero.bundle.manifest.v1\0";

/// `sha256(MANIFEST_SIGNING_DOMAIN || canonical_bytes)`, the digest Ed25519 signs.
/// The bundle hash stays plain SHA-256 so a bundle's identity does not depend on the tag.
pub fn compute_signing_payload(canonical_bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(MANIFEST_SIGNING_DOMAIN);
    hasher.update(canonical_bytes);
    hasher.finalize().into()
}

/// The hybrid signature's domain: `MANIFEST_SIGNING_DOMAIN` with its version raised, so
/// neither half of a hybrid signature is an Ed25519 manifest signature.
pub const MANIFEST_HYBRID_SIGNING_DOMAIN: &[u8] = b"calimero.bundle.manifest.v2\0";

/// `sha256(MANIFEST_HYBRID_SIGNING_DOMAIN || canonical_bytes)`, the digest both halves of a
/// manifest's hybrid signature sign.
pub fn compute_hybrid_signing_payload(canonical_bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(MANIFEST_HYBRID_SIGNING_DOMAIN);
    hasher.update(canonical_bytes);
    hasher.finalize().into()
}

/// Decodes a base64url (no padding) encoded Ed25519 public key.
pub fn decode_public_key(encoded: &str) -> Result<[u8; 32]> {
    decode_fixed(encoded, "public key")
}

/// Decodes a base64url (no padding) encoded Ed25519 signature.
pub fn decode_signature(encoded: &str) -> Result<[u8; 64]> {
    decode_fixed(encoded, "signature")
}

/// Decodes base64url (no padding) into exactly `N` bytes; `what` names it in the error.
fn decode_fixed<const N: usize>(encoded: &str, what: &str) -> Result<[u8; N]> {
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .with_context(|| format!("invalid base64url encoding for {what}"))?;
    let len = bytes.len();
    bytes
        .try_into()
        .map_err(|_| eyre::eyre!("invalid {what} length: expected {N} bytes, got {len}"))
}

/// Checks a strict Ed25519 signature: small-order keys and non-canonical signatures are
/// refused too.
pub fn verify_ed25519(
    signature_bytes: &[u8; 64],
    public_key_bytes: &[u8; 32],
    message: &[u8],
) -> Result<()> {
    let verifying_key =
        VerifyingKey::from_bytes(public_key_bytes).context("invalid Ed25519 public key")?;

    let signature = Signature::from_bytes(signature_bytes);

    // Strict verification also refuses small-order keys and non-canonical signatures.
    verifying_key
        .verify_strict(message, &signature)
        .context("Ed25519 signature verification failed")?;

    Ok(())
}

/// Verifies both signatures, the Ed25519 one and `signature.hybrid` (refused
/// [`HybridSignatureRequired`] when absent), and that the manifest's signerId is the
/// did:key of the signing key.
pub fn verify_manifest_signature(
    manifest_json: &serde_json::Value,
) -> Result<ManifestVerification> {
    let signature = manifest_json
        .get("signature")
        .ok_or_else(|| eyre::eyre!("manifest is missing required 'signature' field"))?;
    let field = |name: &str| {
        signature
            .get(name)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| eyre::eyre!("signature missing '{name}' field"))
    };

    // Case-sensitive on purpose: rejecting "ED25519" avoids bypasses if another path
    // normalizes the string.
    let algorithm = field("algorithm")?;
    ensure!(
        algorithm == SIGNATURE_ALGORITHM,
        "unsupported signature algorithm: '{algorithm}', expected '{SIGNATURE_ALGORITHM}'"
    );
    let public_key = decode_public_key(field("publicKey")?)?;
    let signature = decode_signature(field("signature")?)?;

    let canonical_bytes = canonicalize_manifest(manifest_json)?;
    verify_ed25519(
        &signature,
        &public_key,
        &compute_signing_payload(&canonical_bytes),
    )?;

    // A signed bundle must declare the signerId its key derives to.
    let signer_id = derive_signer_id_did_key(&public_key);
    let declared = manifest_json
        .get("signerId")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| eyre::eyre!("bundle manifest is missing required signerId field"))?;
    if declared != signer_id {
        bail!(
            "signerId mismatch: manifest declares '{declared}' but signature public key derives to '{signer_id}'"
        );
    }

    let Some(hybrid) = manifest_json["signature"].get("hybrid") else {
        return Err(HybridSignatureRequired.into());
    };
    let hybrid_key = verify_hybrid_part(hybrid, &public_key, &canonical_bytes)?;

    Ok(ManifestVerification {
        signer_id,
        bundle_hash: compute_bundle_hash(&canonical_bytes),
        hybrid_key,
    })
}

/// Unpadded base64url of exactly `bytes` bytes.
fn decode_exact(encoded: &str, bytes: usize, what: &str) -> Result<Vec<u8>> {
    // Bounded before decoding: base64url of `bytes` is at most this many characters.
    ensure!(
        encoded.len() <= bytes.div_ceil(3) * 4,
        "invalid {what} length"
    );
    let decoded = URL_SAFE_NO_PAD
        .decode(encoded)
        .with_context(|| format!("invalid base64url encoding for {what}"))?;
    ensure!(
        decoded.len() == bytes,
        "invalid {what} length: expected {bytes} bytes, got {}",
        decoded.len()
    );
    Ok(decoded)
}

/// A manifest's `signature.hybrid`: `ed25519+ml-dsa-65`, a key whose Ed25519 half is the
/// manifest's Ed25519 key, both halves verifying over [`compute_hybrid_signing_payload`].
/// Answers the key, base64url.
fn verify_hybrid_part(
    hybrid: &serde_json::Value,
    ed25519_public_key: &[u8; 32],
    canonical_bytes: &[u8],
) -> Result<String> {
    let field = |name: &str| {
        hybrid
            .get(name)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| eyre::eyre!("hybrid signature missing '{name}' field"))
    };
    let algorithm = field("algorithm")?;
    ensure!(
        algorithm == HYBRID_ALGORITHM,
        "unsupported hybrid signature algorithm: '{algorithm}', expected '{HYBRID_ALGORITHM}'"
    );
    let public_key = decode_exact(
        field("publicKey")?,
        HYBRID_PUBLIC_KEY_BYTES,
        "hybrid public key",
    )?;
    let signature = decode_exact(
        field("signature")?,
        HYBRID_SIGNATURE_BYTES,
        "hybrid signature",
    )?;
    ensure!(
        hybrid_ed25519_half(&public_key)? == *ed25519_public_key,
        "the hybrid key's Ed25519 half is not the manifest's signing key"
    );
    verify_hybrid(
        &public_key,
        &compute_hybrid_signing_payload(canonical_bytes),
        &signature,
    )?;
    Ok(URL_SAFE_NO_PAD.encode(&public_key))
}

/// Formats a bundle hash as a lowercase hex string.
pub fn format_bundle_hash(hash: &[u8; 32]) -> String {
    hex::encode(hash)
}

/// Signs the manifest in place, Ed25519 and hybrid (`signature.hybrid`, from the same
/// seed), and returns the signerId. Any `signerId` already there is overwritten with the
/// key's, as `meroctl app sign` does.
pub fn sign_manifest_json(
    manifest_json: &mut serde_json::Value,
    signing_key: &ed25519_dalek::SigningKey,
) -> Result<String> {
    let Some(manifest) = manifest_json.as_object_mut() else {
        bail!("a manifest is a JSON object");
    };
    let signer_id = derive_signer_id_did_key(signing_key.verifying_key().as_bytes());
    let _previous = manifest.insert("signerId".to_owned(), signer_id.clone().into());

    let canonical_bytes = canonicalize_manifest(manifest_json)?;
    manifest_json["signature"] = signature_block(signing_key, &canonical_bytes);
    Ok(signer_id)
}

/// The manifest's `signature` object over its `canonical_bytes`: `signing_key`'s Ed25519
/// signature and public key, and the hybrid signature from the same seed.
fn signature_block(
    signing_key: &ed25519_dalek::SigningKey,
    canonical_bytes: &[u8],
) -> serde_json::Value {
    let mut block = ed25519_block(signing_key, &compute_signing_payload(canonical_bytes));
    let signer = HybridSigner::from_seed(&signing_key.to_bytes());
    let signature = signer.sign(&compute_hybrid_signing_payload(canonical_bytes));
    block["hybrid"] = serde_json::json!({
        "algorithm": HYBRID_ALGORITHM,
        "publicKey": URL_SAFE_NO_PAD.encode(signer.public_key()),
        "signature": URL_SAFE_NO_PAD.encode(signature),
    });
    block
}

/// `signing_key`'s Ed25519 signature over `payload`, and its public key.
fn ed25519_block(signing_key: &ed25519_dalek::SigningKey, payload: &[u8]) -> serde_json::Value {
    use ed25519_dalek::Signer;

    serde_json::json!({
        "algorithm": SIGNATURE_ALGORITHM,
        "publicKey": URL_SAFE_NO_PAD.encode(signing_key.verifying_key().as_bytes()),
        "signature": URL_SAFE_NO_PAD.encode(signing_key.sign(payload).to_bytes()),
    })
}

#[cfg(test)]
mod tests;
