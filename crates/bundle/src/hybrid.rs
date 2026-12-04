//! The hybrid signature `ed25519+ml-dsa-65` a publisher adds beside its Ed25519
//! manifest signature: one 32-byte seed `S` (the publisher's Ed25519 seed) makes
//! both keys, and a verifier requires both halves.
//!
//! This crate is published and so carries its own copy of the primitive; it
//! repeats the cross-language vector `crates/identity/tests/fixtures/hybrid-signature-v1.json`
//! (`the_shared_vector_verifies`), so it cannot drift from `calimero_identity::hybrid`.
//!
//! Spec: [Hybrid publisher signatures](https://calimero-network.github.io/core/protocol/applications/#hybrid-publisher-signatures),
//! [Hybrid signature](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65).

use aws_lc_rs::hkdf::{Salt, HKDF_SHA256};
use aws_lc_rs::signature::{UnparsedPublicKey, ML_DSA_65};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use eyre::{ensure, Context, Result};
use ml_dsa::{ExpandedSigningKey, MlDsa65};

/// The scheme's name, the `algorithm` of a manifest's `signature.hybrid`.
pub const HYBRID_ALGORITHM: &str = "ed25519+ml-dsa-65";

/// HKDF's salt for the ML-DSA-65 seed.
const SEED_SALT: &[u8] = b"calimero.hybrid-signature.v1";

/// HKDF's info for the ML-DSA-65 seed.
const SEED_INFO: &[u8] = b"ml-dsa-65";

/// An Ed25519 public key's length, the first part of a hybrid key.
const ED25519_PUBLIC_KEY_BYTES: usize = 32;

/// An Ed25519 signature's length, the first part of a hybrid signature.
const ED25519_SIGNATURE_BYTES: usize = 64;

/// A hybrid public key's length: Ed25519's 32 bytes, then ML-DSA-65's 1952.
pub const HYBRID_PUBLIC_KEY_BYTES: usize = ED25519_PUBLIC_KEY_BYTES + 1952;

/// A hybrid signature's length: Ed25519's 64 bytes, then ML-DSA-65's 3309.
pub const HYBRID_SIGNATURE_BYTES: usize = ED25519_SIGNATURE_BYTES + 3309;

/// The ML-DSA-65 seed (FIPS 204's ξ) that `seed` makes:
/// `HKDF-SHA256(salt = "calimero.hybrid-signature.v1", ikm = seed, info = "ml-dsa-65", L = 32)`.
fn ml_dsa_seed(seed: &[u8; 32]) -> [u8; 32] {
    let mut out = [0; 32];
    // SAFETY: HKDF-SHA256 expands 32 bytes (one block), well under its 255-block bound.
    Salt::new(HKDF_SHA256, SEED_SALT)
        .extract(seed)
        .expand(&[SEED_INFO], HKDF_SHA256)
        .and_then(|okm| okm.fill(&mut out))
        .expect("HKDF-SHA256 expands 32 bytes");
    out
}

/// Both halves of the publisher key `seed` makes.
///
/// The ML-DSA-65 half signs with FIPS 204's deterministic variant (RustCrypto's
/// `ml-dsa`; aws-lc-rs signs only hedged), so a release signed again is the same
/// bytes and installing it again is not "other contents", as with Ed25519 alone.
/// Verification stays on aws-lc-rs.
pub(crate) struct HybridSigner {
    ed25519: SigningKey,
    ml_dsa: ExpandedSigningKey<MlDsa65>,
}

impl HybridSigner {
    pub(crate) fn from_seed(seed: &[u8; 32]) -> Self {
        let ml_dsa = ExpandedSigningKey::<MlDsa65>::from_seed(&ml_dsa_seed(seed).into());
        Self {
            ed25519: SigningKey::from_bytes(seed),
            ml_dsa,
        }
    }

    /// Ed25519's public key, then ML-DSA-65's.
    pub(crate) fn public_key(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HYBRID_PUBLIC_KEY_BYTES);
        out.extend_from_slice(self.ed25519.verifying_key().as_bytes());
        out.extend_from_slice(&self.ml_dsa.verifying_key().encode());
        out
    }

    /// Both halves' signatures over `message`, the ML-DSA half deterministic (pure
    /// ML-DSA, empty context, as aws-lc-rs verifies).
    pub(crate) fn sign(&self, message: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(HYBRID_SIGNATURE_BYTES);
        out.extend_from_slice(&self.ed25519.sign(message).to_bytes());
        // SAFETY: the context is empty (at most 255 bytes is the bound), and FIPS 204's
        // rejection loop ends for every message with overwhelming probability.
        let ml_dsa = self
            .ml_dsa
            .sign_deterministic(message, &[])
            .expect("ML-DSA-65 signs");
        out.extend_from_slice(&ml_dsa.encode());
        out
    }
}

