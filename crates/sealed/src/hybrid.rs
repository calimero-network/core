//! The post-quantum half of a hybrid handshake (versions [`HYBRID_VERSION`]
//! and [`HYBRID_IDENTIFIED_VERSION`]).
//!
//! The classic handshake agrees its keys with X25519 alone, so whoever records
//! it today opens the session once a quantum computer can solve X25519. The
//! hybrid handshake runs the same Noise pattern under its own prologue and
//! carries an ML-KEM-1024 exchange (FIPS 203) in its payloads:
//!
//! ```text
//! message 1 payload   the initiator's ephemeral ML-KEM-1024 encapsulation key (1568 bytes)
//! message 2 payload   session_id(16) || lifetime secs (u32 BE) || ML-KEM-1024 ciphertext (1568 bytes)
//! session keys        HKDF-SHA256(salt = Noise handshake hash,
//!                                 ikm  = Noise request key || Noise response key || ML-KEM secret,
//!                                 info = MIX_LABEL || " request" / " response")
//! ```
//!
//! Both payloads are in the Noise transcript, so the handshake hash binds the
//! ML-KEM exchange to the X25519 one. The keys stay secret while either holds:
//! X25519 against today's attacker, ML-KEM against one who recorded the
//! handshake for a quantum computer later. Authentication is still the
//! transport key's X25519, as attested, which only an attacker breaking it
//! during the handshake could forge.
//!
//! Spec: [Encryption in transit](https://calimero-network.github.io/core/protocol/encryption/#in-transit).

use aws_lc_rs::kem::{Ciphertext, DecapsulationKey, EncapsulationKey, ML_KEM_1024};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use zeroize::Zeroizing;

/// The handshake version byte of a hybrid anonymous session (Noise NK + ML-KEM-1024).
pub const HYBRID_VERSION: u8 = 4;
/// The handshake version byte of a hybrid identified session (Noise IK + ML-KEM-1024).
pub const HYBRID_IDENTIFIED_VERSION: u8 = 5;
/// The prologue of a hybrid handshake: a classic transcript never yields hybrid
/// keys, nor a hybrid one classic keys.
pub(crate) const HYBRID_PROLOGUE: &[u8] = b"calimero/sealed-http/v2+mlkem1024";
/// An ML-KEM-1024 encapsulation key.
pub(crate) const ENCAPSULATION_KEY_LEN: usize = 1568;
/// An ML-KEM-1024 ciphertext.
pub(crate) const CIPHERTEXT_LEN: usize = 1568;
const MIX_LABEL: &[u8] = b"calimero/sealed-http/hybrid-mlkem1024/v1";

/// The response header a node with the hybrid handshake puts in the head of
/// every sealed response, a comma-separated list of its post-quantum
/// capabilities. It travels under the session keys, so nobody on the path can
/// add or strip it; a client that fell back to a classic session reads it to
/// tell a node of an earlier release from a forged refusal
/// ([Downgrade protection](https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)).
pub const CAPABILITIES_HEADER: &str = "x-calimero-pq";
/// The [`CAPABILITIES_HEADER`] token of a node that answers the hybrid handshake.
pub const HANDSHAKE_CAPABILITY: &str = "handshake";

/// The initiator's ephemeral ML-KEM key pair, held for one handshake.
pub(crate) struct Initiator(DecapsulationKey);

impl Initiator {
    pub(crate) fn generate() -> Result<Self, KemError> {
        DecapsulationKey::generate(&ML_KEM_1024)
            .map(Self)
            .map_err(|_| KemError)
    }

    /// The encapsulation key, message 1's payload.
    pub(crate) fn encapsulation_key(&self) -> Result<Vec<u8>, KemError> {
        let key = self.0.encapsulation_key().map_err(|_| KemError)?;
        let bytes = key.key_bytes().map_err(|_| KemError)?;
        Ok(bytes.as_ref().to_vec())
    }

    /// The shared secret in `ciphertext`, message 2's trailing payload.
    pub(crate) fn decapsulate(&self, ciphertext: &[u8]) -> Result<Zeroizing<[u8; 32]>, KemError> {
        if ciphertext.len() != CIPHERTEXT_LEN {
            return Err(KemError);
        }
        let secret = self
            .0
            .decapsulate(Ciphertext::from(ciphertext))
            .map_err(|_| KemError)?;
        to_secret(secret.as_ref())
    }
}

