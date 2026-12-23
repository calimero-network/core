//! Signing keys members of a joint account approve with in place of a passkey: a key in a KMS,
//! an HSM or a hardware token, P-256 or Ed25519.
//!
//! A key is written as its `SubjectPublicKeyInfo` (what `openssl pkey -pubout` and a KMS export).
//! It signs domain-separated messages of this module only, so no signature it gives for anything
//! else counts here.
//!
//! Spec: [Signing keys](https://calimero-network.github.io/core/protocol/identities/#signing-keys)

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_ASN1, ED25519};

use crate::{b64url, from_b64url, Error};

/// What an approval's signature covers, before the statement's challenge.
const APPROVAL_DOMAIN: &[u8] = b"calimero.joint-key.v1\0";
/// What the signature that registers a key covers, before the member's account.
const PROOF_DOMAIN: &[u8] = b"calimero.joint-key-proof.v1\0";
/// The DER before an uncompressed P-256 point in its `SubjectPublicKeyInfo`.
pub(crate) const P256_PREFIX: &[u8] = &[
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
const P256_POINT_BYTES: usize = 65;
/// The DER before an Ed25519 key in its `SubjectPublicKeyInfo`.
pub(crate) const ED25519_PREFIX: &[u8] = &[
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
const ED25519_KEY_BYTES: usize = 32;
/// Longest public key text read: a PEM of either kind is under 200 bytes.
const MAX_KEY_TEXT: usize = 1024;
/// Longest signature text read; a DER ECDSA signature is at most 72 bytes.
const MAX_SIGNATURE_TEXT: usize = 256;

/// The one spelling of public key `text` (a PEM, or base64 of its DER): base64url of the DER,
/// which is what an account's record and every statement name.
///
/// # Errors
/// Not the `SubjectPublicKeyInfo` of a P-256 or Ed25519 key.
pub fn canonical(text: &str) -> Result<String, Error> {
    if text.len() > MAX_KEY_TEXT {
        return Err(Error::Malformed("public key"));
    }
    let body: String = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("-----"))
        .collect();
    let der = decode(&body, "public key")?;
    let _raw = raw(&der)?;
    Ok(b64url(&der))
}

/// The message a member's key signs to approve the statement whose challenge is `challenge`.
#[must_use]
pub fn approval_message(challenge: &[u8; 32]) -> Vec<u8> {
    [APPROVAL_DOMAIN, challenge].concat()
}

/// The message a key signs to be registered for `account`: it shows the key works, so no joint
/// account waits for a signature nobody can give.
#[must_use]
pub fn proof_message(account: &str) -> Vec<u8> {
    [PROOF_DOMAIN, account.as_bytes()].concat()
}

/// Check `signature` (base64) of `message` under `key` ([`canonical`]): ASN.1 DER ECDSA with
/// SHA-256 for a P-256 key, as a KMS and openssl answer it, or Ed25519.
///
/// # Errors
/// A malformed key or signature, or one that does not verify.
pub fn verify(key: &str, message: &[u8], signature: &str) -> Result<(), Error> {
    let der = from_b64url(key)?;
    let signature = signature.trim();
    if signature.len() > MAX_SIGNATURE_TEXT {
        return Err(Error::Malformed("signature"));
    }
    let signature = decode(signature, "signature")?;
    let (alg, public) = raw(&der)?;
    UnparsedPublicKey::new(alg, public)
        .verify(message, &signature)
        .map_err(|_| Error::BadSignature)
}

/// The algorithm and raw public key of a `SubjectPublicKeyInfo`.
fn raw(der: &[u8]) -> Result<(&'static dyn ring::signature::VerificationAlgorithm, &[u8]), Error> {
    if let Some(point) = der.strip_prefix(P256_PREFIX) {
        if point.len() == P256_POINT_BYTES && point[0] == 4 {
            return Ok((&ECDSA_P256_SHA256_ASN1, point));
        }
    } else if let Some(key) = der.strip_prefix(ED25519_PREFIX) {
        if key.len() == ED25519_KEY_BYTES {
            return Ok((&ED25519, key));
        }
    }
    Err(Error::Unsupported("public key: P-256 or Ed25519 only"))
}

/// Base64 in either alphabet.
fn decode(text: &str, what: &'static str) -> Result<Vec<u8>, Error> {
    if text.contains(['+', '/']) {
        return STANDARD.decode(text).map_err(|_| Error::Malformed(what));
    }
    from_b64url(text).map_err(|_| Error::Malformed(what))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::JointSigner;

    #[test]
    fn a_key_reads_from_pem_or_base64_as_one_spelling() {
        // `openssl pkey -pubout` of an Ed25519 key and of a P-256 key.
        for pem in [
            "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAGb9ECWmEzf6FQbrBZ9w7lshQhqowtrbLDFw4rXAxZuE=\n-----END PUBLIC KEY-----\n",
            "-----BEGIN PUBLIC KEY-----\r\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEaxfR8uEsQkf4vOblY6RA8ncDfYEt\r\n6zOg9KE5RdiYwpZP40Li/hp/m47n60p8D54WK84zV2sxXs7LtkBoN79R9Q==\r\n-----END PUBLIC KEY-----\r\n",
        ] {
            let one = canonical(pem).unwrap();
            let body: String = pem.lines().filter(|l| !l.starts_with('-')).collect();
            assert_eq!(canonical(&body).unwrap(), one);
            assert_eq!(canonical(&one).unwrap(), one);
        }
        // A P-384 key's first bytes, a truncated point, nothing.
        for bad in [
            "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAE",
            "MFkwEwYHKoZIzj0C",
            "",
            "%",
        ] {
            assert!(canonical(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_signature_counts_for_its_key_and_message_alone() {
        let message = approval_message(&[7; 32]);
        for signer in [JointSigner::p256(), JointSigner::ed25519()] {
            let key = signer.public_key();
            let signature = signer.sign(&message);
            verify(&key, &message, &signature).unwrap();
            assert!(verify(&key, &approval_message(&[8; 32]), &signature).is_err());
            assert!(verify(&key, &proof_message("a"), &signature).is_err());
            for other in [JointSigner::p256(), JointSigner::ed25519()] {
                assert!(verify(&other.public_key(), &message, &signature).is_err());
            }
        }
    }
}