/// The hybrid public key (Ed25519's 32 bytes, then ML-DSA-65's 1952) a publisher's
/// 32-byte Ed25519 seed makes.
#[must_use]
pub fn hybrid_public_key(seed: &[u8; 32]) -> Vec<u8> {
    HybridSigner::from_seed(seed).public_key()
}

/// The Ed25519 half of a hybrid public key.
///
/// # Errors
/// Not [`HYBRID_PUBLIC_KEY_BYTES`] long.
pub fn hybrid_ed25519_half(public_key: &[u8]) -> Result<[u8; 32]> {
    ensure!(
        public_key.len() == HYBRID_PUBLIC_KEY_BYTES,
        "invalid hybrid public key length: expected {HYBRID_PUBLIC_KEY_BYTES} bytes, got {}",
        public_key.len()
    );
    let mut out = [0; 32];
    out.copy_from_slice(&public_key[..ED25519_PUBLIC_KEY_BYTES]);
    Ok(out)
}

/// Check that both halves of `signature` verify over `message` under `public_key`;
/// the Ed25519 half as strictly as a manifest's Ed25519 signature.
///
/// # Errors
/// A key or signature of the wrong length, or either half not verifying.
pub fn verify_hybrid(public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<()> {
    let ed_public = hybrid_ed25519_half(public_key)?;
    ensure!(
        signature.len() == HYBRID_SIGNATURE_BYTES,
        "invalid hybrid signature length: expected {HYBRID_SIGNATURE_BYTES} bytes, got {}",
        signature.len()
    );
    let (ed_sig, ml_sig) = signature.split_at(ED25519_SIGNATURE_BYTES);
    let ed_sig = Signature::from_slice(ed_sig).context("invalid Ed25519 half")?;
    VerifyingKey::from_bytes(&ed_public)
        .context("invalid Ed25519 half of the hybrid key")?
        .verify_strict(message, &ed_sig)
        .context("the hybrid signature's Ed25519 half does not verify")?;
    UnparsedPublicKey::new(&ML_DSA_65, &public_key[ED25519_PUBLIC_KEY_BYTES..])
        .verify(message, ml_sig)
        .map_err(|_| eyre::eyre!("the hybrid signature's ML-DSA-65 half does not verify"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The vector every implementation repeats (`crates/identity/tests/fixtures/hybrid-signature-v1.json`):
    /// its seed makes its public key here too, and its signature verifies.
    #[test]
    fn the_shared_vector_verifies() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../identity/tests/fixtures/hybrid-signature-v1.json"
        );
        let vector: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let hex = |k: &str| hex::decode(vector[k].as_str().unwrap()).unwrap();
        let seed: [u8; 32] = hex("secret").try_into().unwrap();
        assert_eq!(ml_dsa_seed(&seed).to_vec(), hex("mlDsaSeed"));
        let public = hex("publicKey");
        assert_eq!(hybrid_public_key(&seed), public);
        verify_hybrid(&public, &hex("message"), &hex("signature")).unwrap();
    }

    /// A release signed again is the same bytes, so installing it again is not "other
    /// contents": the ML-DSA half is FIPS 204's deterministic variant, as Ed25519 is.
    #[test]
    fn signing_again_gives_the_same_signature() {
        let signer = HybridSigner::from_seed(&[3; 32]);
        assert_eq!(
            signer.sign(b"m"),
            HybridSigner::from_seed(&[3; 32]).sign(b"m")
        );
    }

    #[test]
    fn both_halves_must_verify() {
        let signer = HybridSigner::from_seed(&[3; 32]);
        let public = signer.public_key();
        let sig = signer.sign(b"m");
        verify_hybrid(&public, b"m", &sig).unwrap();
        assert!(verify_hybrid(&public, b"n", &sig).is_err());
        for at in [0, ED25519_SIGNATURE_BYTES + 5] {
            let mut bad = sig.clone();
            bad[at] ^= 1;
            assert!(verify_hybrid(&public, b"m", &bad).is_err(), "{at}");
        }
        assert!(verify_hybrid(&public, b"m", &sig[..ED25519_SIGNATURE_BYTES]).is_err());
        // The Ed25519 half is the publisher's Ed25519 key.
        assert_eq!(
            hybrid_ed25519_half(&public).unwrap(),
            *SigningKey::from_bytes(&[3; 32]).verifying_key().as_bytes()
        );
    }
}
