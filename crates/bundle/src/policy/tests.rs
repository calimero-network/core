//! Each policy word: absent (every older manifest) is its default and written back absent, an
//! unknown word is refused, and the field is signed.

use serde_json::{json, Value};

use crate::test_support::{assert_signature_covers, manifest_json};
use crate::{BundleManifest, FileGrants, GuestPolicy, InstanceOrg, Lineage, UpgradeAuthority};

fn parse(extra: Value) -> Result<BundleManifest, serde_json::Error> {
    serde_json::from_value(manifest_json("com.example.policy", extra))
}

/// Absent reads as `None` and is not written back.
fn assert_absent_stays_absent(field: &str) {
    let none = parse(json!({})).unwrap();
    assert!(serde_json::to_value(&none).unwrap().get(field).is_none());
}

/// An unknown word for `field` does not parse.
fn assert_refused(field: &str, word: &str) {
    assert!(parse(json!({ field: word })).is_err(), "{field}: {word}");
}

/// The signature covers `field`, set from `from` to `to`.
fn assert_signed(field: &str, from: &str, to: &str) {
    assert_signature_covers(
        manifest_json("com.example.policy", json!({ field: from })),
        field,
        json!(to),
    );
}

#[test]
fn upgrades_is_owner_unless_the_manifest_says_publisher() {
    assert_eq!(parse(json!({})).unwrap().upgrades, None);
    assert_absent_stays_absent("upgrades");
    for (word, authority) in [
        ("publisher", UpgradeAuthority::Publisher),
        ("owner", UpgradeAuthority::Owner),
    ] {
        assert_eq!(
            parse(json!({ "upgrades": word })).unwrap().upgrades,
            Some(authority)
        );
    }
    assert!(UpgradeAuthority::default().is_owner());
    assert_refused("upgrades", "everyone");
    assert_signed("upgrades", "owner", "publisher");
}

#[test]
fn instance_org_is_either_unless_the_manifest_says_otherwise() {
    assert_eq!(
        parse(json!({})).unwrap().instance_org.unwrap_or_default(),
        InstanceOrg::Either
    );
    assert_absent_stays_absent("instanceOrg");
    for (word, mode) in [
        ("standalone", InstanceOrg::Standalone),
        ("org", InstanceOrg::Org),
        ("either", InstanceOrg::Either),
    ] {
        let m = parse(json!({ "instanceOrg": word })).unwrap();
        assert_eq!(m.instance_org, Some(mode));
        assert_eq!(mode.as_str(), word);
    }
    assert_refused("instanceOrg", "personal");
    assert_signed("instanceOrg", "standalone", "either");
}

#[test]
fn guests_are_forbidden_unless_the_manifest_allows_them() {
    assert_eq!(
        parse(json!({})).unwrap().guests.unwrap_or_default(),
        GuestPolicy::Forbidden
    );
    assert_absent_stays_absent("guests");
    for (word, policy) in [
        ("allowed", GuestPolicy::Allowed),
        ("forbidden", GuestPolicy::Forbidden),
    ] {
        assert_eq!(
            parse(json!({ "guests": word })).unwrap().guests,
            Some(policy)
        );
        assert_eq!(policy.as_str(), word);
    }
    assert_refused("guests", "anyone");
    assert_signed("guests", "forbidden", "allowed");
}

#[test]
fn lineage_is_free_unless_the_manifest_pins_it() {
    assert_eq!(
        parse(json!({})).unwrap().lineage.unwrap_or_default(),
        Lineage::Free
    );
    assert_absent_stays_absent("lineage");
    for (word, lineage) in [("pinned", Lineage::Pinned), ("free", Lineage::Free)] {
        assert_eq!(
            parse(json!({ "lineage": word })).unwrap().lineage,
            Some(lineage)
        );
    }
    assert!(Lineage::default().is_free());
    assert_refused("lineage", "locked");
    assert_signed("lineage", "pinned", "free");
}

/// `files.grants` takes `export` and `public`, as a list or the single word `export`: a
/// release cannot declare a way out this node does not know, nor anything else under `files`.
#[test]
fn file_grants_are_export_and_public_only() {
    let grants = |files: Value| {
        parse(json!({ "files": files }))
            .unwrap()
            .files
            .unwrap()
            .grants
    };
    assert_eq!(parse(json!({})).unwrap().files, None);
    assert_eq!(grants(json!({ "grants": "export" })), [FileGrants::Export]);
    assert_eq!(
        grants(json!({ "grants": ["public"] })),
        [FileGrants::Public]
    );
    assert_eq!(
        grants(json!({ "grants": ["public", "export"] })),
        [FileGrants::Export, FileGrants::Public]
    );
    let both = parse(json!({ "files": { "grants": ["public", "export"] } }))
        .unwrap()
        .files
        .unwrap();
    assert!(both.declares(FileGrants::Public) && both.declares(FileGrants::Export));
    for bad in [
        json!({ "grants": "plain" }),
        json!({ "grants": ["plain"] }),
        json!({ "grants": [] }),
        json!({ "grants": ["public", "public"] }),
        json!({ "grants": "export", "more": 1 }),
    ] {
        assert!(parse(json!({ "files": bad })).is_err(), "{bad}");
    }
}

/// `bytes.egress` is a bool and the only thing under `bytes`; absent declares nothing.
#[test]
fn bytes_egress_is_a_declared_bool() {
    let egress = |block: Value| {
        parse(json!({ "bytes": block }))
            .unwrap()
            .bytes
            .unwrap()
            .egress
    };
    assert_eq!(parse(json!({})).unwrap().bytes, None);
    assert!(egress(json!({ "egress": true })));
    assert!(!egress(json!({ "egress": false })));
    for bad in [
        json!({ "egress": "yes" }),
        json!({ "egress": true, "more": 1 }),
        json!({}),
    ] {
        assert!(parse(json!({ "bytes": bad })).is_err(), "{bad}");
    }
}
