//! Identity for Calimero: people sign in with WebAuthn passkeys,
//! machines with scoped API keys, and both become a short session verified by
//! any node of the cluster.
//!
//! This crate is pure logic. Accounts, credentials and revocations are stored
//! by the caller (the node keeps them in the system group).
//!
//! Spec: [Accounts,
//! passkeys & sessions](https://calimero-network.github.io/core/protocol/identities/),
//! [Sessions and authority](https://calimero-network.github.io/core/protocol/sessions-and-authority/).
//! Crate guide: [`crates/identity/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/identity/AGENTS.md).

use ring::digest::{digest, SHA256};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde::{Deserialize, Serialize};

pub mod cache;
pub mod hybrid;
pub mod recovery;
pub mod webauthn;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use webauthn::{
    assertion_counter, claimed_origin, verify_assertion, verify_consent, verify_registration,
    verify_sign_in, Assertion, Credential, PublicKey, Registration, RelyingParty,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("malformed {0}")]
    Malformed(&'static str),
    #[error("unsupported {0}")]
    Unsupported(&'static str),
    #[error("{0} does not match")]
    Mismatch(&'static str),
    #[error("signature does not verify")]
    BadSignature,
    #[error("token expired")]
    Expired,
}

/// `n` random bytes.
#[must_use]
pub fn random<const N: usize>() -> [u8; N] {
    ring::rand::generate(&SystemRandom::new())
        .expect("system randomness is available")
        .expose()
}

/// base64url without padding.
#[must_use]
pub fn b64url(bytes: &[u8]) -> String {
    webauthn::enc(bytes)
}

/// Decode base64url (padding tolerated).
pub fn from_b64url(s: &str) -> Result<Vec<u8>, Error> {
    webauthn::b64(s)
}

/// SHA-256.
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    out.copy_from_slice(digest(&SHA256, data).as_ref());
    out
}

/// What a session token says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionClaims {
    /// The account, base64url.
    pub account: String,
    /// The session, for revocation and refresh.
    pub session: String,
    /// Unix seconds.
    pub expires_at: u64,
    /// The passkey the session was opened with (its credential id): the
    /// device, for whoever asks which one this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passkey: Option<String>,
    /// The package whose frontend origin opened the session: it reaches only
    /// that package's apps. `None` for the cluster's own origins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// The registered web origin (a package manager's own site, not one the
    /// node serves) whose ceremony opened the session; it binds the session
    /// to `app` as well, and ends when the origin is removed. `None` for
    /// the cluster's own origins and served frontends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The registration of `origin` the session was opened under: the origin
    /// registered anew does not bring the session back.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub registration: String,
    /// The node that issued and signed the token.
    pub node: u64,
    /// That node's signing key (Ed25519, base64url): the key its attestation
    /// binds. A verifier that attested another key for the node attests it
    /// again (the node restarted).
    pub key: String,
}

/// What a version-2 token's Ed25519 signature covers before its claims.
const SESSION_DOMAIN: &[u8] = b"calimero.session.v2\0";

/// What a version-3 token's hybrid signature covers before its claims.
const SESSION_DOMAIN_V3: &[u8] = b"calimero.session.v3\0";

/// The longest session token read, checked before anything is decoded: a
/// version-3 token's signature is 4498 base64url characters, its claims a few
/// hundred.
pub const MAX_SESSION_TOKEN_BYTES: usize = 8 * 1024;

/// Mint a session token: `v2.<claims>.<sig>`, signed with the Ed25519 key
/// whose seed is `seed` (the issuing node's attested key) over
/// `"calimero.session.v2\0" || claims`. `claims.node` and `claims.key` name
/// the issuer.
#[must_use]
pub fn mint_session(seed: &[u8; 32], claims: &SessionClaims) -> String {
    let body = b64url(&serde_json::to_vec(claims).expect("claims serialize"));
    // SAFETY: any 32 bytes are an Ed25519 seed.
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).expect("a 32-byte seed");
    let signature = pair.sign(&[SESSION_DOMAIN, body.as_bytes()].concat());
    format!("v2.{body}.{}", b64url(signature.as_ref()))
}

