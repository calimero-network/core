use super::*;
use ed25519_dalek::{Signer, SigningKey, Verifier};

#[test]
fn a_signer_id_is_an_ed25519_did_key_in_one_spelling() {
    let id = derive_signer_id_did_key(&[7; 32]);
    assert!(is_signer_id_did_key(&id));
    assert!(is_signer_id_did_key(DEV_SIGNER_ID));
    let x25519 = format!(
        "did:key:z{}",
        bs58::encode([[0xec, 0x01].as_slice(), &[7; 32]].concat()).into_string()
    );
    let over_long = format!("{id}{}", "z".repeat(4096));
    for bad in [
        over_long.as_str(),
        &id[..20],
        "did:key:z",
        "did:key:zUpgradeOperator",
        &id[..id.len() - 1],
        &id.replacen("did:key:z", "did:key:", 1),
        &x25519,
    ] {
        assert!(!is_signer_id_did_key(bad), "{bad}");
    }
}

fn create_test_manifest(
    package: &str,
    version: &str,
    signer_id: Option<&str>,
) -> serde_json::Value {
    let mut manifest = serde_json::json!({
        "version": "1.0",
        "package": package,
        "appVersion": version,
        "minRuntimeVersion": "1.0.0",
        "resources": [
            {
                "role": "executable",
                "path": "app.wasm",
                "hash": "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f0a1b2",
                "size": 1024
            }
        ]
    });

    if let Some(sid) = signer_id {
        manifest["signerId"] = serde_json::Value::String(sid.to_string());
    }

    manifest
}

/// Signs `manifest` as it stands, Ed25519 and hybrid, leaving its `signerId` (or its lack)
/// alone.
fn sign_manifest(manifest: &mut serde_json::Value, signing_key: &SigningKey) -> Result<()> {
    manifest["signature"] = signature_block(signing_key, &canonicalize_manifest(manifest)?);
    Ok(())
}

#[test]
fn a_signer_id_is_a_stable_did_key() {
    let pubkey: [u8; 32] = [
        0x3b, 0x6a, 0x27, 0xbc, 0xce, 0xb6, 0xa4, 0x2d, 0x62, 0xa3, 0xa8, 0xd0, 0x2a, 0x6f, 0x0d,
        0x73, 0x65, 0x32, 0x15, 0x77, 0x1d, 0xe2, 0x43, 0xa6, 0x3a, 0xc0, 0x48, 0xa1, 0x8b, 0x59,
        0xda, 0x29,
    ];

    let signer_id = derive_signer_id_did_key(&pubkey);

    assert!(signer_id.starts_with("did:key:z"));
    assert!(signer_id.len() > 10);

    let signer_id_2 = derive_signer_id_did_key(&pubkey);
    assert_eq!(signer_id, signer_id_2);
}

#[test]
fn the_canonical_form_drops_the_signature() {
    let manifest = serde_json::json!({
        "version": "1.0",
        "package": "com.example.app",
        "signature": {
            "algorithm": "ed25519",
            "publicKey": "test",
            "signature": "test"
        }
    });

    let canonical = canonicalize_manifest(&manifest).unwrap();
    let canonical_str = String::from_utf8(canonical).unwrap();

    assert!(!canonical_str.contains("signature"));
    assert!(canonical_str.contains("package"));
    assert!(canonical_str.contains("version"));
}

#[test]
fn the_canonical_form_drops_underscore_fields() {
    let manifest = serde_json::json!({
        "version": "1.0",
        "package": "com.example.app",
        "_binary": "some_value",
        "_overwrite": true
    });

    let canonical = canonicalize_manifest(&manifest).unwrap();
    let canonical_str = String::from_utf8(canonical).unwrap();

    assert!(!canonical_str.contains("_binary"));
    assert!(!canonical_str.contains("_overwrite"));
}

// serde_json prints these numbers differently (and keeps key order with `preserve_order`),
// so plain serialization cannot pass for canonicalization.
#[test]
fn the_canonical_form_is_rfc_8785() {
    let manifest: serde_json::Value =
        serde_json::from_str(r#"{"z_field": 1.0, "a_field": [2.50, 1e3], "m_field": "middle"}"#)
            .unwrap();

    let canonical = canonicalize_manifest(&manifest).unwrap();

    assert_eq!(
        String::from_utf8(canonical).unwrap(),
        r#"{"a_field":[2.5,1000],"m_field":"middle","z_field":1}"#
    );
}

#[test]
fn a_public_key_decodes_from_base64url() {
    let signing_key = SigningKey::generate(&mut rand::rng());
    let public_key = signing_key.verifying_key();

    let encoded = URL_SAFE_NO_PAD.encode(public_key.as_bytes());
    let decoded = decode_public_key(&encoded).unwrap();

    assert_eq!(decoded, *public_key.as_bytes());
}

#[test]
fn a_short_public_key_is_refused() {
    let short_key = URL_SAFE_NO_PAD.encode([0u8; 16]);
    let result = decode_public_key(&short_key);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("invalid public key length"));
}

