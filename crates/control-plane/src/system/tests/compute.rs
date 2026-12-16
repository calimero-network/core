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
            members: Vec::new(),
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
        let app = &s.apps.records[id];
        let payer = s.quota_payer(app);
        if let Some(customer) = s.customer_of(app) {
            *sums
                .entry(crate::usage::share_key(&payer, &customer))
                .or_insert(0u64) += bytes;
        }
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
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("p-alice")
        .unwrap()
        .members
        .insert("bob".into(), crate::types::OrgRole::Member);
    let _ok = m
        .run_unproven(SystemCmd::TransferApp {
            app_id: "c".into(),
            to: "bob".into(),
            actor: "alice".into(),
            consent: serde_json::Value::Null,
            org: None,
        })
        .unwrap();
    assert_totals_are_sums(&m.state);
    // The app stays in its organization, which still pays its files.
    assert_eq!(m.state.file_bytes("p-alice"), 70);
    let _ok = m
        .run_unproven(SystemCmd::DeleteApp {
            app_id: "a".into(),
            actor: "alice".into(),
            members: Vec::new(),
        })
        .unwrap();
    assert_totals_are_sums(&m.state);
    assert!(!m.state.apps.payer_file_bytes.contains_key("org"));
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

const DEPLOYMENT_QUOTAS: &str = "1.0.2";

/// Apps `inst` (an instance of deployment `d` owned by `owner`, in org `cust`) and `own`
/// (made from a release, in `cust`), with room for `cust` and `dev` set by overrides.
fn deployment_machine(owner: serde_json::Value, version: &str) -> SystemMachine {
    let mut m = machine_with_apps(1_000, &[("inst", Some("cust")), ("own", Some("cust"))]);
    m.state.apps.records.get_mut("inst").unwrap().deployment = Some("d".into());
    let _prev = m.state.deployments.records.insert(
        "d".into(),
        serde_json::from_value(json!({
            "id": "d", "name": "labs", "owner": owner, "apps": {},
            "createdBy": "alice", "createdAt": 0
        }))
        .unwrap(),
    );
    let dev = OrgQuotas {
        max_file_bytes: Some(100),
        ..OrgQuotas::default()
    };
    let _prev = m.state.fleet.org_quotas.insert("dev".into(), dev);
    *m.state.cluster_version = Some(version.into());
    m
}