/// Mint a version-3 session token: `v3.<claims>.<hybrid sig>`, both halves of
/// `key` (the issuing node's attested hybrid receipt key) over
/// `"calimero.session.v3\0" || claims`. `claims.key` names the key by its
/// Ed25519 half, which its attestation binds with the ML-DSA-65 half.
#[must_use]
pub fn mint_session_v3(key: &hybrid::HybridKeyPair, claims: &SessionClaims) -> String {
    let body = b64url(&serde_json::to_vec(claims).expect("claims serialize"));
    let signature = key.sign(&[SESSION_DOMAIN_V3, body.as_bytes()].concat());
    format!("v3.{body}.{}", b64url(&signature))
}

/// The Ed25519 public key of `seed`, as a token's `key` names it.
#[must_use]
pub fn session_public(seed: &[u8; 32]) -> [u8; 32] {
    // SAFETY: any 32 bytes are an Ed25519 seed, whose public key is 32 bytes.
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).expect("a 32-byte seed");
    pair.public_key()
        .as_ref()
        .try_into()
        .expect("an Ed25519 public key is 32 bytes")
}

/// A session token's version: which signature it carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenVersion {
    /// `v2`: Ed25519 alone.
    V2,
    /// `v3`: hybrid Ed25519 + ML-DSA-65.
    V3,
}

/// A token's version, claims and signature, unchecked.
fn split_session(token: &str) -> Result<(TokenVersion, &str, &str), Error> {
    if token.len() > MAX_SESSION_TOKEN_BYTES {
        return Err(Error::Malformed("session token"));
    }
    let mut parts = token.split('.');
    let (Some(version), Some(body), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Error::Malformed("session token"));
    };
    let version = match version {
        "v2" => TokenVersion::V2,
        "v3" => TokenVersion::V3,
        _ => return Err(Error::Malformed("session token")),
    };
    Ok((version, body, signature))
}

/// Read a token's claims and version without checking it, to find which
/// issuer to check it with.
pub fn peek_session(token: &str) -> Result<SessionClaims, Error> {
    let (_, body, _) = split_session(token)?;
    serde_json::from_slice(&from_b64url(body)?).map_err(|_| Error::Malformed("session claims"))
}

/// A token's version, without checking it.
pub fn session_version(token: &str) -> Result<TokenVersion, Error> {
    split_session(token).map(|(v, _, _)| v)
}

/// The issuer's keys a token is checked under: its attested Ed25519 receipt
/// key, and its hybrid key when its attestation names one.
#[derive(Clone, Copy, Debug)]
pub struct IssuerKeys<'a> {
    pub ed25519: &'a [u8; 32],
    pub hybrid: Option<&'a hybrid::HybridPublicKey>,
}

/// Check a token's signature under the issuer's keys and its expiry against
/// `now`: a `v2` token under the Ed25519 key, a `v3` token under both halves
/// of the hybrid key (refused when the issuer has none). Whether a `v2`
/// token is still taken from a hybrid issuer, which node issued it, and
/// whether that node may vouch for the account, is the caller's to judge.
pub fn verify_session(keys: IssuerKeys<'_>, token: &str, now: u64) -> Result<SessionClaims, Error> {
    let (version, body, signature) = split_session(token)?;
    let signature = from_b64url(signature)?;
    match version {
        TokenVersion::V2 => UnparsedPublicKey::new(&ED25519, keys.ed25519)
            .verify(&[SESSION_DOMAIN, body.as_bytes()].concat(), &signature)
            .map_err(|_| Error::BadSignature)?,
        TokenVersion::V3 => {
            let hybrid = keys.hybrid.ok_or(Error::Unsupported("v3 session token"))?;
            if hybrid.ed25519() != *keys.ed25519 {
                return Err(Error::Mismatch("hybrid key"));
            }
            hybrid.verify(&[SESSION_DOMAIN_V3, body.as_bytes()].concat(), &signature)?;
        }
    }
    let claims: SessionClaims = serde_json::from_slice(&from_b64url(body)?)
        .map_err(|_| Error::Malformed("session claims"))?;
    if claims.expires_at <= now {
        return Err(Error::Expired);
    }
    Ok(claims)
}