#[test]
fn a_signature_decodes_from_base64url() {
    let sig_bytes = [0u8; 64];
    let encoded = URL_SAFE_NO_PAD.encode(sig_bytes);
    let decoded = decode_signature(&encoded).unwrap();
    assert_eq!(decoded, sig_bytes);
}

#[test]
fn a_short_signature_is_refused() {
    let short_sig = URL_SAFE_NO_PAD.encode([0u8; 32]);
    let result = decode_signature(&short_sig);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("invalid signature length"));
}

#[test]
fn a_signature_over_another_message_is_refused() {
    let signing_key = SigningKey::generate(&mut rand::rng());
    let message = b"test message";
    let wrong_message = b"wrong message";

    let signature = signing_key.sign(message);

    let result = verify_ed25519(
        &signature.to_bytes(),
        signing_key.verifying_key().as_bytes(),
        wrong_message,
    );

    assert!(result.is_err());
}

#[test]
fn a_small_order_public_key_is_refused() {
    // Identity point with R = identity, S = 0 satisfies the equation for any message;
    // only strict verification refuses it.
    let mut identity = [0u8; 32];
    identity[0] = 1;
    let mut signature = [0u8; 64];
    signature[..32].copy_from_slice(&identity);

    let key = VerifyingKey::from_bytes(&identity).unwrap();
    assert!(
        key.verify(b"any message", &Signature::from_bytes(&signature))
            .is_ok(),
        "precondition: non-strict verification accepts this forgery"
    );

    let result = verify_ed25519(&signature, &identity, b"any message");
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Ed25519 signature verification failed"));
}

#[test]
fn a_signed_manifest_verifies_as_its_signer() {
    let signing_key = SigningKey::generate(&mut rand::rng());
    let signer_id = derive_signer_id_did_key(signing_key.verifying_key().as_bytes());

    let mut manifest = create_test_manifest("com.example.app", "1.0.0", Some(&signer_id));

    sign_manifest(&mut manifest, &signing_key).unwrap();

    let result = verify_manifest_signature(&manifest);
    assert!(result.is_ok());

    let verification = result.unwrap();
    assert_eq!(verification.signer_id, signer_id);
}

#[test]
fn an_unsigned_manifest_is_refused() {
    let manifest = create_test_manifest("com.example.app", "1.0.0", None);

    let result = verify_manifest_signature(&manifest);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("missing required 'signature' field"));
}

#[test]
fn another_algorithm_is_refused() {
    let signing_key = SigningKey::generate(&mut rand::rng());
    let signer_id = derive_signer_id_did_key(signing_key.verifying_key().as_bytes());
    let mut manifest = create_test_manifest("com.example.app", "1.0.0", Some(&signer_id));
    manifest["signature"] = serde_json::json!({
        "algorithm": "rsa",
        "publicKey": "test",
        "signature": "test"
    });

    let result = verify_manifest_signature(&manifest);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("unsupported signature algorithm"));
}

#[test]
fn a_manifest_without_a_signer_id_is_refused() {
    let signing_key = SigningKey::generate(&mut rand::rng());
    let mut manifest = create_test_manifest("com.example.app", "1.0.0", None);
    sign_manifest(&mut manifest, &signing_key).unwrap();

    let result = verify_manifest_signature(&manifest);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("missing required signerId field"));
}

#[test]
fn a_signer_id_another_key_derives_is_refused() {
    let signing_key = SigningKey::generate(&mut rand::rng());

    let mut manifest = create_test_manifest(
        "com.example.app",
        "1.0.0",
        Some("did:key:z6MkWRONGKEY123456789"),
    );

    sign_manifest(&mut manifest, &signing_key).unwrap();

    let result = verify_manifest_signature(&manifest);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("signerId mismatch"));
}

