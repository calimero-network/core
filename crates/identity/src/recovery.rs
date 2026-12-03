//! An organization's recovery key: a 32-byte seed the owner keeps offline,
//! which makes an Ed25519 key (v1) and the hybrid `ed25519+ml-dsa-65` key
//! (v2, [`crate::hybrid`]). The node stores only the public half; the seed
//! signs one statement, [`recovery_message`] (v1) or [`recovery_message_v2`]
//! (v2), which hands the organization to one account. Clients sign here (or
//! with the same bytes in mero-js, mero-py, mero-kotlin and mero-swift); the
//! node only verifies.
//!
//! Spec: [Recovery](https://calimero-network.github.io/core/protocol/organizations/#recovery),
//! [Hybrid recovery keys](https://calimero-network.github.io/core/protocol/organizations/#hybrid-recovery-keys).

use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};

use crate::hybrid::{HybridKeyPair, HybridPublicKey, PUBLIC_KEY_BYTES, SIGNATURE_BYTES};
use crate::{b64url, from_b64url, random, Error};

/// What a recovery signature covers before the organization, the account and
/// the nonce.
pub const RECOVERY_DOMAIN: &[u8] = b"calimero.org-recovery.v1\0";

/// What a hybrid (v2) recovery signature covers before the organization, the
/// account and the nonce.
pub const RECOVERY_DOMAIN_V2: &[u8] = b"calimero.org-recovery.v2\0";

/// The longest nonce a recovery carries, in bytes.
pub const MAX_RECOVERY_NONCE_BYTES: usize = 64;

/// The longest recovery public key text read (base64url of 32 bytes is 43;
/// padding tolerated), checked before decoding.
pub const MAX_RECOVERY_KEY_CHARS: usize = 44;

/// The longest recovery signature text read (base64url of 64 bytes is 86;
/// padding tolerated), checked before decoding.
pub const MAX_RECOVERY_SIGNATURE_CHARS: usize = 88;

/// The longest hybrid recovery public key text read (base64url of 1984 bytes
/// is 2646; padding tolerated), checked before decoding.
pub const MAX_HYBRID_RECOVERY_KEY_CHARS: usize = 2648;

/// The longest hybrid recovery signature text read (base64url of 3373 bytes is
/// 4498; padding tolerated), checked before decoding.
pub const MAX_HYBRID_RECOVERY_SIGNATURE_CHARS: usize = 4500;

/// An organization's recovery public key: Ed25519 (v1 signatures) or hybrid
/// (v2 signatures only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryKey {
    Ed25519([u8; 32]),
    Hybrid(HybridPublicKey),
}

impl RecoveryKey {
    /// Whether it is a hybrid key.
    #[must_use]
    pub const fn is_hybrid(&self) -> bool {
        matches!(self, Self::Hybrid(_))
    }
}

/// The bytes a recovery signs: `"calimero.org-recovery.v1\0" || org || 0 ||
/// account || 0 || nonce`.
#[must_use]
pub fn recovery_message(org: &str, account: &str, nonce: &str) -> Vec<u8> {
    let mut m = RECOVERY_DOMAIN.to_vec();
    m.extend_from_slice(org.as_bytes());
    m.push(0);
    m.extend_from_slice(account.as_bytes());
    m.push(0);
    m.extend_from_slice(nonce.as_bytes());
    m
}

/// The bytes a hybrid recovery signs: `"calimero.org-recovery.v2\0" || org ||
/// 0 || account || 0 || nonce`.
#[must_use]
pub fn recovery_message_v2(org: &str, account: &str, nonce: &str) -> Vec<u8> {
    let mut m = RECOVERY_DOMAIN_V2.to_vec();
    m.extend_from_slice(&recovery_message(org, account, nonce)[RECOVERY_DOMAIN.len()..]);
    m
}

/// A new random seed.
#[must_use]
pub fn new_recovery_seed() -> [u8; 32] {
    random()
}

/// The seed's public key, base64url: what the organization stores.
#[must_use]
pub fn recovery_public(seed: &[u8; 32]) -> String {
    b64url(key_pair(seed).public_key().as_ref())
}

/// The seed's signature (base64url) handing `org` to `account`.
#[must_use]
pub fn sign_recovery(seed: &[u8; 32], org: &str, account: &str, nonce: &str) -> String {
    b64url(
        key_pair(seed)
            .sign(&recovery_message(org, account, nonce))
            .as_ref(),
    )
}

