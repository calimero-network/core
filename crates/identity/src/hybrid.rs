//! The hybrid signature `ed25519+ml-dsa-65`: one 32-byte secret `S` makes an
//! Ed25519 key (seed `S`) and an ML-DSA-65 key (seed
//! `HKDF-SHA256(salt = "calimero.hybrid-signature.v1", ikm = S, info = "ml-dsa-65")`);
//! the public key is both halves (32 + 1952 bytes), a signature both
//! signatures over the same message (64 + 3309 bytes), and a verifier requires
//! both.
//!
//! Spec: [Hybrid signature](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65).
//! The cross-language vector every implementation repeats is
//! `crates/identity/tests/fixtures/hybrid-signature-v1.json`.

use aws_lc_rs::signature::{
    KeyPair as _, PqdsaKeyPair, UnparsedPublicKey as PqUnparsed, ML_DSA_65, ML_DSA_65_SIGNING,
};
use ring::hkdf::{Salt, HKDF_SHA256};
use ring::signature::{Ed25519KeyPair, KeyPair as _, UnparsedPublicKey, ED25519};

use crate::Error;

/// The scheme's name, as a document or a header names it.
pub const SCHEME: &str = "ed25519+ml-dsa-65";

/// HKDF's salt for the ML-DSA-65 seed.
const SEED_SALT: &[u8] = b"calimero.hybrid-signature.v1";

/// HKDF's info for the ML-DSA-65 seed.
const SEED_INFO: &[u8] = b"ml-dsa-65";

/// An Ed25519 public key's length.
pub const ED25519_PUBLIC_KEY_BYTES: usize = 32;

/// An Ed25519 signature's length.
pub const ED25519_SIGNATURE_BYTES: usize = 64;

/// An ML-DSA-65 public key's length (FIPS 204).
pub const ML_DSA_65_PUBLIC_KEY_BYTES: usize = 1952;

/// An ML-DSA-65 signature's length (FIPS 204).
pub const ML_DSA_65_SIGNATURE_BYTES: usize = 3309;

/// A hybrid public key's length: Ed25519's, then ML-DSA-65's.
pub const PUBLIC_KEY_BYTES: usize = ED25519_PUBLIC_KEY_BYTES + ML_DSA_65_PUBLIC_KEY_BYTES;

/// A hybrid signature's length: Ed25519's, then ML-DSA-65's.
pub const SIGNATURE_BYTES: usize = ED25519_SIGNATURE_BYTES + ML_DSA_65_SIGNATURE_BYTES;

/// The ML-DSA-65 seed (FIPS 204's ξ) that `secret` makes.
#[must_use]
pub fn ml_dsa_seed(secret: &[u8; 32]) -> [u8; 32] {
    let mut out = [0; 32];
    // SAFETY: HKDF-SHA256 expands to 32 bytes (one block), well under its 255-block bound.
    Salt::new(HKDF_SHA256, SEED_SALT)
        .extract(secret)
        .expand(&[SEED_INFO], HKDF_SHA256)
        .and_then(|okm| okm.fill(&mut out))
        .expect("HKDF-SHA256 expands 32 bytes");
    out
}

/// Both halves of a hybrid key, made from one secret.
pub struct HybridKeyPair {
    ed25519: Ed25519KeyPair,
    ml_dsa: PqdsaKeyPair,
    public: HybridPublicKey,
}

impl std::fmt::Debug for HybridKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridKeyPair")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}

impl HybridKeyPair {
    /// The key pair `secret` (`S`) makes: its Ed25519 half is the Ed25519 key
    /// whose seed is `secret`, so a key that signed Ed25519 alone keeps its
    /// public key.
    #[must_use]
    pub fn from_seed(secret: &[u8; 32]) -> Self {
        // SAFETY: any 32 bytes are an Ed25519 seed.
        let ed25519 = Ed25519KeyPair::from_seed_unchecked(secret).expect("a 32-byte seed");
        // SAFETY: ML-DSA-65 takes any 32-byte seed.
        let ml_dsa = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &ml_dsa_seed(secret))
            .expect("a 32-byte ML-DSA-65 seed");
        let mut public = Vec::with_capacity(PUBLIC_KEY_BYTES);
        public.extend_from_slice(ed25519.public_key().as_ref());
        public.extend_from_slice(ml_dsa.public_key().as_ref());
        // SAFETY: both halves have their fixed lengths.
        let public = HybridPublicKey::from_bytes(&public).expect("a hybrid key's length");
        Self {
            ed25519,
            ml_dsa,
            public,
        }
    }

    /// The public key: Ed25519's 32 bytes, then ML-DSA-65's 1952.
    #[must_use]
    pub fn public_key(&self) -> &HybridPublicKey {
        &self.public
    }

    /// The Ed25519 half's signature over `message` alone.
    #[must_use]
    pub fn sign_ed25519(&self, message: &[u8]) -> [u8; ED25519_SIGNATURE_BYTES] {
        // SAFETY: an Ed25519 signature is 64 bytes.
        self.ed25519
            .sign(message)
            .as_ref()
            .try_into()
            .expect("64 bytes")
    }

    /// Both halves' signatures over `message`: Ed25519's 64 bytes, then
    /// ML-DSA-65's 3309 (hedged, so two signatures of one message differ).
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        let mut out = vec![0; SIGNATURE_BYTES];
        out[..ED25519_SIGNATURE_BYTES].copy_from_slice(&self.sign_ed25519(message));
        // SAFETY: the buffer is ML-DSA-65's signature length, and signing with
        // a key aws-lc made does not fail.
        let _len = self
            .ml_dsa
            .sign(message, &mut out[ED25519_SIGNATURE_BYTES..])
            .expect("ML-DSA-65 signs");
        out
    }
}