/// The responder's side: a ciphertext for the initiator's `encapsulation_key`,
/// and the secret in it.
pub(crate) fn encapsulate(
    encapsulation_key: &[u8],
) -> Result<(Vec<u8>, Zeroizing<[u8; 32]>), KemError> {
    if encapsulation_key.len() != ENCAPSULATION_KEY_LEN {
        return Err(KemError);
    }
    // `new` checks the key as FIPS 203 asks (its encoding is reduced mod q).
    let key = EncapsulationKey::new(&ML_KEM_1024, encapsulation_key).map_err(|_| KemError)?;
    let (ciphertext, secret) = key.encapsulate().map_err(|_| KemError)?;
    Ok((ciphertext.as_ref().to_vec(), to_secret(secret.as_ref())?))
}

fn to_secret(bytes: &[u8]) -> Result<Zeroizing<[u8; 32]>, KemError> {
    let mut secret = Zeroizing::new([0u8; 32]);
    secret.copy_from_slice(bytes.get(..32).filter(|b| b.len() == 32).ok_or(KemError)?);
    Ok(secret)
}

struct Len32;

impl KeyType for Len32 {
    fn len(&self) -> usize {
        32
    }
}

/// The session's two keys from Noise's split and the ML-KEM secret, bound to
/// the handshake hash. Same on both sides.
pub(crate) fn mix(
    handshake_hash: &[u8],
    request: &[u8; 32],
    response: &[u8; 32],
    kem_secret: &[u8; 32],
) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
    let mut ikm = Zeroizing::new([0u8; 96]);
    ikm[..32].copy_from_slice(request);
    ikm[32..64].copy_from_slice(response);
    ikm[64..].copy_from_slice(kem_secret);
    let prk = Salt::new(HKDF_SHA256, handshake_hash).extract(ikm.as_slice());
    let expand = |direction: &[u8]| {
        let mut key = Zeroizing::new([0u8; 32]);
        prk.expand(&[MIX_LABEL, direction], Len32)
            .and_then(|okm| okm.fill(key.as_mut_slice()))
            // SAFETY: 32 bytes is far below HKDF-SHA256's 255 * 32 limit.
            .expect("HKDF-SHA256 yields 32 bytes");
        key
    };
    (expand(b" request"), expand(b" response"))
}

/// An ML-KEM operation failed: a malformed key or ciphertext, or the library.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the ML-KEM exchange failed")]
pub(crate) struct KemError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_agree_and_the_kem_secret_changes_the_keys() {
        let initiator = Initiator::generate().unwrap();
        let ek = initiator.encapsulation_key().unwrap();
        assert_eq!(ek.len(), ENCAPSULATION_KEY_LEN);
        let (ct, sent) = encapsulate(&ek).unwrap();
        assert_eq!(ct.len(), CIPHERTEXT_LEN);
        let received = initiator.decapsulate(&ct).unwrap();
        assert_eq!(*sent, *received);

        let (a_req, a_resp) = mix(b"h", &[1; 32], &[2; 32], &sent);
        let (b_req, b_resp) = mix(b"h", &[1; 32], &[2; 32], &[0; 32]);
        assert_ne!(*a_req, *a_resp);
        assert_ne!(*a_req, *b_req);
        assert_ne!(*a_resp, *b_resp);
        // The noise keys alone never come out unchanged.
        assert_ne!(*a_req, [1; 32]);
    }

    /// The mix every SDK client repeats byte for byte: mero-js
    /// (`sdks/clients/mero-js/src/sealed/hybrid.test.ts`), mero-kotlin
    /// (`sdks/clients/mero-kotlin/mero-core/src/test/kotlin/com/calimero/mero/tee/SealedTransportTest.kt`)
    /// and mero-swift (`sdks/clients/mero-swift/Tests/MeroKitTests/SealedTransportTests.swift`) pin these
    /// same bytes.
    #[test]
    fn the_mix_is_the_pinned_vector() {
        let hash: Vec<u8> = (0..32).collect();
        let (request, response) = mix(&hash, &[0x11; 32], &[0x22; 32], &[0x33; 32]);
        assert_eq!(
            hex::encode(*request),
            "7c14d29f9bf84a046547af8cc548ce8c4046d9a059aed765c83dd3e7c0540db7"
        );
        assert_eq!(
            hex::encode(*response),
            "fb177fa278c970ae8acc06fad3322b5a5e5cdb0624d37e23863dcd264f326cc2"
        );
    }

    #[test]
    fn a_malformed_key_or_ciphertext_is_refused() {
        assert!(encapsulate(&[0u8; 100]).is_err());
        // Coefficients past q: not a valid encoding.
        assert!(encapsulate(&[0xff; ENCAPSULATION_KEY_LEN]).is_err());
        let initiator = Initiator::generate().unwrap();
        assert!(initiator.decapsulate(&[0u8; 10]).is_err());
    }
}
