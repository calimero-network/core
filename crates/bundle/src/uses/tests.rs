use serde_json::{json, Value};

use crate::test_support::{manifest_json, merged};
use crate::{BundleManifest, UseMode, UsesError, MAX_USES};

fn with_uses(uses: Value) -> BundleManifest {
    serde_json::from_value(manifest_json("com.example.notes", json!({ "uses": uses }))).unwrap()
}

fn refused(uses: Value) -> UsesError {
    with_uses(uses).check_uses().unwrap_err()
}

/// A `kv` reference to `com.calimero.confidential-kv` at `^0.1`, with `extra` fields.
fn kv(extra: Value) -> Value {
    let reference = json!({ "package": "com.calimero.confidential-kv", "range": "^0.1" });
    json!({ "kv": merged(reference, extra) })
}

/// A release names the apps it calls: the package, a semver range, the locked release inside
/// it and its ABI digest; `create` unless it says `attach`.
#[test]
fn a_release_declares_the_apps_it_uses() {
    let abi = format!("sha256:{}", "a".repeat(64));
    let ok = with_uses(json!({
        "kv": { "package": "com.calimero.confidential-kv", "range": "^0.1", "version": "0.1.3", "abi": abi },
        "calendar": { "package": "com.example.calendar", "range": ">=2, <3", "mode": "attach" },
    }));
    assert_eq!(ok.check_uses(), Ok(()));
    let uses = ok.uses.as_ref().unwrap();
    assert_eq!(uses["kv"].mode, UseMode::Create);
    assert_eq!(uses["calendar"].mode, UseMode::Attach);
    let again: BundleManifest = serde_json::from_value(serde_json::to_value(&ok).unwrap()).unwrap();
    assert_eq!(again.uses, ok.uses);
    assert!(serde_json::to_value(&ok).unwrap()["uses"]["kv"]
        .get("methods")
        .is_none());
}

#[test]
fn each_reference_is_checked_field_by_field() {
    assert!(matches!(
        refused(kv(json!({ "version": "0.2.0" }))),
        UsesError::VersionOutsideRange { .. }
    ));
    assert!(matches!(
        refused(kv(json!({ "range": "not a range" }))),
        UsesError::BadRange { .. }
    ));
    assert!(matches!(
        refused(kv(json!({ "abi": "sha256:XYZ" }))),
        UsesError::BadAbi(_)
    ));
    assert!(matches!(
        refused(kv(json!({ "package": "com.example.notes" }))),
        UsesError::SelfReference(_)
    ));
    assert!(matches!(
        refused(kv(json!({ "package": "" }))),
        UsesError::BadPackage(_)
    ));
    assert!(matches!(
        refused(json!({ "Kv": { "package": "p", "range": "^1" } })),
        UsesError::BadName(_)
    ));
    let many: serde_json::Map<String, Value> = (0..=MAX_USES)
        .map(|i| {
            (
                format!("a{i}"),
                json!({ "package": format!("p{i}"), "range": "^1" }),
            )
        })
        .collect();
    assert_eq!(refused(Value::Object(many)), UsesError::TooMany);
}

/// The methods it calls as the person: method names, distinct, none of the node's.
#[test]
fn methods_called_as_the_person_are_distinct_app_methods() {
    let calls = with_uses(kv(json!({ "methods": ["get", "set_if", "listEvents"] })));
    assert_eq!(calls.check_uses(), Ok(()));
    assert_eq!(calls.uses.as_ref().unwrap()["kv"].methods.len(), 3);
    for methods in [
        json!(["__secret_set"]),
        json!(["get", "get"]),
        json!(["9lives"]),
        json!(["has space"]),
    ] {
        assert!(
            matches!(
                refused(kv(json!({ "methods": methods }))),
                UsesError::BadMethods(_)
            ),
            "{methods}"
        );
    }
}

#[test]
fn an_unknown_mode_or_key_does_not_read_and_none_is_not_written() {
    let bad: Result<BundleManifest, _> = serde_json::from_value(manifest_json(
        "p",
        json!({ "uses": { "kv": { "package": "q", "range": "^1", "mode": "borrow" } } }),
    ));
    assert!(bad.is_err());
    let none = with_uses(Value::Null);
    assert_eq!(none.check_uses(), Ok(()));
    assert!(serde_json::to_value(&none).unwrap().get("uses").is_none());
}