/// A new API key and the hash to store for it. The key is shown once.
#[must_use]
pub fn new_api_key() -> (String, String) {
    let key = format!("cal_{}", b64url(&random::<32>()));
    let hash = api_key_hash(&key);
    (key, hash)
}

/// The stored form of an API key.
#[must_use]
pub fn api_key_hash(key: &str) -> String {
    b64url(&sha256(key.as_bytes()))
}

/// Crockford's base32 alphabet: no `I`, `L`, `O` or `U`, so a code read
/// aloud or copied from paper is not misread.
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The random bytes in a recovery code: 160 bits, far past guessing.
pub const RECOVERY_CODE_BYTES: usize = 20;

/// A new account recovery code, shown once: 160 random bits as 32 Crockford
/// base32 characters in groups of four (`XXXX-XXXX-...`), made to be written
/// down. Its canonical form ([`normalize_recovery_code`]) is what the node
/// derives a key from; the code itself is never stored.
#[must_use]
pub fn new_recovery_code() -> String {
    let bytes = random::<RECOVERY_CODE_BYTES>();
    let mut chars = Vec::with_capacity(RECOVERY_CODE_BYTES * 8 / 5);
    let (mut acc, mut bits) = (0_u32, 0_u32);
    for b in bytes {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            chars.push(CROCKFORD[((acc >> bits) & 31) as usize]);
        }
    }
    chars
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

/// The longest recovery code text read, separators included, checked
/// before anything else: 32 characters, dashes or spaces between them, and
/// room for a few more.
pub const MAX_RECOVERY_CODE_CHARS: usize = 80;

/// A recovery code as typed back, in its canonical form: dashes and spaces
/// dropped, upper case, and the letters Crockford reads as digits (`O` as
/// `0`, `I` and `L` as `1`) read so. `None` for anything that cannot be a
/// code ([`new_recovery_code`]'s length and alphabet, at most
/// [`MAX_RECOVERY_CODE_CHARS`] as typed).
#[must_use]
pub fn normalize_recovery_code(code: &str) -> Option<String> {
    if code.len() > MAX_RECOVERY_CODE_CHARS {
        return None;
    }
    let mut out = String::with_capacity(32);
    for c in code.chars() {
        let c = match c.to_ascii_uppercase() {
            '-' | ' ' => continue,
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        };
        if !c.is_ascii() || !CROCKFORD.contains(&(c as u8)) {
            return None;
        }
        out.push(c);
    }
    (out.len() == RECOVERY_CODE_BYTES * 8 / 5).then_some(out)
}

/// The challenge a passkey signs to consent to one call of a confirm method:
/// `SHA-256("calimero.confirm.v1" | app | 0 | method | 0 | SHA-256(args) | nonce)`.
#[must_use]
pub fn confirm_challenge(app: &str, method: &str, args: &[u8], nonce: &[u8]) -> [u8; 32] {
    let mut buf = b"calimero.confirm.v1".to_vec();
    buf.extend_from_slice(app.as_bytes());
    buf.push(0);
    buf.extend_from_slice(method.as_bytes());
    buf.push(0);
    buf.extend_from_slice(&sha256(args));
    buf.extend_from_slice(nonce);
    sha256(&buf)
}

#[cfg(test)]
mod tests {
    use super::testing::SoftAuthenticator;
    use super::*;

    fn rp() -> RelyingParty {
        RelyingParty {
            id: "localhost".into(),
            origins: vec!["http://localhost:3000".into()],
            require_uv: false,
        }
    }

