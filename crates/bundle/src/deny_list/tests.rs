use ed25519_dalek::SigningKey;
use serde_json::json;

use super::*;

fn entry(package: &str, version: &str) -> DenyEntry {
    DenyEntry {
        package: package.to_owned(),
        version: version.to_owned(),
        reason: Some("never promoted".to_owned()),
    }
}

/// A list signed by calimero-network/apps `scripts/deny-list.mjs sign` (key seed `[9; 32]`),
/// the signer the release workflow runs: it verifies here byte for byte.
#[test]
fn a_list_signed_by_the_apps_repo_verifies() {
    let doc: serde_json::Value =
        serde_json::from_str(include_str!("apps-signed.json")).expect("vector is JSON");
    let list = verify_deny_list(&doc).expect("the apps repo's list verifies");
    let key = SigningKey::from_bytes(&[9; 32]);
    assert_eq!(
        list.signer_id,
        derive_signer_id_did_key(key.verifying_key().as_bytes())
    );
    assert_eq!(list.sequence, 2);
    assert_eq!(
        list.denies("com.calimero.kv-store", "0.0.99-rc.1")
            .and_then(|e| e.reason.as_deref()),
        Some("never promoted: ünïcode")
    );
    assert!(list.denies("com.calimero.chat", "3.1.2").is_some());
    assert!(list.denies("com.calimero.chat", "3.1.3").is_none());

    // And this side's signer makes the very same document.
    let resigned = sign_deny_list(2, &list.entries, &key).expect("signs");
    assert_eq!(resigned, doc);
}

#[test]
fn a_tampered_list_is_refused() {
    let key = SigningKey::from_bytes(&[3; 32]);
    let doc = sign_deny_list(4, &[entry("com.a", "1.0.0"), entry("com.b", "2.0.0")], &key)
        .expect("signs");
    let _ok = verify_deny_list(&doc).expect("verifies as signed");

    // A registry that strips an entry, or lowers the sequence, breaks the signature.
    let mut stripped = doc.clone();
    let _gone = stripped["entries"].as_array_mut().expect("array").remove(1);
    assert!(verify_deny_list(&stripped).is_err());
    let mut older = doc.clone();
    older["sequence"] = json!(3);
    assert!(verify_deny_list(&older).is_err());

    // Another key cannot claim the signer.
    let other = SigningKey::from_bytes(&[4; 32]);
    let mut claimed = sign_deny_list(4, &[], &other).expect("signs");
    claimed["signerId"] = doc["signerId"].clone();
    assert!(verify_deny_list(&claimed).is_err());
}

#[test]
fn a_bundle_manifest_signature_is_not_a_list_signature() {
    let key = SigningKey::from_bytes(&[5; 32]);
    let mut doc = json!({
        "kind": DENY_LIST_KIND,
        "schema": DENY_LIST_SCHEMA,
        "sequence": 1,
        "entries": [],
    });
    // The manifest signer signs the same canonical bytes under the manifest's domain tag.
    let _signer = crate::sign_manifest_json(&mut doc, &key).expect("signs");
    assert!(verify_deny_list(&doc).is_err());
}

#[test]
fn a_malformed_list_is_refused() {
    let key = SigningKey::from_bytes(&[6; 32]);
    let sign = |seq, entries: &[DenyEntry]| sign_deny_list(seq, entries, &key).expect("signs");

    let dup = sign(1, &[entry("com.a", "1.0.0"), entry("com.a", "1.0.0")]);
    assert!(verify_deny_list(&dup).is_err());
    assert!(verify_deny_list(&sign(0, &[])).is_err());

    let mut later_schema = sign(1, &[]);
    later_schema["schema"] = json!(2);
    assert!(verify_deny_list(&later_schema).is_err());

    // Closed input: an unknown field is refused even when the signer signed it; an unsigned
    // `_` field is not part of the document.
    let mut extra = sign(1, &[]);
    extra["note"] = json!("unknown");
    assert!(verify_deny_list(&extra).is_err());
    let mut underscored = sign(1, &[]);
    underscored["_cache"] = json!("unsigned");
    let _ok = verify_deny_list(&underscored).expect("an unsigned `_` field is ignored");
    let mut entry_extra = sign(1, &[]);
    entry_extra["entries"] = json!([{ "package": "com.a", "version": "1.0.0", "x": 1 }]);
    assert!(verify_deny_list(&entry_extra).is_err());

    let mut unsigned = sign(1, &[]);
    let _sig = unsigned
        .as_object_mut()
        .expect("object")
        .remove("signature");
    assert!(verify_deny_list(&unsigned).is_err());
}