#[test]
fn an_instance_of_a_deployment_counts_against_the_developers_file_quota() {
    let mut m = deployment_machine(json!({ "org": "dev" }), DEPLOYMENT_QUOTAS);
    let _ok = m.run_unproven(charge("inst", 100)).unwrap();
    assert_eq!(m.state.file_bytes("dev"), 100);
    assert_eq!(m.state.file_bytes("cust"), 0, "the customer is not charged");
    // The customer's org is far under its own quota; the developer's refuses.
    let refused = m.run_unproven(charge("inst", 1)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    assert_eq!(m.state.file_bytes("dev"), 100);
}

#[test]
fn a_developer_account_is_the_payer_of_its_deployments_instances() {
    let mut m = deployment_machine(json!({ "account": "carol" }), DEPLOYMENT_QUOTAS);
    let _ok = m.run_unproven(charge("inst", 40)).unwrap();
    assert_eq!(m.state.file_bytes("account:carol"), 40);
    assert_eq!(m.state.file_bytes("cust"), 0);
}

#[test]
fn an_app_made_from_a_release_still_counts_against_its_own_org() {
    let mut m = deployment_machine(json!({ "org": "dev" }), DEPLOYMENT_QUOTAS);
    let _ok = m.run_unproven(charge("own", 500)).unwrap();
    assert_eq!(m.state.file_bytes("cust"), 500);
    assert_eq!(m.state.file_bytes("dev"), 0);
}

#[test]
fn without_the_feature_an_instance_counts_against_its_own_org() {
    let mut m = deployment_machine(json!({ "org": "dev" }), "1.0.1");
    let _ok = m.run_unproven(charge("inst", 500)).unwrap();
    assert_eq!(m.state.file_bytes("cust"), 500);
    assert_eq!(m.state.file_bytes("dev"), 0);
}

#[test]
fn a_deployment_changing_hands_moves_its_instances_bytes_with_it() {
    let mut m = deployment_machine(json!({ "org": "dev" }), DEPLOYMENT_QUOTAS);
    let _ok = m.run_unproven(charge("inst", 60)).unwrap();
    let _ok = m.run_unproven(charge("own", 10)).unwrap();
    m.state.deployments.records.get_mut("d").unwrap().owner = Deployer::Account("carol".into());
    m.state.requota();
    assert_eq!(m.state.file_bytes("dev"), 0);
    assert_eq!(m.state.file_bytes("account:carol"), 60);
    assert_eq!(m.state.file_bytes("cust"), 10);
    assert_totals_are_sums(&m.state);
}

fn slot(payer: &str) -> crate::system::RunSlot {
    crate::system::RunSlot {
        payer: payer.into(),
        fuel: 1,
        seq: 1,
        granted: true,
        refused: false,
        pool: String::new(),
    }
}

#[test]
fn transferring_an_instance_keeps_its_runs_with_the_developer() {
    let mut m = deployment_machine(json!({ "org": "dev" }), DEPLOYMENT_QUOTAS);
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_unproven(account("bob")).unwrap();
    let _prev = m
        .state
        .orgs
        .records
        .get_mut("cust")
        .unwrap()
        .members
        .insert("bob".into(), crate::types::OrgRole::Member);
    for app in ["inst", "own"] {
        let _prev = m
            .state
            .compute
            .runs
            .entry(app.into())
            .or_default()
            .insert("r".into(), slot("stale"));
    }
    let _ok = m
        .run_unproven(SystemCmd::TransferApp {
            app_id: "inst".into(),
            to: "bob".into(),
            actor: "alice".into(),
            consent: serde_json::Value::Null,
            org: None,
        })
        .unwrap();
    let _ok = m
        .run_unproven(SystemCmd::TransferApp {
            app_id: "own".into(),
            to: "bob".into(),
            actor: "alice".into(),
            consent: serde_json::Value::Null,
            org: None,
        })
        .unwrap();
    assert_eq!(m.state.compute.runs["inst"]["r"].payer, "dev");
    assert_eq!(m.state.compute.runs["own"]["r"].payer, "cust");
}

/// Instances `i1` and `i2` of one deployment owned by `dev`, in orgs `c1` and `c2`; the
/// developer's pool holds 1000 bytes and each customer's own limit is 100.
fn shared_pool() -> SystemMachine {
    let mut m = machine_with_apps(1_000, &[("i1", Some("c1")), ("i2", Some("c2"))]);
    for id in ["i1", "i2"] {
        m.state.apps.records.get_mut(id).unwrap().deployment = Some("d".into());
    }
    let _prev = m.state.deployments.records.insert(
        "d".into(),
        serde_json::from_value(json!({
            "id": "d", "name": "labs", "owner": { "org": "dev" }, "apps": {},
            "createdBy": "alice", "createdAt": 0
        }))
        .unwrap(),
    );
    for (org, bytes) in [("dev", 1000), ("c1", 100), ("c2", 100)] {
        let quotas = OrgQuotas {
            max_file_bytes: Some(bytes),
            ..OrgQuotas::default()
        };
        let _prev = m.state.fleet.org_quotas.insert(org.into(), quotas);
    }
    *m.state.cluster_version = Some(DEPLOYMENT_QUOTAS.into());
    m
}

#[test]
fn one_customer_filling_its_cap_leaves_the_rest_of_the_pool_to_the_others() {
    let mut m = shared_pool();
    let _ok = m.run_unproven(charge("i1", 100)).unwrap();
    let refused = m.run_unproven(charge("i1", 1)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
    let _ok = m.run_unproven(charge("i2", 100)).unwrap();
    assert_eq!(m.state.file_bytes("dev"), 200);
    assert_totals_are_sums(&m.state);
}

#[test]
fn the_developers_pool_still_bounds_its_customers_together() {
    let mut m = shared_pool();
    let quotas = OrgQuotas {
        max_file_bytes: Some(150),
        ..OrgQuotas::default()
    };
    let _prev = m.state.fleet.org_quotas.insert("dev".into(), quotas);
    let _ok = m.run_unproven(charge("i1", 100)).unwrap();
    let _ok = m.run_unproven(charge("i2", 50)).unwrap();
    let refused = m.run_unproven(charge("i2", 1)).unwrap_err();
    assert!(refused.is_quota(), "{refused}");
}

#[test]
fn a_customers_override_sets_its_cap_in_the_pool() {
    let mut m = shared_pool();
    let quotas = OrgQuotas {
        max_file_bytes: Some(300),
        ..OrgQuotas::default()
    };
    let _prev = m.state.fleet.org_quotas.insert("c1".into(), quotas);
    let _ok = m.run_unproven(charge("i1", 300)).unwrap();
    assert_totals_are_sums(&m.state);
}
