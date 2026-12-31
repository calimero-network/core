//! Each policy word: absent (every older manifest) is its default and written back absent, an
//! unknown word is refused, and the field is signed.

use serde_json::{json, Value};

use crate::test_support::{assert_signature_covers, manifest_json};
use crate::{BundleManifest, GuestPolicy, InstanceOrg, Lineage, RemovedError, UpgradeAuthority};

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

/// A release that declares `files.grants`, whatever its value, is refused.
#[test]
fn a_release_declaring_files_grants_is_refused() {
    assert_eq!(parse(json!({})).unwrap().check_removed(), Ok(()));
    for files in [
        json!({ "grants": "export" }),
        json!({ "grants": ["export"] }),
        json!({}),
    ] {
        assert_eq!(
            parse(json!({ "files": files })).unwrap().check_removed(),
            Err(RemovedError::FileGrants),
            "{files}"
        );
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

/// `visitors.presence` is a bool and the only thing under `visitors`; absent declares nothing
/// and is written back absent, so a manifest without it signs as before.
#[test]
fn visitors_presence_is_a_declared_bool() {
    let presence = |block: Value| {
        parse(json!({ "visitors": block }))
            .unwrap()
            .visitors
            .unwrap()
            .presence
    };
    assert_eq!(parse(json!({})).unwrap().visitors, None);
    assert_absent_stays_absent("visitors");
    assert!(presence(json!({ "presence": true })));
    assert!(!presence(json!({ "presence": false })));
    assert!(!presence(json!({ "events": true })));
    let events = |block: Value| {
        parse(json!({ "visitors": block }))
            .unwrap()
            .visitors
            .unwrap()
            .events
    };
    assert!(events(json!({ "events": true })));
    assert!(events(json!({ "presence": true, "events": true })));
    assert!(!events(json!({ "presence": true })));
    let bodies = |block: Value| {
        parse(json!({ "visitors": block }))
            .unwrap()
            .visitors
            .unwrap()
            .bodies
    };
    assert!(bodies(json!({ "bodies": true })));
    assert!(!bodies(json!({ "events": true })));
    for bad in [
        json!({ "presence": "yes" }),
        json!({ "events": 1 }),
        json!({ "bodies": "yes" }),
        json!({ "presence": true, "more": 1 }),
    ] {
        assert!(parse(json!({ "visitors": bad })).is_err(), "{bad}");
    }
    assert_signature_covers(
        manifest_json(
            "com.example.policy",
            json!({ "visitors": { "presence": false } }),
        ),
        "visitors",
        json!({ "presence": true }),
    );
    assert_signature_covers(
        manifest_json(
            "com.example.policy",
            json!({ "visitors": { "presence": true } }),
        ),
        "visitors",
        json!({ "presence": true, "events": true }),
    );
    assert_signature_covers(
        manifest_json(
            "com.example.policy",
            json!({ "visitors": { "presence": true } }),
        ),
        "visitors",
        json!({ "presence": true, "bodies": true }),
    );
}
