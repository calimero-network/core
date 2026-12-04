//! File-byte charges and the quota they count against: the [`super::super::compute`] area.

use super::*;

fn charge(app: &str, delta: i64) -> SystemCmd {
    SystemCmd::ChargeFileBytes {
        app_id: app.into(),
        delta,
    }
}

#[test]
fn file_bytes_are_granted_up_to_the_quota_across_the_payers_apps() {
    let mut m = machine_with_apps(100, &[("a", Some("org")), ("b", Some("org")), ("c", None)]);
    let _ok = m.run_unproven(charge("a", 60)).unwrap();
    let _ok = m.run_unproven(charge("b", 40)).unwrap();
    assert_eq!(m.state.file_bytes("org"), 100);

    let refused = m.run_unproven(charge("a", 1)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    assert_eq!(m.state.file_bytes("org"), 100, "a refusal changes nothing");

    // Another payer has its own quota.
    let _ok = m.run_unproven(charge("c", 100)).unwrap();
    assert_eq!(m.state.file_bytes("p-alice"), 100);
    assert!(m.run_unproven(charge("nobody", 1)).is_err());
}

#[test]
fn a_refund_frees_room_and_stops_at_zero() {
    let mut m = machine_with_apps(100, &[("a", Some("org")), ("b", Some("org"))]);
    let _ok = m.run_unproven(charge("a", 100)).unwrap();
    assert!(m.run_unproven(charge("b", 1)).is_err());
    let _ok = m.run_unproven(charge("a", -30)).unwrap();
    let _ok = m.run_unproven(charge("b", 30)).unwrap();
    assert_eq!(m.state.file_bytes("org"), 100);

    let _ok = m.run_unproven(charge("a", -1_000)).unwrap();
    assert!(!m.state.apps.app_file_bytes.contains_key("a"));
    assert_eq!(
        m.state.apps.app_file_bytes["b"], 30,
        "another app's bytes stay"
    );
}

#[test]
fn deleting_an_app_or_an_org_frees_its_files() {
    let mut m = machine_with_apps(100, &[("a", Some("org")), ("b", Some("org")), ("c", None)]);
    for app in ["a", "b", "c"] {
        let _ok = m.run_unproven(charge(app, 10)).unwrap();
    }
    let _ok = m
        .run_unproven(SystemCmd::DeleteApp {
            app_id: "a".into(),
            actor: "alice".into(),
            owner_in_org: true,
            owner_in_team: true,
            members: None,
        })
        .unwrap();
    assert_eq!(m.state.file_bytes("org"), 10);
    assert!(!m.state.apps.app_file_bytes.contains_key("a"));

    let _prev = m.state.orgs.records.insert(
        "org".into(),
        serde_json::from_value(json!({
            "orgId": "org", "name": "O", "members": { "alice": "owner" }, "teams": {}
        }))
        .unwrap(),
    );
    let _ok = m
        .run_unproven(SystemCmd::DeleteOrg {
            org: "org".into(),
            actor: "alice".into(),
            consent: serde_json::Value::Null,
            at: 0,
        })
        .unwrap();
    assert_eq!(m.state.file_bytes("org"), 0);
    assert_eq!(
        m.state.apps.app_file_bytes.len(),
        1,
        "only the personal app's"
    );
}

#[test]
fn the_file_quota_defaults_to_fifty_gigabytes_and_reads_from_old_state() {
    assert_eq!(Quotas::default().max_file_bytes_per_org, 50_000_000_000);
    let old: Quotas = serde_json::from_value(json!({ "maxAccounts": 7 })).unwrap();
    assert_eq!(old.max_file_bytes_per_org, 50_000_000_000);
    assert_eq!(
        serde_json::to_value(&old).unwrap()["maxFileBytesPerOrg"],
        json!(50_000_000_000u64)
    );
    let old_state: SystemState = serde_json::from_value(json!({
        "nodes": {}, "apps": {}, "nextGroup": 1, "bundles": {}, "accounts": {},
        "credentials": {}, "apiKeys": {}, "refresh": {}, "revokedSessions": [],
        "sessionKeys": [], "orgs": {}, "invites": {}
    }))
    .unwrap();
    assert!(old_state.apps.app_file_bytes.is_empty());
}

/// The per-payer totals equal the sum over the apps' bytes.
fn assert_totals_are_sums(s: &SystemState) {
    let mut sums = std::collections::BTreeMap::new();
    for (id, bytes) in &*s.apps.app_file_bytes {
        let payer = crate::usage::payer(&s.apps.records[id]);
        *sums.entry(payer).or_insert(0u64) += bytes;
    }
    assert_eq!(s.apps.payer_file_bytes, sums);
}

#[test]
fn the_payer_totals_always_equal_the_sum_over_the_apps() {
    let mut m = machine_with_apps(
        1_000,
        &[("a", Some("org")), ("b", Some("org")), ("c", None)],
    );
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_unproven(account("bob")).unwrap();
    let steps = [
        charge("a", 100),
        charge("b", 50),
        charge("c", 70),
        charge("a", -30),
    ];
    for step in steps {
        let _ok = m.run_unproven(step).unwrap();
        assert_totals_are_sums(&m.state);
    }
    let _ok = m.run_unproven(charge("b", -500)).unwrap();
    assert_totals_are_sums(&m.state);
    let _ok = m
        .run_unproven(SystemCmd::TransferApp {
            app_id: "c".into(),
            to: "bob".into(),
            actor: "alice".into(),
            consent: serde_json::Value::Null,
            owner_in_org: true,
            owner_in_team: true,
            org: None,
        })
        .unwrap();
    assert_totals_are_sums(&m.state);
    // To bob's personal organization, which pays its files now.
    assert_eq!(m.state.file_bytes("p-bob"), 70);
    assert_eq!(m.state.file_bytes("p-alice"), 0);
    let _ok = m
        .run_unproven(SystemCmd::DeleteApp {
            app_id: "a".into(),
            actor: "alice".into(),
            owner_in_org: true,
            owner_in_team: true,
            members: None,
        })
        .unwrap();
    assert_totals_are_sums(&m.state);
    assert!(!m.state.apps.payer_file_bytes.contains_key("org"));
}

#[test]
fn a_personal_app_moves_only_to_an_owner_whose_quota_holds_its_files() {
    let mut m = machine_with_apps(100, &[("a", None), ("b", None)]);
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_unproven(account("bob")).unwrap();
    let _ok = m.run_unproven(charge("a", 80)).unwrap();
    // Bob holds 50 bytes in an app of his own.
    let mut bobs = m.state.apps.records["b"].clone();
    bobs.owner = "bob".into();
    bobs.org = "p-bob".into();
    let _prev = m.state.apps.records.insert("b".into(), bobs);
    let _ok = m.run_unproven(charge("b", 50)).unwrap();
    let transfer = SystemCmd::TransferApp {
        app_id: "a".into(),
        to: "bob".into(),
        actor: "alice".into(),
        consent: serde_json::Value::Null,
        owner_in_org: true,
        owner_in_team: true,
        org: None,
    };
    let refused = m.run_unproven(transfer.clone()).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    assert_eq!(m.state.apps.records["a"].owner, "alice");
    let _ok = m.run_unproven(charge("b", -50)).unwrap();
    let _ok = m.run_unproven(transfer).unwrap();
    assert_eq!(m.state.file_bytes("p-bob"), 80);
}

#[test]
fn state_with_no_compute_use_writes_no_compute_keys() {
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    let before = serde_json::to_value(&m.state).unwrap();
    for key in ["compute", "nextRunSeq", "runGrants", "releasedRuns"] {
        assert!(before.get(key).is_none(), "{key} in {before}");
    }
}