/// A hybrid public key: Ed25519's 32 bytes, then ML-DSA-65's 1952.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct HybridPublicKey(Box<[u8]>);

impl std::fmt::Debug for HybridPublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HybridPublicKey({}…)", crate::b64url(&self.0[..8]))
    }
}

impl HybridPublicKey {
    /// A key from its [`PUBLIC_KEY_BYTES`] bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() != PUBLIC_KEY_BYTES {
            return Err(Error::Malformed("hybrid public key"));
        }
        Ok(Self(bytes.into()))
    }

    /// The key's bytes, both halves.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The Ed25519 half.
    #[must_use]
    pub fn ed25519(&self) -> [u8; ED25519_PUBLIC_KEY_BYTES] {
        // SAFETY: the length is checked when the key is made.
        self.0[..ED25519_PUBLIC_KEY_BYTES]
            .try_into()
            .expect("32 bytes")
    }

    /// The ML-DSA-65 half.
    #[must_use]
    pub fn ml_dsa(&self) -> &[u8] {
        &self.0[ED25519_PUBLIC_KEY_BYTES..]
    }

    /// Whether `signature` is both halves' signature over `message`: each
    /// half must verify; there is no "either".
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> Result<(), Error> {
        if signature.len() != SIGNATURE_BYTES {
            return Err(Error::Malformed("hybrid signature"));
        }
        let (ed, ml) = signature.split_at(ED25519_SIGNATURE_BYTES);
        UnparsedPublicKey::new(&ED25519, &self.0[..ED25519_PUBLIC_KEY_BYTES])
            .verify(message, ed)
            .map_err(|_| Error::BadSignature)?;
        PqUnparsed::new(&ML_DSA_65, self.ml_dsa())
            .verify(message, ml)
            .map_err(|_| Error::BadSignature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hybrid_signature_needs_both_halves() {
        let pair = HybridKeyPair::from_seed(&[3; 32]);
        let public = pair.public_key();
        assert_eq!(public.as_bytes().len(), PUBLIC_KEY_BYTES);
        let sig = pair.sign(b"m");
        assert_eq!(sig.len(), SIGNATURE_BYTES);
        assert_eq!(public.verify(b"m", &sig), Ok(()));
        assert_eq!(public.verify(b"n", &sig), Err(Error::BadSignature));
        // Either half alone, the other spoiled, does not verify.
        for at in [0, ED25519_SIGNATURE_BYTES + 5] {
            let mut bad = sig.clone();
            bad[at] ^= 1;
            assert_eq!(public.verify(b"m", &bad), Err(Error::BadSignature), "{at}");
        }
        // One key's Ed25519 half beside another's ML-DSA half is not a signature.
        let other = HybridKeyPair::from_seed(&[4; 32]).sign(b"m");
        let mixed = [
            &sig[..ED25519_SIGNATURE_BYTES],
            &other[ED25519_SIGNATURE_BYTES..],
        ]
        .concat();
        assert_eq!(public.verify(b"m", &mixed), Err(Error::BadSignature));
        assert_eq!(
            public.verify(b"m", &sig[..ED25519_SIGNATURE_BYTES]),
            Err(Error::Malformed("hybrid signature"))
        );
        let ed25519 = ring::signature::Ed25519KeyPair::from_seed_unchecked(&[3; 32]).unwrap();
        assert_eq!(
            public.ed25519().as_slice(),
            ring::signature::KeyPair::public_key(&ed25519).as_ref()
        );
    }
}
