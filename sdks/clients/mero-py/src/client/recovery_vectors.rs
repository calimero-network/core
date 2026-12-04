//! `tests/fixtures/recovery-binding-rust.json` is what `recovery.py`'s
//! `hybrid_receipt_key_binding` must compute: this checks that core's own
//! `calimero_client::attest::hybrid_receipt_key_binding` computes it too, so
//! the Python side is held to core's bytes, not to itself.

use calimero_client::attest::{hybrid_receipt_key_binding, Governance};
use calimero_identity::hybrid::HybridPublicKey;

#[test]
fn the_hybrid_binding_python_checks_is_cores() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/recovery-binding-rust.json"
    );
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let key =
        HybridPublicKey::from_bytes(&hex::decode(v["signingKeyHybrid"].as_str().unwrap()).unwrap())
            .unwrap();
    let governance: Governance = serde_json::from_value(v["governance"].clone()).unwrap();
    let binding = hybrid_receipt_key_binding(
        &key,
        &governance,
        v["cluster"].as_str().unwrap(),
        v["node"].as_u64().unwrap(),
    );
    assert_eq!(hex::encode(binding), v["binding"].as_str().unwrap());
}