/// The seed's hybrid public key (Ed25519's 32 bytes, then ML-DSA-65's 1952),
/// base64url: what an organization stores to take v2 signatures alone.
#[must_use]
pub fn recovery_hybrid_public(seed: &[u8; 32]) -> String {
    b64url(HybridKeyPair::from_seed(seed).public_key().as_bytes())
}

/// The seed's hybrid (v2) signature (base64url, 3373 bytes) handing `org` to
/// `account` under `nonce`.
#[must_use]
pub fn sign_recovery_v2(seed: &[u8; 32], org: &str, account: &str, nonce: &str) -> String {
    b64url(&HybridKeyPair::from_seed(seed).sign(&recovery_message_v2(org, account, nonce)))
}

/// Check that `signature` is the recovery key `public`'s, handing `org` to
/// `account` under `nonce`. A hybrid key takes only a v2 signature, both halves
/// verifying; an Ed25519 key takes a v1 signature, or a v2 one whose Ed25519
/// half it made (the ML-DSA half has no key to be judged by).
///
/// # Errors
/// A malformed key, nonce or signature, or one the key did not make.
pub fn verify_recovery(
    public: &str,
    org: &str,
    account: &str,
    nonce: &str,
    signature: &str,
) -> Result<(), Error> {
    if nonce.is_empty() || nonce.len() > MAX_RECOVERY_NONCE_BYTES {
        return Err(Error::Malformed("recovery nonce"));
    }
    let public = parse_public(public)?;
    // One of the two lengths a signature's text has, before decoding.
    let hybrid_text = MAX_HYBRID_RECOVERY_SIGNATURE_CHARS - 2..=MAX_HYBRID_RECOVERY_SIGNATURE_CHARS;
    if signature.len() > MAX_RECOVERY_SIGNATURE_CHARS && !hybrid_text.contains(&signature.len()) {
        return Err(Error::Malformed("recovery signature"));
    }
    let signature = from_b64url(signature).map_err(|_| Error::Malformed("recovery signature"))?;
    match (&public, signature.len()) {
        (RecoveryKey::Hybrid(key), SIGNATURE_BYTES) => key
            .verify(&recovery_message_v2(org, account, nonce), &signature)
            .map_err(|_| Error::BadSignature),
        (RecoveryKey::Ed25519(key), 64) => UnparsedPublicKey::new(&ED25519, key)
            .verify(&recovery_message(org, account, nonce), &signature)
            .map_err(|_| Error::BadSignature),
        (RecoveryKey::Ed25519(key), SIGNATURE_BYTES) => UnparsedPublicKey::new(&ED25519, key)
            .verify(&recovery_message_v2(org, account, nonce), &signature[..64])
            .map_err(|_| Error::BadSignature),
        // A v1 signature for a hybrid key is the downgrade the hybrid key ends.
        (RecoveryKey::Hybrid(_), 64) => Err(Error::BadSignature),
        _ => Err(Error::Malformed("recovery signature")),
    }
}

/// A recovery public key (base64url of 32 bytes, or of a 1984-byte hybrid
/// key), decoded.
///
/// # Errors
/// Not base64url, or neither length.
pub fn parse_public(public: &str) -> Result<RecoveryKey, Error> {
    if public.len() > MAX_HYBRID_RECOVERY_KEY_CHARS {
        return Err(Error::Malformed("recovery key"));
    }
    let bytes = from_b64url(public).map_err(|_| Error::Malformed("recovery key"))?;
    if let Ok(key) = <[u8; 32]>::try_from(bytes.as_slice()) {
        return Ok(RecoveryKey::Ed25519(key));
    }
    if bytes.len() != PUBLIC_KEY_BYTES {
        return Err(Error::Malformed("recovery key"));
    }
    HybridPublicKey::from_bytes(&bytes).map(RecoveryKey::Hybrid)
}