    #[test]
    fn a_recovery_code_reads_back_however_it_is_typed() {
        let code = new_recovery_code();
        assert_eq!(code.len(), 32 + 7, "{code}");
        assert_eq!(code.split('-').count(), 8, "{code}");
        let canonical = normalize_recovery_code(&code).unwrap();
        assert_eq!(canonical, code.replace('-', ""));
        let typed = code.to_lowercase().replace('-', " ").replace('0', "o");
        assert_eq!(
            normalize_recovery_code(&typed).as_deref(),
            Some(&*canonical)
        );
        assert_ne!(new_recovery_code(), code, "codes are random");
        assert_eq!(normalize_recovery_code("ABCD-EFGH"), None, "too short");
        let padded = format!("{code}{}", " ".repeat(MAX_RECOVERY_CODE_CHARS));
        assert_eq!(normalize_recovery_code(&padded), None, "too long as typed");
        assert_eq!(
            normalize_recovery_code(&format!("{code}U")),
            None,
            "not Crockford"
        );
    }

    #[test]
    fn registers_and_asserts_es256() {
        let mut auth = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let challenge = random::<32>();
        let reg = auth.register(&challenge);
        let cred = verify_registration(&rp(), &challenge, &reg).unwrap();
        assert_eq!(cred.id, auth.credential_id());

        let challenge = random::<32>();
        let a = auth.assert(&challenge);
        let count = verify_assertion(&rp(), &challenge, &cred, &a).unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn a_credential_id_past_webauthns_bound_is_refused() {
        let mut auth = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let challenge = random::<32>();
        auth.set_credential_id(vec![7; webauthn::MAX_CREDENTIAL_ID_BYTES]);
        assert!(verify_registration(&rp(), &challenge, &auth.register(&challenge)).is_ok());
        auth.set_credential_id(vec![7; webauthn::MAX_CREDENTIAL_ID_BYTES + 1]);
        assert_eq!(
            verify_registration(&rp(), &challenge, &auth.register(&challenge)),
            Err(Error::Malformed("credential id"))
        );
    }

    #[test]
    fn refuses_wrong_challenge_origin_and_tampering() {
        let mut auth = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let challenge = random::<32>();
        let cred = verify_registration(&rp(), &challenge, &auth.register(&challenge)).unwrap();

        let a = auth.assert(&[1; 32]);
        assert_eq!(
            verify_assertion(&rp(), &[2; 32], &cred, &a),
            Err(Error::Mismatch("challenge"))
        );

        let mut evil = SoftAuthenticator::with_key(&auth, "localhost", "https://evil.example");
        let a = evil.assert(&[3; 32]);
        assert_eq!(
            verify_assertion(&rp(), &[3; 32], &cred, &a),
            Err(Error::Mismatch("origin"))
        );

        let mut a = auth.assert(&[4; 32]);
        let mut sig = from_b64url(&a.signature).unwrap();
        let last = sig.len() - 1;
        sig[last] ^= 1;
        a.signature = b64url(&sig);
        assert!(verify_assertion(&rp(), &[4; 32], &cred, &a).is_err());
    }

    #[test]
    fn refuses_a_ceremony_made_in_a_cross_origin_frame() {
        const OURS: &str = "http://localhost:3000";
        // (crossOrigin, topOrigin, accepted): a top-level page on our origin,
        // or an older browser that names neither, is accepted; a ceremony a
        // frame on another site ran is not.
        let cases: [(Option<bool>, Option<&str>, bool); 6] = [
            (Some(false), None, true),
            (None, None, true),
            (Some(false), Some(OURS), true),
            (Some(true), None, false),
            (Some(true), Some("https://evil.example"), false),
            (None, Some("https://evil.example"), false),
        ];
        let refused = Err(Error::Mismatch("cross-origin frame"));
        for (cross, top, accepted) in cases {
            let case = format!("crossOrigin {cross:?}, topOrigin {top:?}");
            let mut auth = SoftAuthenticator::new("localhost", OURS);
            auth.set_frame(cross, top);
            let challenge = random::<32>();
            let reg = verify_registration(&rp(), &challenge, &auth.register(&challenge));
            assert_eq!(reg.is_ok(), accepted, "registration, {case}: {reg:?}");
            if !accepted {
                assert_eq!(reg.map(|_| ()), refused, "registration, {case}");
            }

            // The assertion, from a passkey registered on a top-level page.
            let mut auth = SoftAuthenticator::new("localhost", OURS);
            let challenge = random::<32>();
            let cred = verify_registration(&rp(), &challenge, &auth.register(&challenge)).unwrap();
            auth.set_frame(cross, top);
            let a = auth.assert(&[6; 32]);
            let got = verify_assertion(&rp(), &[6; 32], &cred, &a);
            assert_eq!(got.is_ok(), accepted, "assertion, {case}: {got:?}");
            if !accepted {
                assert_eq!(got.map(|_| ()), refused, "assertion, {case}");
            }
        }
    }

    #[test]
    fn refuses_a_replayed_counter() {
        let mut auth = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let challenge = random::<32>();
        let mut cred = verify_registration(&rp(), &challenge, &auth.register(&challenge)).unwrap();
        let a = auth.assert(&[5; 32]);
        cred.sign_count = verify_assertion(&rp(), &[5; 32], &cred, &a).unwrap();
        assert_eq!(
            verify_assertion(&rp(), &[5; 32], &cred, &a),
            Err(Error::Mismatch("signature counter"))
        );
    }

    #[test]
    fn a_saved_passkey_keeps_signing_and_counting() {
        let mut auth = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let challenge = random::<32>();
        let mut cred = verify_registration(&rp(), &challenge, &auth.register(&challenge)).unwrap();
        cred.sign_count = verify_assertion(&rp(), &[6; 32], &cred, &auth.assert(&[6; 32])).unwrap();
        let mut loaded = SoftAuthenticator::from_json(&auth.to_json()).unwrap();
        assert_eq!(loaded.credential_id(), auth.credential_id());
        assert!(verify_assertion(&rp(), &[7; 32], &cred, &loaded.assert(&[7; 32])).is_ok());
        assert!(SoftAuthenticator::from_json("{}").is_err());
    }

    #[test]
    fn a_consent_verifies_from_public_data_only() {
        let mut auth = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let challenge = random::<32>();
        let cred = verify_registration(&rp(), &challenge, &auth.register(&challenge)).unwrap();
        let a = auth.assert(&[8; 32]);
        assert_eq!(verify_consent(&[8; 32], &cred, &a), Ok(()));
        // Again: apply leaves the counter to the node that took it.
        assert_eq!(verify_consent(&[8; 32], &cred, &a), Ok(()));
        assert_eq!(
            verify_consent(&[9; 32], &cred, &a),
            Err(Error::Mismatch("challenge"))
        );
        let mut other = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let c2 = random::<32>();
        let other_cred = verify_registration(&rp(), &c2, &other.register(&c2)).unwrap();
        let forged = Assertion {
            credential_id: cred.id.clone(),
            ..other.assert(&[8; 32])
        };
        assert_eq!(
            verify_consent(&[8; 32], &cred, &forged),
            Err(Error::BadSignature)
        );
        assert_eq!(
            verify_consent(&[8; 32], &other_cred, &a),
            Err(Error::Mismatch("credential"))
        );
    }

    #[test]
    fn a_sign_in_and_a_counter_verify_from_public_data_only() {
        let mut auth = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let challenge = random::<32>();
        let cred = verify_registration(&rp(), &challenge, &auth.register(&challenge)).unwrap();
        let a = auth.assert(&[8; 32]);
        assert_eq!(verify_sign_in(&[8; 32], &cred, &a), Ok(1));
        assert_eq!(
            verify_sign_in(&[9; 32], &cred, &a),
            Err(Error::Mismatch("challenge"))
        );
        // The counter, whatever the assertion was made for.
        let b = auth.assert(&[9; 32]);
        assert_eq!(assertion_counter(&cred, &b), Ok(2));
        let mut other = SoftAuthenticator::new("localhost", "http://localhost:3000");
        let forged = Assertion {
            credential_id: cred.id.clone(),
            ..other.assert(&[8; 32])
        };
        assert_eq!(assertion_counter(&cred, &forged), Err(Error::BadSignature));
    }

    fn claims(key: &[u8]) -> SessionClaims {
        SessionClaims {
            account: "acc".into(),
            session: "s1".into(),
            expires_at: 1000,
            passkey: Some("cred".into()),
            app: None,
            origin: None,
            registration: String::new(),
            node: 3,
            key: b64url(key),
        }
    }

    #[test]
    fn node_signed_session_tokens() {
        let seed = random::<32>();
        let public = session_public(&seed);
        let keys = IssuerKeys {
            ed25519: &public,
            hybrid: None,
        };
        let claims = claims(&public);
        let token = mint_session(&seed, &claims);
        assert_eq!(verify_session(keys, &token, 999).unwrap(), claims);
        assert_eq!(peek_session(&token).unwrap(), claims);
        assert_eq!(session_version(&token), Ok(TokenVersion::V2));
        assert_eq!(verify_session(keys, &token, 1000), Err(Error::Expired));
        let other = session_public(&random::<32>());
        let other_keys = IssuerKeys {
            ed25519: &other,
            hybrid: None,
        };
        assert_eq!(
            verify_session(other_keys, &token, 1),
            Err(Error::BadSignature)
        );
        // Claims swapped under a valid signature do not verify.
        let mut parts: Vec<&str> = token.split('.').collect();
        let forged = b64url(
            &serde_json::to_vec(&SessionClaims {
                account: "someone-else".into(),
                ..claims
            })
            .unwrap(),
        );
        parts[1] = &forged;
        assert_eq!(
            verify_session(keys, &parts.join("."), 1),
            Err(Error::BadSignature)
        );
    }

    #[test]
    fn a_v3_token_needs_both_halves_of_the_issuers_hybrid_key() {
        let seed = random::<32>();
        let pair = hybrid::HybridKeyPair::from_seed(&seed);
        let public = pair.public_key().ed25519();
        let keys = IssuerKeys {
            ed25519: &public,
            hybrid: Some(pair.public_key()),
        };
        let claims = claims(&public);
        let token = mint_session_v3(&pair, &claims);
        assert!(token.starts_with("v3.") && token.len() < MAX_SESSION_TOKEN_BYTES);
        assert_eq!(session_version(&token), Ok(TokenVersion::V3));
        assert_eq!(verify_session(keys, &token, 999).unwrap(), claims);
        assert_eq!(verify_session(keys, &token, 1000), Err(Error::Expired));
        // An issuer attested without its hybrid key takes no v3 token.
        let classic = IssuerKeys {
            ed25519: &public,
            hybrid: None,
        };
        assert_eq!(
            verify_session(classic, &token, 1),
            Err(Error::Unsupported("v3 session token"))
        );
        // Its Ed25519 half alone, relabelled v2, is no v2 token: the label differs.
        let (_, rest) = token.split_once('.').unwrap();
        let (body, sig) = rest.split_once('.').unwrap();
        let ed_only = b64url(&from_b64url(sig).unwrap()[..64]);
        assert_eq!(
            verify_session(keys, &format!("v2.{body}.{ed_only}"), 1),
            Err(Error::BadSignature)
        );
        // The ML-DSA half spoiled: refused, however good the Ed25519 half.
        let mut raw = from_b64url(sig).unwrap();
        raw[100] ^= 1;
        assert_eq!(
            verify_session(keys, &format!("v3.{body}.{}", b64url(&raw)), 1),
            Err(Error::BadSignature)
        );
        // Another node's hybrid key under this node's Ed25519 key is refused.
        let other = hybrid::HybridKeyPair::from_seed(&random::<32>());
        let mixed = IssuerKeys {
            ed25519: &public,
            hybrid: Some(other.public_key()),
        };
        assert_eq!(
            verify_session(mixed, &token, 1),
            Err(Error::Mismatch("hybrid key"))
        );
        assert_eq!(
            peek_session(&"a".repeat(MAX_SESSION_TOKEN_BYTES + 1)),
            Err(Error::Malformed("session token"))
        );
    }

    #[test]
    fn api_keys_and_confirm_challenges() {
        let (key, hash) = new_api_key();
        assert!(key.starts_with("cal_"));
        assert_eq!(api_key_hash(&key), hash);
        let nonce = random::<16>();
        let a = confirm_challenge("app", "transfer", b"{\"to\":1}", &nonce);
        let b = confirm_challenge("app", "transfer", b"{\"to\":2}", &nonce);
        assert_ne!(a, b);
    }
}
