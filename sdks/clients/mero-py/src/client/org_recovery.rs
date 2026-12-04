//! Organization recovery ([Organization recovery](https://calimero-network.github.io/core/protocol/organizations/#recovery)): an
//! organization's recovery key is the hybrid `ed25519+ml-dsa-65` key of a
//! seed the owner keeps offline; the node stores the public half. The seed
//! signs here, never on a node, with core's own `calimero_identity::recovery`
//! ([Hybrid recovery keys](https://calimero-network.github.io/core/protocol/organizations/#hybrid-recovery-keys)).
//! An Ed25519 key and a v1 signature are refused by every node from
//! 1.0.0-rc.41, so neither is made here
//! ([1.0.0-rc.41: post-quantum only](https://calimero-network.github.io/core/operate/compatibility/#100-rc41-post-quantum-only)).

use calimero_identity::recovery;

use super::prelude::*;

/// A seed from its written form: 64 hex digits; `-`, whitespace and case are
/// ignored.
fn parse_seed(text: &str) -> PyResult<[u8; 32]> {
    recovery::parse_seed(text)
        .map_err(|_| PyValueError::new_err("a recovery seed is 64 hex digits"))
}

#[pymethods]
impl PyCloudClient {
    /// A new recovery seed, as the owner writes it down (64 hex digits in
    /// groups of eight). Keep it offline; give the organization only
    /// `recovery_public_key(seed)`.
    #[staticmethod]
    fn new_recovery_seed() -> String {
        recovery::seed_text(&recovery::new_recovery_seed())
    }

    /// The hybrid public key (`ed25519+ml-dsa-65`, 1984 bytes, base64url) of
    /// a recovery seed: what the organization stores (`create_org(..,
    /// recovery_key=)`, `set_recovery_key`).
    #[staticmethod]
    fn recovery_public_key(seed: &str) -> PyResult<String> {
        Ok(recovery::recovery_hybrid_public(&parse_seed(seed)?))
    }

    /// The seed's hybrid signature (base64url, over
    /// `calimero.org-recovery.v2`) handing `org` to `account` under `nonce`,
    /// as `start_recovery` sends it.
    #[staticmethod]
    fn sign_recovery(seed: &str, org: &str, account: &str, nonce: &str) -> PyResult<String> {
        if nonce.is_empty() || nonce.len() > recovery::MAX_RECOVERY_NONCE_BYTES {
            return Err(PyValueError::new_err("a recovery nonce is 1 to 64 bytes"));
        }
        Ok(recovery::sign_recovery_v2(
            &parse_seed(seed)?,
            org,
            account,
            nonce,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Core's `crates/identity/tests/fixtures/org-recovery-v2.json`: the seed
    /// makes its hybrid key, and a signature made here verifies under it.
    #[test]
    fn the_bytes_match_core() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../crates/identity/tests/fixtures/org-recovery-v2.json"
        );
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let f = |k: &str| v[k].as_str().unwrap();
        let key = PyCloudClient::recovery_public_key(f("seedText")).unwrap();
        assert_eq!(key, f("publicKey"));
        let sig = PyCloudClient::sign_recovery(f("seedText"), f("org"), f("account"), f("nonce"))
            .unwrap();
        recovery::verify_recovery(&key, f("org"), f("account"), f("nonce"), &sig).unwrap();
        assert!(PyCloudClient::sign_recovery(f("seedText"), "o", "a", "").is_err());

        let text = PyCloudClient::new_recovery_seed();
        assert_eq!(text.len(), 71);
        assert!(PyCloudClient::recovery_public_key(&text.to_uppercase()).is_ok());
        assert!(PyCloudClient::recovery_public_key(&text[..70]).is_err());
    }
}