/// The seed as people write it down: 64 hex digits in eight groups of eight,
/// joined by `-`.
#[must_use]
pub fn seed_text(seed: &[u8; 32]) -> String {
    seed.chunks(4)
        .map(|c| c.iter().map(|b| format!("{b:02x}")).collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

/// A seed from its written form: 64 hex digits; `-` and whitespace are
/// ignored, case too.
///
/// # Errors
/// Anything but 64 hex digits.
pub fn parse_seed(text: &str) -> Result<[u8; 32], Error> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|b| *b != b'-' && !b.is_ascii_whitespace())
        .collect();
    if digits.len() != 64 {
        return Err(Error::Malformed("recovery seed"));
    }
    let nibble = |d: u8| {
        (d as char)
            .to_digit(16)
            .ok_or(Error::Malformed("recovery seed"))
    };
    let mut seed = [0_u8; 32];
    for (i, pair) in digits.chunks(2).enumerate() {
        let hi = nibble(pair[0])?;
        let lo = nibble(pair[1])?;
        seed[i] = u8::try_from(hi * 16 + lo).map_err(|_| Error::Malformed("recovery seed"))?;
    }
    Ok(seed)
}

fn key_pair(seed: &[u8; 32]) -> Ed25519KeyPair {
    // SAFETY: any 32 bytes are an Ed25519 seed; `from_seed_unchecked` fails
    // only on a wrong length, which the array type rules out.
    Ed25519KeyPair::from_seed_unchecked(seed).expect("a 32-byte seed is an Ed25519 key")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seed_signs_for_one_org_account_and_nonce() {
        let seed = [7_u8; 32];
        let public = recovery_public(&seed);
        let sig = sign_recovery(&seed, "org", "bob", "n1");
        assert_eq!(verify_recovery(&public, "org", "bob", "n1", &sig), Ok(()));
        for (org, account, nonce) in [
            ("other", "bob", "n1"),
            ("org", "eve", "n1"),
            ("org", "bob", "n2"),
        ] {
            assert_eq!(
                verify_recovery(&public, org, account, nonce, &sig),
                Err(Error::BadSignature)
            );
        }
        let other = recovery_public(&[8_u8; 32]);
        assert_eq!(
            verify_recovery(&other, "org", "bob", "n1", &sig),
            Err(Error::BadSignature)
        );
        assert!(verify_recovery(&public, "org", "bob", "", &sig).is_err());
        let long = "n".repeat(MAX_RECOVERY_NONCE_BYTES + 1);
        assert!(verify_recovery(&public, "org", "bob", &long, &sig).is_err());
        assert!(verify_recovery("short", "org", "bob", "n1", &sig).is_err());
        let padded = format!("{sig}{}", "=".repeat(MAX_RECOVERY_SIGNATURE_CHARS));
        assert!(verify_recovery(&public, "org", "bob", "n1", &padded).is_err());
        assert!(parse_public(&"A".repeat(MAX_HYBRID_RECOVERY_KEY_CHARS + 1)).is_err());
        assert!(parse_public(&"A".repeat(MAX_RECOVERY_KEY_CHARS + 1)).is_err());
    }

    #[test]
    fn a_hybrid_key_takes_only_v2_signatures() {
        let seed = [7_u8; 32];
        let hybrid = recovery_hybrid_public(&seed);
        let ed = recovery_public(&seed);
        assert!(parse_public(&hybrid).unwrap().is_hybrid());
        let v2 = sign_recovery_v2(&seed, "org", "bob", "n1");
        let v1 = sign_recovery(&seed, "org", "bob", "n1");
        assert_eq!(verify_recovery(&hybrid, "org", "bob", "n1", &v2), Ok(()));
        // The v1 signature of the same seed is refused once the key is hybrid.
        assert_eq!(
            verify_recovery(&hybrid, "org", "bob", "n1", &v1),
            Err(Error::BadSignature)
        );
        assert_eq!(
            verify_recovery(&hybrid, "org", "eve", "n1", &v2),
            Err(Error::BadSignature)
        );
        // Another seed's ML-DSA half beside this seed's Ed25519 half.
        let other = from_b64url(&sign_recovery_v2(&[8; 32], "org", "bob", "n1")).unwrap();
        let mine = from_b64url(&v2).unwrap();
        let mixed = b64url(&[&mine[..64], &other[64..]].concat());
        assert_eq!(
            verify_recovery(&hybrid, "org", "bob", "n1", &mixed),
            Err(Error::BadSignature)
        );
        // An Ed25519 key takes v1, and v2 by its Ed25519 half, never v1's bytes as v2's.
        assert_eq!(verify_recovery(&ed, "org", "bob", "n1", &v1), Ok(()));
        assert_eq!(verify_recovery(&ed, "org", "bob", "n1", &v2), Ok(()));
        let relabelled = b64url(&[&from_b64url(&v1).unwrap()[..], &other[64..]].concat());
        assert_eq!(
            verify_recovery(&ed, "org", "bob", "n1", &relabelled),
            Err(Error::BadSignature)
        );
    }

    #[test]
    fn a_seed_reads_back_from_its_written_form() {
        let seed: [u8; 32] = core::array::from_fn(|i| u8::try_from(i * 7).unwrap_or(0));
        let text = seed_text(&seed);
        assert_eq!(text.len(), 64 + 7);
        assert_eq!(parse_seed(&text), Ok(seed));
        assert_eq!(parse_seed(&text.to_uppercase().replace('-', " ")), Ok(seed));
        assert!(parse_seed(&text[..70]).is_err());
        assert!(parse_seed(&text.replace('0', "g")).is_err());
    }

    /// The bytes mero-js and calimero-client-py must produce for the same
    /// seed (`[1; 32]`): the public key and a signature, pinned.
    #[test]
    fn the_wire_bytes_are_pinned_for_the_clients() {
        let seed = [1_u8; 32];
        assert_eq!(
            recovery_message("o", "a", "n"),
            b"calimero.org-recovery.v1\0o\0a\0n".to_vec()
        );
        assert_eq!(
            recovery_public(&seed),
            "iojj3XQJ8ZX9UtstPLpdcspnCb8dlBIb83SIAbQPb1w"
        );
        assert_eq!(
            sign_recovery(&seed, "o", "a", "n"),
            "bbbHMaH2SC50zQADskIDS5xg8WxZFrtxdasJzhzCOMZh-aBrUxeDKro2_UUIyU4PzH5LmsS1gQRQmVfx3E1eDw"
        );
    }

    /// The v2 vector the clients repeat (`crates/identity/tests/fixtures/org-recovery-v2.json`):
    /// the seed `[7; 32]` as written, its hybrid public key, the v2 message and one
    /// signature over it (hedged, so checked, never compared).
    /// `UPDATE_RECOVERY_V2_VECTOR=1 cargo test -p calimero-identity --lib recovery` writes it anew.
    #[test]
    fn the_v2_wire_bytes_are_pinned_for_the_clients() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/org-recovery-v2.json"
        );
        let seed = [7_u8; 32];
        let derived = serde_json::json!({
            "seedText": seed_text(&seed),
            "org": "o",
            "account": "a",
            "nonce": "n",
            "message": b64url(&recovery_message_v2("o", "a", "n")),
            "ed25519PublicKey": recovery_public(&seed),
            "publicKey": recovery_hybrid_public(&seed),
        });
        if std::env::var_os("UPDATE_RECOVERY_V2_VECTOR").is_some() {
            let mut v = derived.clone();
            v["signature"] = sign_recovery_v2(&seed, "o", "a", "n").into();
            std::fs::write(path, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
        }
        let text = std::fs::read_to_string(path).unwrap();
        // The SDKs' copies; mero-py reads this file itself.
        for copy in [
            "sdks/clients/mero-js/src/client/fixtures/org-recovery-v2.json",
            "sdks/clients/mero-kotlin/mero-core/src/test/resources/fixtures/org-recovery-v2.json",
            "sdks/clients/mero-swift/Tests/MeroKitTests/Fixtures/recovery/org-recovery-v2.json",
        ] {
            let copy = format!("{}/../../{copy}", env!("CARGO_MANIFEST_DIR"));
            if std::env::var_os("UPDATE_RECOVERY_V2_VECTOR").is_some() {
                std::fs::write(&copy, &text).unwrap();
            }
            assert_eq!(
                std::fs::read_to_string(&copy).unwrap(),
                text,
                "{copy} is not core's vector"
            );
        }
        let mut file: serde_json::Value = serde_json::from_str(&text).unwrap();
        let signature = file.as_object_mut().unwrap().remove("signature").unwrap();
        assert_eq!(
            file, derived,
            "the v2 derivation moved; every SDK repeats this file"
        );
        assert_eq!(
            recovery_message_v2("o", "a", "n"),
            b"calimero.org-recovery.v2\0o\0a\0n".to_vec()
        );
        let public = file["publicKey"].as_str().unwrap();
        assert_eq!(
            verify_recovery(public, "o", "a", "n", signature.as_str().unwrap()),
            Ok(())
        );
    }
}