#[test]
fn a_manifest_changed_after_signing_is_refused() {
    let signing_key = SigningKey::generate(&mut rand::rng());
    let signer_id = derive_signer_id_did_key(signing_key.verifying_key().as_bytes());

    let mut manifest = create_test_manifest("com.example.app", "1.0.0", Some(&signer_id));

    sign_manifest(&mut manifest, &signing_key).unwrap();

    manifest["appVersion"] = serde_json::Value::String("2.0.0".to_string());

    let result = verify_manifest_signature(&manifest);
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("signature verification failed"));
}

/// The same vector is pinned in the registry's verifier tests, so the two
/// implementations cannot drift apart on what is signed.
#[test]
fn the_signing_payload_matches_the_cross_implementation_vector() {
    let manifest = create_test_manifest("com.example.app", "1.0.0", None);
    let canonical = canonicalize_manifest(&manifest).unwrap();
    assert_eq!(
        String::from_utf8(canonical.clone()).unwrap(),
        r#"{"appVersion":"1.0.0","minRuntimeVersion":"1.0.0","package":"com.example.app","resources":[{"hash":"a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f0a1b2","path":"app.wasm","role":"executable","size":1024}],"version":"1.0"}"#
    );

    assert_eq!(
        hex::encode(compute_bundle_hash(&canonical)),
        "3dec7675feff863a1346c157e74ace6b77aaaf3483f2a35ecd419463c54f52a8"
    );
    let payload = compute_signing_payload(&canonical);
    assert_eq!(
        hex::encode(payload),
        "ce52b6437aa6e385d6ca6704775a2c7a89a5623e4f9520a7e411628d0ccf6c70"
    );

    let signing_key = SigningKey::from_bytes(&[7u8; 32]);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(signing_key.verifying_key().as_bytes()),
        "6kpsY-KcUgq-9VB7Ey7F-ZVHdq6-vnuSQh7qaRRG0iw"
    );
    assert_eq!(
        URL_SAFE_NO_PAD.encode(signing_key.sign(&payload).to_bytes()),
        "E-QrACBF4wcY_y90BgszUPa8Gu2MD1fPycE_PkLnue3iFMXzCXTRYmNUJSBbq7IBoBSYDh81dBr-RyJzIOaXCw"
    );
}

/// A signature over the bare SHA-256 of the canonical manifest, the way
/// signers worked before the payload carried a domain tag.
#[test]
fn an_untagged_signature_is_refused() {
    let signing_key = SigningKey::from_bytes(&[7u8; 32]);
    let signer_id = derive_signer_id_did_key(signing_key.verifying_key().as_bytes());
    let mut manifest = create_test_manifest("com.example.app", "1.0.0", Some(&signer_id));

    let untagged_payload = compute_bundle_hash(&canonicalize_manifest(&manifest).unwrap());
    manifest["signature"] = ed25519_block(&signing_key, &untagged_payload);

    let err = verify_manifest_signature(&manifest).unwrap_err();
    assert!(
        format!("{err:#}").contains("signature verification failed"),
        "got: {err:#}"
    );
}

