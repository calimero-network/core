//! The hybrid signature's cross-language vector
//! (`crates/identity/tests/fixtures/hybrid-signature-v1.json`): from `S =
//! 0x07 × 32`, the ML-DSA-65 seed and both public halves are pinned byte for
//! byte, and one hybrid signature over a fixed message must verify. ML-DSA
//! signing is hedged, so a signature is checked, never compared; mero-js,
//! mero-py, mero-kotlin and mero-swift repeat this file; the copies in [`COPIES`] must equal it.
//!
//! `UPDATE_HYBRID_VECTOR=1 cargo test -p calimero-identity --test hybrid_vector`
//! writes it anew (with a fresh signature).
#![allow(clippy::unwrap_used, reason = "a test")]

use std::path::PathBuf;

use calimero_identity::hybrid::{
    ml_dsa_seed, HybridKeyPair, HybridPublicKey, ED25519_PUBLIC_KEY_BYTES, PUBLIC_KEY_BYTES,
    SCHEME, SIGNATURE_BYTES,
};
use serde_json::{json, Value};

const SECRET: [u8; 32] = [7; 32];
const MESSAGE: &[u8] = b"calimero.hybrid-signature.v1 test vector\0";

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hybrid-signature-v1.json")
}

/// The SDKs' copies of the vector, which must equal core's (the update writes them too).
const COPIES: &[&str] = &[
    "sdks/clients/mero-js/src/crypto/hybrid-signature-v1.json",
    "sdks/clients/mero-kotlin/mero-core/src/test/resources/fixtures/hybrid-signature-v1.json",
    "sdks/clients/mero-swift/Tests/MeroKitTests/Fixtures/hybrid/hybrid-signature-v1.json",
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn derived() -> Value {
    let pair = HybridKeyPair::from_seed(&SECRET);
    let public = pair.public_key();
    json!({
        "scheme": SCHEME,
        "seedSalt": "calimero.hybrid-signature.v1",
        "seedInfo": "ml-dsa-65",
        "secret": hex::encode(SECRET),
        "mlDsaSeed": hex::encode(ml_dsa_seed(&SECRET)),
        "ed25519PublicKey": hex::encode(&public.as_bytes()[..ED25519_PUBLIC_KEY_BYTES]),
        "mlDsaPublicKey": hex::encode(public.ml_dsa()),
        "publicKey": hex::encode(public.as_bytes()),
        "message": hex::encode(MESSAGE),
    })
}

#[test]
fn the_hybrid_vector_is_pinned_and_its_signature_verifies() {
    if std::env::var_os("UPDATE_HYBRID_VECTOR").is_some() {
        let mut v = derived();
        let sig = HybridKeyPair::from_seed(&SECRET).sign(MESSAGE);
        v["signature"] = json!(hex::encode(sig));
        std::fs::create_dir_all(path().parent().unwrap()).unwrap();
        let text = serde_json::to_string_pretty(&v).unwrap() + "\n";
        std::fs::write(path(), &text).unwrap();
        for copy in COPIES {
            std::fs::write(repo().join(copy), &text).unwrap();
        }
    }
    let text = std::fs::read_to_string(path()).unwrap();
    for copy in COPIES {
        assert_eq!(
            std::fs::read_to_string(repo().join(copy)).unwrap(),
            text,
            "{copy} differs from core's vector"
        );
    }
    let file: Value = serde_json::from_str(&text).unwrap();
    let mut keys = file.clone();
    let signature = keys.as_object_mut().unwrap().remove("signature").unwrap();
    assert_eq!(
        keys,
        derived(),
        "the derivation moved; every SDK repeats this file"
    );
    let public =
        HybridPublicKey::from_bytes(&hex::decode(file["publicKey"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(public.as_bytes().len(), PUBLIC_KEY_BYTES);
    let signature = hex::decode(signature.as_str().unwrap()).unwrap();
    assert_eq!(signature.len(), SIGNATURE_BYTES);
    public.verify(MESSAGE, &signature).unwrap();
    // And a signature made now verifies under the pinned key too.
    public
        .verify(MESSAGE, &HybridKeyPair::from_seed(&SECRET).sign(MESSAGE))
        .unwrap();
}