#[test]
fn a_bundle_hash_formats_as_lowercase_hex() {
    let hash: [u8; 32] = [
        0xa1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6, 0xa7, 0xb8, 0xc9, 0xd0, 0xe1, 0xf2, 0xa3, 0xb4, 0xc5,
        0xd6, 0xe7, 0xf8, 0xa9, 0xb0, 0xc1, 0xd2, 0xe3, 0xf4, 0xa5, 0xb6, 0xc7, 0xd8, 0xe9, 0xf0,
        0xa1, 0xb2,
    ];

    let formatted = format_bundle_hash(&hash);

    assert_eq!(formatted.len(), 64);
    assert!(formatted.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(formatted.chars().all(|c| !c.is_uppercase()));
}

#[test]
fn a_hybrid_signature_verifies_beside_the_ed25519_one() {
    let key = SigningKey::from_bytes(&[9; 32]);
    let mut manifest = create_test_manifest("com.example.app", "1.0.0", None);
    let signer_id = sign_manifest_json(&mut manifest, &key).unwrap();
    let verified = verify_manifest_signature(&manifest).unwrap();
    assert_eq!(verified.signer_id, signer_id);
    let hybrid = &manifest["signature"]["hybrid"];
    assert_eq!(hybrid["algorithm"], HYBRID_ALGORITHM);
    assert_eq!(
        Some(verified.hybrid_key.as_str()),
        hybrid["publicKey"].as_str(),
        "the verified hybrid key is the manifest's"
    );
}

/// A manifest signed with Ed25519 alone (no `signature.hybrid`), as a signer before
/// hybrid signatures wrote it, is refused `HybridSignatureRequired` though its Ed25519
/// signature verifies: so is one whose hybrid signature was stripped.
#[test]
fn a_manifest_without_a_hybrid_signature_is_refused() {
    let key = SigningKey::from_bytes(&[9; 32]);
    let mut manifest = create_test_manifest("com.example.app", "1.0.0", None);
    let _ = sign_manifest_json(&mut manifest, &key).unwrap();
    let _ = manifest["signature"]
        .as_object_mut()
        .unwrap()
        .remove("hybrid");
    let canonical = canonicalize_manifest(&manifest).unwrap();
    let ed25519 = decode_signature(manifest["signature"]["signature"].as_str().unwrap()).unwrap();
    verify_ed25519(
        &ed25519,
        key.verifying_key().as_bytes(),
        &compute_signing_payload(&canonical),
    )
    .unwrap();
    let err = verify_manifest_signature(&manifest).unwrap_err();
    assert!(
        err.downcast_ref::<HybridSignatureRequired>().is_some(),
        "{err:#}"
    );
}

#[test]
fn a_hybrid_signature_that_does_not_verify_refuses_the_manifest() {
    let key = SigningKey::from_bytes(&[9; 32]);
    let mut manifest = create_test_manifest("com.example.app", "1.0.0", None);
    let _ = sign_manifest_json(&mut manifest, &key).unwrap();
    let sig = URL_SAFE_NO_PAD
        .decode(
            manifest["signature"]["hybrid"]["signature"]
                .as_str()
                .unwrap(),
        )
        .unwrap();

    // The ML-DSA half spoiled.
    let mut bad = sig.clone();
    bad[100] ^= 1;
    let mut m = manifest.clone();
    m["signature"]["hybrid"]["signature"] = URL_SAFE_NO_PAD.encode(&bad).into();
    assert!(verify_manifest_signature(&m).is_err());

    // Another seed's hybrid key and signature beside this key's Ed25519 signature.
    let mut other = create_test_manifest("com.example.app", "1.0.0", None);
    let _ = sign_manifest_json(&mut other, &SigningKey::from_bytes(&[8; 32])).unwrap();
    let mut m = manifest.clone();
    m["signature"]["hybrid"] = other["signature"]["hybrid"].clone();
    let err = verify_manifest_signature(&m).unwrap_err().to_string();
    assert!(err.contains("Ed25519 half"), "{err}");

    // An algorithm it does not know.
    let mut m = manifest;
    m["signature"]["hybrid"]["algorithm"] = "ed25519+ml-dsa-87".into();
    assert!(verify_manifest_signature(&m).is_err());
}

/// A hybrid-signed manifest every other verifier (mero-js, the registry) repeats:
/// `crates/bundle/tests/fixtures/hybrid-manifest-v1.json`, signed by the seed `[7; 32]`.
/// `UPDATE_HYBRID_MANIFEST=1 cargo test -p calimero-bundle --lib hybrid_manifest_vector`
/// writes it anew.
#[test]
fn the_hybrid_manifest_vector_verifies() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/hybrid-manifest-v1.json"
    );
    let key = SigningKey::from_bytes(&[7; 32]);
    if std::env::var_os("UPDATE_HYBRID_MANIFEST").is_some() {
        let mut manifest = create_test_manifest("com.example.app", "1.0.0", None);
        let _ = sign_manifest_json(&mut manifest, &key).unwrap();
        std::fs::write(
            path,
            serde_json::to_string_pretty(&manifest).unwrap() + "\n",
        )
        .unwrap();
    }
    let text = std::fs::read_to_string(path).unwrap();
    // mero-js's copy (`src/package/fixtures/`), which its tests verify.
    let copy = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../sdks/clients/mero-js/src/package/fixtures/hybrid-manifest-v1.json"
    );
    if std::env::var_os("UPDATE_HYBRID_MANIFEST").is_some() {
        std::fs::write(copy, &text).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(copy).unwrap(),
        text,
        "mero-js's copy is not core's vector"
    );
    let manifest: serde_json::Value = serde_json::from_str(&text).unwrap();
    let canonical = canonicalize_manifest(&manifest).unwrap();
    assert_eq!(
        hex::encode(compute_hybrid_signing_payload(&canonical)),
        "f520b3857a16643295d347b02d3544d1e91f21b6180bfd31882273d09d9cec68"
    );
    let verified = verify_manifest_signature(&manifest).unwrap();
    assert_eq!(
        verified.hybrid_key,
        URL_SAFE_NO_PAD.encode(crate::hybrid_public_key(&[7; 32]))
    );
}
