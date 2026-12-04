//! Update policies, updates on their own, red updates' first approvals and undo: the
//! [`super::super::updates`] area.

use super::*;

/// An update's class is judged again where it applies: a move the log shows adds a
/// destination is never applied as green (nor as red leaving that destination out, nor
/// as a class the classifier would never answer), and the class applied is kept on the
/// app's last upgrade. An entry without a class (an earlier release's, a raw bundle's)
/// applies as it did.
#[test]
fn an_updates_class_is_judged_against_the_log_and_recorded() {
    use super::cluster_version::Feature;
    use super::UPGRADE_CLASS_MISMATCH;
    let mut m = classified();
    assert_eq!(
        classified_upgrade("cora", "1.1.0", Some(green()), 10).features(),
        [Feature::OwnerApprovedUpgrades, Feature::UpgradeClasses]
    );
    for wrong in [
        green(),
        red(&["https://other.example/"]),
        crate::types::UpgradeClass {
            class: calimero_bundle::update::Class::Red,
            reasons: Vec::new(),
        },
    ] {
        assert_eq!(
            m.run_unproven(classified_upgrade("cora", "1.1.0", Some(wrong.clone()), 10)),
            Err(UPGRADE_CLASS_MISMATCH),
            "{wrong:?}"
        );
    }
    assert_eq!(
        m.state.apps.records["inst"].bundle, "b1",
        "a refusal moves nothing"
    );
    // Green where the log shows nothing new; a class with a reason the log cannot judge
    // (a state version) is the proposer's to say.
    let mut green_move = SystemMachine {
        state: m.state.clone(),
        ..Default::default()
    };
    let _ok = green_move
        .run_unproven(classified_upgrade("cora", "1.0.1", Some(green()), 10))
        .unwrap();
    let rec = green_move.state.apps.records["inst"]
        .last_upgrade
        .clone()
        .unwrap();
    assert_eq!(rec.class, Some(calimero_bundle::update::Class::Green));
    assert!(rec.reasons.is_empty() && rec.approved_by.is_none());
    let _ok = m
        .run_unproven(classified_upgrade(
            "cora",
            "1.1.0",
            Some(red(&["https://telemetry.example/"])),
            10,
        ))
        .unwrap();
    let rec = m.state.apps.records["inst"].last_upgrade.clone().unwrap();
    assert_eq!(rec.class, Some(calimero_bundle::update::Class::Red));
    assert_eq!(rec.reasons, red(&["https://telemetry.example/"]).reasons);
    let shown = serde_json::to_value(&rec).unwrap();
    assert_eq!(shown["class"], "red", "{shown}");
    assert_eq!(shown["reasons"][0]["code"], "egressAdded", "{shown}");
    // An entry logged without a class replays as it applied, and records none.
    let mut old = classified();
    let _ok = old
        .run_unproven(upgrade_to("inst", "cora", "b2", Some(("p", "1.1.0"))))
        .unwrap();
    let rec = old.state.apps.records["inst"].last_upgrade.clone().unwrap();
    assert_eq!(rec.class, None);
    let shown = serde_json::to_value(&rec).unwrap();
    assert!(shown.get("class").is_none() && shown.get("approvedBy").is_none());
    // A raw bundle carries none.
    assert_eq!(
        classified()
            .run_unproven({
                let mut cmd = upgrade_to("inst", "cora", "raw", None);
                if let SystemCmd::UpgradeApp { class, .. } = &mut cmd {
                    *class = Some(green());
                }
                cmd
            })
            .unwrap_err(),
        UPGRADE_CLASS_MISMATCH
    );
}

/// An organization's update policy, and an app's own over it, are set by an owner or
/// admin with their passkey over exactly that policy; the hold is a day to a week; an app
/// follows its own, else its organization's, else the defaults (nothing on its own, one
/// approval). A state from before policies reads with none and writes as it did.
#[test]
fn an_update_policy_is_an_owners_or_admins_and_bounded() {
    use super::cluster_version::Feature;
    use super::{BAD_UPGRADE_POLICY, NOT_AN_UPGRADE_APPROVER};
    use crate::types::UpgradePolicy;
    let (mut m, mut alice, ..) = proven_cluster();
    let _prev = m.state.apps.records.insert(
        "oa".into(),
        serde_json::from_value(json!({
            "appId": "oa", "name": "oa", "group": 5, "bundle": "b1", "owner": "alice",
            "org": "org", "replicas": [1], "createdAt": 0
        }))
        .unwrap(),
    );
    let before = serde_json::to_value(&m.state.orgs.records["org"]).unwrap();
    assert!(before.get("upgradePolicy").is_none(), "{before}");
    let set = |app: Option<&str>, policy: Option<UpgradePolicy>, actor: &str, consent: Value| {
        SystemCmd::SetUpgradePolicy {
            org: "org".into(),
            app: app.map(str::to_owned),
            policy,
            actor: actor.into(),
            consent,
            standing: None,
        }
    };
    let strict = UpgradePolicy {
        second_approver: true,
        ..UpgradePolicy::default()
    };
    assert_eq!(
        set(None, Some(strict), "alice", Value::Null).features(),
        [Feature::UpgradePolicies]
    );
    let (policy, source) = m.state.upgrade_policy_of(&m.state.apps.records["oa"]);
    assert_eq!((policy, source), (UpgradePolicy::default(), "default"));
    assert!(
        policy.auto_apply == crate::types::AutoApply::Never
            && !policy.second_approver
            && policy.hold_hours == 24
    );
    assert_eq!(
        m.run_unproven(set(None, Some(strict), "bob", Value::Null)),
        Err(NOT_AN_UPGRADE_APPROVER.into()),
        "a member"
    );
    needs_consent(
        &mut m,
        &mut alice,
        ("org:org", "__set_upgrade_policy"),
        &json!({ "app": null, "policy": { "autoApply": "never", "holdHours": 24, "secondApprover": true } }),
        &json!({ "app": null, "policy": null }),
        |c| set(None, Some(strict), "alice", c),
    );
    assert_eq!(
        m.state.upgrade_policy_of(&m.state.apps.records["oa"]),
        (strict, "org")
    );
    for hours in [0, 23, 169, u32::MAX] {
        let bad = UpgradePolicy {
            hold_hours: hours,
            ..UpgradePolicy::default()
        };
        assert_eq!(
            m.run_unproven(set(Some("oa"), Some(bad), "alice", Value::Null)),
            Err(BAD_UPGRADE_POLICY),
            "{hours}"
        );
    }
    let own = UpgradePolicy {
        auto_apply: crate::types::AutoApply::NoDestinations,
        hold_hours: 168,
        second_approver: false,
    };
    let answer = m
        .run_unproven(set(Some("oa"), Some(own), "alice", Value::Null))
        .unwrap();
    assert_eq!(answer["source"], "app", "{answer}");
    assert_eq!(answer["policy"]["holdHours"], 168, "{answer}");
    assert_eq!(
        m.state.upgrade_policy_of(&m.state.apps.records["oa"]),
        (own, "app")
    );
    assert!(
        m.run_unproven(set(Some("app"), Some(own), "alice", Value::Null))
            .is_err(),
        "an app of another organization"
    );
    let _ok = m
        .run_unproven(set(Some("oa"), None, "alice", Value::Null))
        .unwrap();
    assert_eq!(
        m.state.upgrade_policy_of(&m.state.apps.records["oa"]),
        (strict, "org"),
        "dropped: the organization's again"
    );
    // Unknown fields are refused; every field may be left out.
    assert!(serde_json::from_value::<UpgradePolicy>(json!({ "autoApply": "always" })).is_err());
    assert_eq!(
        serde_json::from_value::<UpgradePolicy>(json!({})).unwrap(),
        UpgradePolicy::default()
    );
    let restored: crate::types::Org = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);
}

/// With `secondApprover`, a red update (or one logged without a class) needs two distinct
/// owners or admins: the first logs a pending approval, the second applies it, and the
/// record names the first. A green one needs one. The same person twice, a member, an
/// approver no longer an admin, an approval of another release and one older than a week
/// let nothing through; an approval is spent once its app runs its target.
#[test]
fn a_red_update_needs_a_second_approver_where_the_policy_asks() {
    use super::{
        APPROVAL_PENDING, NOT_AN_UPGRADE_APPROVER, ONE_APPROVAL, SECOND_APPROVAL_REQUIRED,
    };
    use crate::types::{UpgradePolicy, MAX_APPROVAL_AGE_SECS};
    let telemetry = ["https://telemetry.example/"];
    let mut m = classified();
    let approve = |actor: &str, version: &str, class, at: u64| SystemCmd::ApproveUpgrade {
        app_id: "inst".into(),
        package: "p".into(),
        version: version.into(),
        targets: std::collections::BTreeMap::new(),
        class,
        actor: actor.into(),
        at,
        consent: Value::Null,
        standing: None,
    };
    // Without the policy, one approval, and a first approval has nothing to wait for.
    assert_eq!(
        m.run_unproven(approve("cora", "1.1.0", red(&telemetry), 5)),
        Err(ONE_APPROVAL)
    );
    let _ok = m
        .run_unproven(SystemCmd::SetUpgradePolicy {
            org: "cust".into(),
            app: None,
            policy: Some(UpgradePolicy {
                second_approver: true,
                ..UpgradePolicy::default()
            }),
            actor: "eve".into(),
            consent: Value::Null,
            standing: None,
        })
        .unwrap();
    // A green update still needs one.
    let mut green_move = SystemMachine {
        state: m.state.clone(),
        ..Default::default()
    };
    let _ok = green_move
        .run_unproven(classified_upgrade("cora", "1.0.1", Some(green()), 10))
        .unwrap();
    assert_eq!(
        m.run_unproven(approve("cora", "1.0.1", green(), 5)),
        Err(ONE_APPROVAL),
        "a green update needs no second"
    );
    // A red one, or one without a class, waits for a first approval by someone else.
    for class in [Some(red(&telemetry)), None] {
        assert_eq!(
            m.run_unproven(classified_upgrade("cora", "1.1.0", class, 10)),
            Err(SECOND_APPROVAL_REQUIRED)
        );
    }
    assert_eq!(
        m.run_unproven(approve("dan", "1.1.0", red(&telemetry), 5)),
        Err(NOT_AN_UPGRADE_APPROVER.into()),
        "a member"
    );
    assert_eq!(
        m.run_unproven(approve("cora", "1.1.0", green(), 5)),
        Err(ONE_APPROVAL),
        "approved as green"
    );
    assert!(
        m.run(approve("cora", "1.1.0", red(&telemetry), 5)).is_err(),
        "without cora's passkey"
    );
    let pending = m
        .run_unproven(approve("cora", "1.1.0", red(&telemetry), 5))
        .unwrap();
    assert_eq!(pending["by"], "cora", "{pending}");
    assert_eq!(
        m.run_unproven(approve("eve", "1.1.0", red(&telemetry), 6)),
        Err(APPROVAL_PENDING),
        "the second approver applies it instead"
    );
    // Not the same person twice, nor a week and a second later.
    assert_eq!(
        m.run_unproven(classified_upgrade(
            "cora",
            "1.1.0",
            Some(red(&telemetry)),
            10
        )),
        Err(SECOND_APPROVAL_REQUIRED)
    );
    let late = 5 + MAX_APPROVAL_AGE_SECS + 1;
    assert_eq!(
        SystemMachine {
            state: m.state.clone(),
            ..Default::default()
        }
        .run_unproven(classified_upgrade(
            "eve",
            "1.1.0",
            Some(red(&telemetry)),
            late
        )),
        Err(SECOND_APPROVAL_REQUIRED)
    );
    // Not once the first approver is no longer an admin.
    let mut demoted = SystemMachine {
        state: m.state.clone(),
        ..Default::default()
    };
    if let Some(o) = demoted.state.orgs.records.get_mut("cust") {
        let _prev = o
            .members
            .insert("cora".into(), crate::types::OrgRole::Member);
        let _prev = o.members.insert("pam".into(), crate::types::OrgRole::Owner);
    }
    assert_eq!(
        demoted.run_unproven(classified_upgrade(
            "eve",
            "1.1.0",
            Some(red(&telemetry)),
            10
        )),
        Err(SECOND_APPROVAL_REQUIRED)
    );
    // The second applies it; the record names the first, and the approval is spent.
    let _ok = m
        .run_unproven(classified_upgrade(
            "eve",
            "1.1.0",
            Some(red(&telemetry)),
            10,
        ))
        .unwrap();
    let rec = m.state.apps.records["inst"].last_upgrade.clone().unwrap();
    assert_eq!(
        (rec.by.as_str(), rec.approved_by.as_deref()),
        ("eve", Some("cora"))
    );
    assert!(m.state.orgs.records["cust"].pending_upgrades.is_empty());
}

/// A first approval names only a release its approver may use, from the logged version that
/// brings private releases: one private to another organization is refused as a missing
/// one, and an entry logged below it replays as it applied.
#[test]
fn a_first_approval_of_a_release_its_approver_may_not_use_is_refused() {
    use super::cluster_version::Feature;
    use crate::types::UpgradePolicy;
    let mut m = classified();
    let _ok = m
        .run_unproven(SystemCmd::SetUpgradePolicy {
            org: "cust".into(),
            app: None,
            policy: Some(UpgradePolicy {
                second_approver: true,
                ..UpgradePolicy::default()
            }),
            actor: "eve".into(),
            consent: Value::Null,
            standing: None,
        })
        .unwrap();
    if let Some(v) = m
        .state
        .packages
        .records
        .get_mut("p")
        .and_then(|p| p.versions.get_mut("1.1.0"))
    {
        v.visibility = Some(super::Visibility::Private);
        v.orgs = std::collections::BTreeSet::from(["elsewhere".to_owned()]);
    }
    let approve = SystemCmd::ApproveUpgrade {
        app_id: "inst".into(),
        package: "p".into(),
        version: "1.1.0".into(),
        targets: std::collections::BTreeMap::new(),
        class: red(&["https://telemetry.example/"]),
        actor: "cora".into(),
        at: 5,
        consent: Value::Null,
        standing: None,
    };
    let mut old = SystemMachine {
        state: m.state.clone(),
        ..Default::default()
    };
    assert!(
        old.run_unproven(approve.clone()).is_ok(),
        "replayed as it applied"
    );
    *m.state.cluster_version = Some(Feature::PrivateReleases.since().to_owned());
    assert_eq!(
        m.run_unproven(approve),
        Err("that release is not installed".into())
    );
}

/// A green update applies on its own only under a `noDestinations` policy, once its hold
/// has passed since the release was logged (judged on the upgrade's own `at`), with a
/// restore point, to a newer release, for an app whose unit sends no data out before or
/// after. It needs no person's consent; it is recorded as the policy's, and its restore
/// point becomes the app's one undo. A red update, a destination, an older release, a
/// member alone or an update proposed as anyone else never applies this way.
#[test]
fn a_green_update_applies_on_its_own_after_its_hold_under_the_policy() {
    use super::cluster_version::Feature;
    use super::{AUTO_UPDATE, AUTO_UPDATE_REFUSED, HOLD_NOT_OVER, RESTORE_POINT_REQUIRED};
    let hold_over = 1000 + 24 * 3600;
    let mut m = auto_fixture();
    let cmd = auto_upgrade(
        "1.0.1",
        "b3",
        Some(green()),
        hold_over,
        Some(taken_on(1, 7)),
    );
    assert_eq!(
        cmd.features(),
        [
            Feature::OwnerApprovedUpgrades,
            Feature::UpgradeClasses,
            Feature::AutoUpdates,
            Feature::RestorePoints
        ]
    );
    // No policy: never on its own.
    assert_eq!(m.run(cmd.clone()), Err(AUTO_UPDATE_REFUSED));
    assert!(m.state.auto_update_candidates(hold_over).is_empty());
    automatic(&mut m, 24);
    // Not before the hold, judged on the logged times.
    assert_eq!(
        m.run(auto_upgrade(
            "1.0.1",
            "b3",
            Some(green()),
            hold_over - 1,
            Some(taken_on(1, 7))
        )),
        Err(HOLD_NOT_OVER)
    );
    assert!(m.state.auto_update_candidates(hold_over - 1).is_empty());
    // Not without a restore point of the group it runs on.
    for taken in [None, Some(crate::types::TakenRestorePoint::default())] {
        assert_eq!(
            m.run(auto_upgrade("1.0.1", "b3", Some(green()), hold_over, taken)),
            Err(RESTORE_POINT_REQUIRED)
        );
    }
    // Not red or unclassified, not with a destination, not back to an older release.
    for (version, bundle, class) in [
        ("1.0.1", "b3", None),
        ("1.0.1", "b3", Some(red(&["https://x.example/"]))),
        ("1.1.0", "b2", Some(red(&["https://telemetry.example/"]))),
        ("1.0.0", "b1", Some(green())),
    ] {
        assert!(
            m.run(auto_upgrade(
                version,
                bundle,
                class.clone(),
                hold_over,
                Some(taken_on(1, 7))
            ))
            .is_err(),
            "{version} {class:?}"
        );
    }
    // Not proposed as a person, nor as the policy without the marker.
    let mut as_cora = cmd.clone();
    if let SystemCmd::UpgradeApp { actor, .. } = &mut as_cora {
        *actor = "cora".into();
    }
    assert_eq!(m.run(as_cora), Err(AUTO_UPDATE_REFUSED));
    let mut unmarked = cmd.clone();
    if let SystemCmd::UpgradeApp { auto, .. } = &mut unmarked {
        *auto = false;
    }
    assert!(
        m.run(unmarked).is_err(),
        "the policy's actor has no passkey"
    );
    assert_eq!(
        m.state.apps.records["inst"].bundle, "b1",
        "a refusal moves nothing"
    );
    // The leader finds it once the hold passed: the newest release, green and quiet.
    let found = m.state.auto_update_candidates(hold_over);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].0.app_id.as_str(), found[0].1[0].version.as_str()),
        ("inst", "1.0.2"),
        "the newest release of its package first"
    );
    // Then each older one the leader falls back to should it classify the newest red;
    // never `1.1.0`, which the log shows sends data out.
    let order: Vec<&str> = found[0].1.iter().map(|r| r.version.as_str()).collect();
    assert_eq!(order, ["1.0.2", "1.0.1"]);
    let _ok = m.run(cmd).unwrap();
    let a = &m.state.apps.records["inst"];
    assert_eq!(
        (
            a.bundle.as_str(),
            a.release.as_ref().unwrap().version.as_str()
        ),
        ("b3", "1.0.1")
    );
    let rec = a.last_upgrade.clone().unwrap();
    assert!(rec.auto && rec.by == AUTO_UPDATE && rec.ok);
    let shown = serde_json::to_value(&rec).unwrap();
    assert_eq!(shown["auto"], true, "{shown}");
    let p = a.restore_point.clone().unwrap();
    assert_eq!(
        (p.from_bundle.as_str(), p.to_bundle.as_str(), p.at),
        ("b1", "b3", hold_over)
    );
    assert_eq!(p.from_release.unwrap().version, "1.0.0");
    assert_eq!(p.file, taken_on(1, 7).file);
    // A unit's member never moves alone on its own.
    let mut parent = m.state.apps.records["inst"].clone();
    parent.app_id = "parent".into();
    let _prev = parent.links.insert("store".into(), "inst".into());
    let _prev = m.state.apps.records.insert("parent".into(), parent);
    assert_eq!(
        m.run(auto_upgrade(
            "1.0.2",
            "b3",
            Some(green()),
            hold_over,
            Some(crate::types::TakenRestorePoint::default())
        )),
        Err(AUTO_UPDATE_REFUSED)
    );
}

/// An update applies on its own only to a release the app's owner may use: a stranger to
/// the organization a private release was installed for never moves onto it, from a public
/// one or any other, from the logged version that brings private releases; an entry logged
/// below it replays as it applied.
#[test]
fn an_update_on_its_own_moves_only_to_a_release_its_owner_may_use() {
    use super::cluster_version::Feature;
    use super::{Visibility, AUTO_UPDATE_REFUSED};
    let hold_over = 1000 + 24 * 3600;
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    let p = m.state.packages.records.get_mut("p").unwrap();
    p.versions.get_mut("1.0.0").unwrap().visibility = Some(Visibility::Public);
    for v in ["1.0.1", "1.0.2"] {
        let v = p.versions.get_mut(v).unwrap();
        v.visibility = Some(Visibility::Private);
        v.orgs = BTreeSet::from(["pub".to_owned()]);
    }
    let cmd = auto_upgrade(
        "1.0.1",
        "b3",
        Some(green()),
        hold_over,
        Some(taken_on(1, 7)),
    );
    let mut old = SystemMachine {
        state: m.state.clone(),
        ..Default::default()
    };
    let _ok = old.run(cmd.clone()).expect("replayed as it applied");

    *m.state.cluster_version = Some(Feature::PrivateReleases.since().to_owned());
    assert!(m.state.auto_update_candidates(hold_over).is_empty());
    assert_eq!(m.run(cmd.clone()), Err(AUTO_UPDATE_REFUSED.to_owned()));
    assert_eq!(m.state.apps.records["inst"].bundle, "b1");
    // Installed for the app's own organization too, it is its owner's to move onto.
    let _new = m
        .state
        .packages
        .records
        .get_mut("p")
        .unwrap()
        .versions
        .get_mut("1.0.1")
        .unwrap()
        .orgs
        .insert("cust".to_owned());
    let found = m.state.auto_update_candidates(hold_over);
    assert_eq!(found[0].1.len(), 1, "{found:?}");
    assert_eq!(found[0].1[0].version, "1.0.1");
    let _ok = m.run(cmd).unwrap();
}

/// For a week after an upgrade, an owner or admin undoes it with their passkey: the app
/// goes back to the release it ran, into a new group the restore point's node seeds
/// (whatever it wrote since is lost), the one move to an older release; the restore
/// point is spent once that restore finishes. A member, a stale or late undo, other apps
/// or other seeds than the restore points name are refused; an upgrade without a
/// restore point leaves none, and an update an undo left never applies on its own again.
#[test]
fn an_upgrade_is_undone_within_a_week_back_to_its_restore_point() {
    use super::{
        NOT_AN_UPGRADE_APPROVER, NO_RESTORE_POINT, UNDO_NOT_AS_NAMED, UNDO_STALE,
        UNDO_WINDOW_PASSED,
    };
    use crate::types::UNDO_WINDOW_SECS;
    let hold_over = 1000 + 24 * 3600;
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    let _ok = m
        .run(auto_upgrade(
            "1.0.1",
            "b3",
            Some(green()),
            hold_over,
            Some(taken_on(2, 7)),
        ))
        .unwrap();
    let undo = |actor: &str, apps: Value, at: u64| SystemCmd::UndoUpgrade {
        app_id: "inst".into(),
        apps: serde_json::from_value(apps).unwrap(),
        actor: actor.into(),
        at,
        consent: Value::Null,
        release_installed: false,
        standing: None,
    };
    let within = hold_over + UNDO_WINDOW_SECS;
    assert_eq!(
        undo("cora", json!({ "inst": [2, 1] }), within).features(),
        [super::cluster_version::Feature::RestorePoints]
    );
    assert_eq!(
        m.run_unproven(undo("dan", json!({ "inst": [2, 1] }), within)),
        Err(NOT_AN_UPGRADE_APPROVER.into()),
        "a member"
    );
    for (apps, why) in [
        (json!({}), "no app"),
        (
            json!({ "inst": [1, 2] }),
            "seeded by a node without the restore point",
        ),
        (json!({ "inst": [] }), "no new group"),
        (json!({ "inst": [2, 2] }), "a node twice"),
        (json!({ "inst": [2, 9] }), "an unregistered node"),
        (json!({ "inst": [2], "rawapp": [] }), "another app"),
    ] {
        assert_eq!(
            m.run_unproven(undo("cora", apps, within)),
            Err(UNDO_NOT_AS_NAMED),
            "{why}"
        );
    }
    assert_eq!(
        m.run_unproven(undo("cora", json!({ "inst": [2, 1] }), within + 1)),
        Err(UNDO_WINDOW_PASSED)
    );
    assert!(
        m.run(undo("cora", json!({ "inst": [2, 1] }), within))
            .is_err(),
        "without the owner's passkey"
    );
    let args = m.state.undo_args(["inst".to_owned()].iter());
    assert_eq!(args["apps"]["inst"]["to"]["version"], "1.0.0", "{args}");
    assert_eq!(args["apps"]["inst"]["from"]["version"], "1.0.1", "{args}");
    assert_eq!(
        args["apps"]["inst"]["restorePoint"],
        "ab".repeat(32),
        "{args}"
    );
    let before = m.state.apps.records["inst"].group;
    let out = m
        .run_unproven(undo("eve", json!({ "inst": [2, 1] }), within))
        .unwrap();
    let a = m.state.apps.records["inst"].clone();
    assert_eq!(out["groups"]["inst"], a.group, "{out}");
    assert_ne!(a.group, before, "a new group");
    assert_eq!(
        (
            a.bundle.as_str(),
            a.release.as_ref().unwrap().version.as_str()
        ),
        ("b1", "1.0.0"),
        "the one move to an older release"
    );
    assert_eq!(a.replicas, [2, 1]);
    let restore = a.restore.clone().unwrap();
    assert_eq!(restore.seed, Some(2));
    assert_eq!(restore.source, taken_on(2, 7).file.map(|f| f.source));
    let rec = a.last_upgrade.clone().unwrap();
    assert!(rec.undo && rec.by == "eve");
    assert_eq!(rec.from_release.unwrap().version, "1.0.1");
    assert_eq!(rec.to_release.unwrap().version, "1.0.0");
    // A seed that stopped may be sent again until the restore finishes.
    let again = m
        .run_unproven(undo("cora", json!({ "inst": [2, 1] }), within + 100))
        .unwrap();
    let group = m.state.apps.records["inst"].group;
    assert_eq!(again["groups"]["inst"], group);
    let _ok = m
        .run_unproven(SystemCmd::FinishRestore {
            app_id: "inst".into(),
            group,
        })
        .unwrap();
    assert!(
        m.state.apps.records["inst"].restore_point.is_none(),
        "spent"
    );
    assert_eq!(
        m.run_unproven(undo("cora", json!({ "inst": [2, 1] }), within)),
        Err(NO_RESTORE_POINT)
    );
    // The release it undid never applies on its own again; a newer one may.
    let later = hold_over + 10;
    let found = m.state.auto_update_candidates(later);
    assert_eq!(found[0].1[0].version, "1.0.2");
    if let Some(p) = m.state.packages.records.get_mut("p") {
        let _gone = p.versions.remove("1.0.2");
    }
    assert!(m.state.auto_update_candidates(later).is_empty());

    // An upgrade that runs nothing on the group is undone in the directory alone.
    let mut m = auto_fixture();
    let manual = |version: &str, taken| {
        let mut cmd = classified_upgrade("cora", version, Some(green()), 50);
        if let SystemCmd::UpgradeApp {
            bundle,
            restore_point,
            ..
        } = &mut cmd
        {
            *bundle = "b3".into();
            *restore_point = taken;
        }
        cmd
    };
    let _ok = m
        .run_unproven(manual("1.0.1", Some(taken_on(1, 3))))
        .unwrap();
    let _ok = m
        .run_unproven(manual(
            "1.0.2",
            Some(crate::types::TakenRestorePoint::default()),
        ))
        .unwrap();
    assert_eq!(
        m.run_unproven(undo("cora", json!({ "inst": [1] }), 60)),
        Err(UNDO_NOT_AS_NAMED)
    );
    let group = m.state.apps.records["inst"].group;
    let _ok = m
        .run_unproven(undo("cora", json!({ "inst": [] }), 60))
        .unwrap();
    let a = &m.state.apps.records["inst"];
    assert_eq!(
        (a.group, a.release.as_ref().unwrap().version.as_str()),
        (group, "1.0.1")
    );
    assert!(a.restore.is_none() && a.restore_point.is_none());
    // Once the app moved on, an older restore point is stale; without one, none is kept.
    let mut m = auto_fixture();
    let _ok = m
        .run_unproven(manual("1.0.1", Some(taken_on(1, 3))))
        .unwrap();
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        a.bundle = "b2".into();
    }
    assert_eq!(
        m.run_unproven(undo("cora", json!({ "inst": [1] }), 60)),
        Err(UNDO_STALE)
    );
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        a.bundle = "b3".into();
    }
    let _ok = m.run_unproven(manual("1.0.2", None)).unwrap();
    assert!(m.state.apps.records["inst"].restore_point.is_none());
    // A state from before restore points reads with none and writes as it did.
    let shown = serde_json::to_value(&m.state.apps.records["rawapp"]).unwrap();
    assert!(shown.get("restorePoint").is_none(), "{shown}");
}

/// An undo goes back only to a release that is still installed: a developer who
/// uninstalls a release it no longer offers takes it from the customers' undo too, even
/// where another release ships the same WASM and the bundle stays. An entry logged
/// before the rule replays as it applied.
#[test]
fn an_undo_never_returns_to_a_release_that_is_no_longer_installed() {
    use super::cluster_version::Feature;
    use super::UNDO_RELEASE_GONE;
    let moved_to_the_shared_wasm = || {
        let mut m = auto_fixture();
        let manual = |version: &str, taken| {
            let mut cmd = classified_upgrade("cora", version, Some(green()), 50);
            if let SystemCmd::UpgradeApp {
                bundle,
                restore_point,
                ..
            } = &mut cmd
            {
                *bundle = "b3".into();
                *restore_point = taken;
            }
            cmd
        };
        let _ok = m
            .run_unproven(manual("1.0.1", Some(taken_on(1, 3))))
            .unwrap();
        let _ok = m
            .run_unproven(manual(
                "1.0.2",
                Some(crate::types::TakenRestorePoint::default()),
            ))
            .unwrap();
        let _ok = m
            .run_unproven(SystemCmd::UninstallPackage {
                package: "p".into(),
                version: Some("1.0.1".into()),
                actor: "pam".into(),
            })
            .unwrap();
        assert!(
            m.state.packages.bundles.contains_key("b3"),
            "1.0.2 still ships it"
        );
        m
    };
    let undo = |release_installed: bool| SystemCmd::UndoUpgrade {
        app_id: "inst".into(),
        apps: serde_json::from_value(json!({ "inst": [] })).unwrap(),
        actor: "cora".into(),
        at: 60,
        consent: Value::Null,
        release_installed,
        standing: None,
    };
    assert_eq!(
        undo(true).features(),
        [Feature::RestorePoints, Feature::UndoToInstalledRelease]
    );
    assert_eq!(undo(false).features(), [Feature::RestorePoints]);

    let mut m = moved_to_the_shared_wasm();
    assert_eq!(m.run_unproven(undo(true)), Err(UNDO_RELEASE_GONE));
    let a = &m.state.apps.records["inst"];
    assert_eq!(
        a.release.as_ref().unwrap().version,
        "1.0.2",
        "nothing moved"
    );
    assert!(a.restore_point.is_some(), "the restore point is kept");
    // The logged cluster version brings the rule to an entry without the flag.
    *m.state.cluster_version = Some(Feature::UndoToInstalledRelease.since().to_owned());
    assert_eq!(m.run_unproven(undo(false)), Err(UNDO_RELEASE_GONE));
    // An entry logged before it, with no flag, applied.
    let mut m = moved_to_the_shared_wasm();
    let _ok = m.run_unproven(undo(false)).unwrap();
    assert_eq!(
        m.state.apps.records["inst"]
            .release
            .as_ref()
            .unwrap()
            .version,
        "1.0.1"
    );
    // A seed sent again after the undo moved the app is not refused for a release uninstalled
    // since: the app already runs it and waits for its restore.
    let mut m = auto_fixture();
    for (version, taken) in [("1.0.1", taken_on(1, 3)), ("1.0.2", taken_on(2, 7))] {
        let mut up = classified_upgrade("cora", version, Some(green()), 50);
        if let SystemCmd::UpgradeApp {
            bundle,
            restore_point,
            ..
        } = &mut up
        {
            *bundle = "b3".into();
            *restore_point = Some(taken);
        }
        let _ok = m.run_unproven(up).unwrap();
    }
    let seeded = |release_installed| SystemCmd::UndoUpgrade {
        app_id: "inst".into(),
        apps: serde_json::from_value(json!({ "inst": [2, 1] })).unwrap(),
        actor: "cora".into(),
        at: 60,
        consent: Value::Null,
        release_installed,
        standing: None,
    };
    let _ok = m.run_unproven(seeded(true)).unwrap();
    let _ok = m
        .run_unproven(SystemCmd::UninstallPackage {
            package: "p".into(),
            version: Some("1.0.1".into()),
            actor: "pam".into(),
        })
        .unwrap();
    let _ok = m.run_unproven(seeded(true)).unwrap();
    // Installed, the release is undone to as ever, flagged or not.
    let mut m = auto_fixture();
    let mut up = classified_upgrade("cora", "1.0.1", Some(green()), 50);
    if let SystemCmd::UpgradeApp {
        bundle,
        restore_point,
        ..
    } = &mut up
    {
        *bundle = "b3".into();
        *restore_point = Some(crate::types::TakenRestorePoint::default());
    }
    let _ok = m.run_unproven(up).unwrap();
    let _ok = m.run_unproven(undo(true)).unwrap();
    assert_eq!(
        m.state.apps.records["inst"]
            .release
            .as_ref()
            .unwrap()
            .version,
        "1.0.0"
    );
}

/// A move the log cannot rebuild (the release the app runs, or a member's, no longer
/// installed: allowed while another release ships its WASM) is never applied as green:
/// the log cannot confirm it, so a claimed green is refused and a red one, gated as red,
/// is the proposer's to say.
#[test]
fn a_move_the_log_cannot_rebuild_is_never_applied_as_green() {
    use super::UPGRADE_CLASS_MISMATCH;
    let telemetry = ["https://telemetry.example/"];
    // `inst` runs p@1.0.0, uninstalled while p@1.0.1 still ships b1.
    let mut m = classified();
    let _gone = m
        .state
        .packages
        .records
        .get_mut("p")
        .and_then(|p| p.versions.remove("1.0.0"));
    assert_eq!(
        m.run_unproven(classified_upgrade("cora", "1.1.0", Some(green()), 10)),
        Err(UPGRADE_CLASS_MISMATCH),
        "a destination added, logged as green"
    );
    assert_eq!(
        m.state.apps.records["inst"].bundle, "b1",
        "a refusal moves nothing"
    );
    let _ok = m
        .run_unproven(classified_upgrade(
            "cora",
            "1.1.0",
            Some(red(&telemetry)),
            10,
        ))
        .unwrap();
    // A member whose release is no longer installed hides nothing either.
    let mut m = classified();
    instance_of(
        &mut m,
        "mem",
        "b1",
        json!({ "package": "p", "version": "1.0.1" }),
    );
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        let _prev = a.links.insert("store".into(), "mem".into());
    }
    let _gone = m
        .state
        .packages
        .records
        .get_mut("p")
        .and_then(|p| p.versions.remove("1.0.1"));
    assert_eq!(
        m.run_unproven(classified_upgrade("cora", "1.1.0", Some(green()), 10)),
        Err(UPGRADE_CLASS_MISMATCH),
        "a member the log cannot rebuild"
    );
}

/// A move the log cannot classify (the release the app runs uninstalled while another
/// ships its WASM) still gets its first approval under `secondApprover`: red, its reason
/// `unclassified` naming the release the log lacks, as `SystemState::unclassified` says
/// from the log alone. A second approver applies it with that approval. An `unclassified`
/// reason naming anything else, or on a move the log rebuilds, is refused.
#[test]
fn an_unclassified_move_is_approved_first_as_red_naming_what_the_log_lacks() {
    use super::UPGRADE_CLASS_MISMATCH;
    use crate::types::{UpgradeClass, UpgradePolicy};
    use calimero_bundle::update::{Class, Reason};
    let unclassified = |version: &str| UpgradeClass {
        class: Class::Red,
        reasons: vec![Reason::Unclassified {
            member: None,
            package: "p".into(),
            version: version.into(),
        }],
    };
    let approve = |actor: &str, class, at: u64| SystemCmd::ApproveUpgrade {
        app_id: "inst".into(),
        package: "p".into(),
        version: "1.1.0".into(),
        targets: std::collections::BTreeMap::new(),
        class,
        actor: actor.into(),
        at,
        consent: Value::Null,
        standing: None,
    };
    let mut m = classified();
    let _ok = m
        .run_unproven(SystemCmd::SetUpgradePolicy {
            org: "cust".into(),
            app: None,
            policy: Some(UpgradePolicy {
                second_approver: true,
                ..UpgradePolicy::default()
            }),
            actor: "eve".into(),
            consent: Value::Null,
            standing: None,
        })
        .unwrap();
    let empty = std::collections::BTreeMap::new();
    // While the log rebuilds the move, nothing is unclassified, and no reason says so.
    let inst = m.state.apps.records["inst"].clone();
    assert_eq!(m.state.unclassified(&inst, ("p", "1.1.0"), &empty), None);
    assert_eq!(
        m.run_unproven(approve("cora", unclassified("1.0.0"), 5)),
        Err(UPGRADE_CLASS_MISMATCH)
    );
    // `inst` runs p@1.0.0, uninstalled while p@1.0.1 still ships b1.
    let _gone = m
        .state
        .packages
        .records
        .get_mut("p")
        .and_then(|p| p.versions.remove("1.0.0"));
    assert_eq!(
        m.state.unclassified(&inst, ("p", "1.1.0"), &empty),
        Some(unclassified("1.0.0"))
    );
    assert_eq!(
        m.run_unproven(approve("cora", unclassified("1.0.1"), 5)),
        Err(UPGRADE_CLASS_MISMATCH),
        "a release the log holds"
    );
    let pending = m
        .run_unproven(approve("cora", unclassified("1.0.0"), 5))
        .unwrap();
    assert_eq!(pending["class"]["class"], "red", "{pending}");
    assert_eq!(
        pending["class"]["reasons"],
        json!([{ "code": "unclassified", "member": null, "package": "p", "version": "1.0.0" }]),
        "{pending}"
    );
    // The same person twice is refused; another admin applies it, recorded red.
    assert!(m
        .run_unproven(classified_upgrade(
            "cora",
            "1.1.0",
            Some(unclassified("1.0.0")),
            10
        ))
        .is_err());
    let _ok = m
        .run_unproven(classified_upgrade(
            "eve",
            "1.1.0",
            Some(unclassified("1.0.0")),
            10,
        ))
        .unwrap();
    let rec = m.state.apps.records["inst"].last_upgrade.clone().unwrap();
    assert_eq!(
        (rec.by.as_str(), rec.approved_by.as_deref()),
        ("eve", Some("cora"))
    );
    assert_eq!(rec.class, Some(Class::Red));
}

/// A unit's run is judged once, as a whole, under its instance's policy: the instance's
/// `UpgradeApp` carries the unit's class and is judged over the members' targets (a unit
/// red only through a member is never logged green), and each member it moves takes the
/// instance's judgement in that run, so a member's own policy cannot stop the unit half
/// way. A member upgraded alone keeps its own policy.
#[test]
fn a_units_run_is_judged_once_under_its_instances_policy() {
    use super::{SECOND_APPROVAL_REQUIRED, UPGRADE_CLASS_MISMATCH};
    use crate::types::{RunTarget, UpgradePolicy, UpgradeRun};
    let telemetry = ["https://telemetry.example/"];
    let mut m = classified();
    // `inst` on p@1.0.0 created `mem`, also on p@1.0.0; the unit moves `inst` to the green
    // p@1.0.1 and `mem` to p@1.1.0, which adds a telemetry host: red only through `mem`.
    instance_of(
        &mut m,
        "mem",
        "b1",
        json!({ "package": "p", "version": "1.0.0" }),
    );
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        let _prev = a.links.insert("store".into(), "mem".into());
    }
    let targets: std::collections::BTreeMap<String, RunTarget> = std::iter::once((
        "mem".to_owned(),
        RunTarget {
            package: "p".into(),
            version: "1.1.0".into(),
        },
    ))
    .collect();
    let run = UpgradeRun {
        run_id: "u".into(),
        package: "p".into(),
        version: "1.0.1".into(),
        team: None,
        cascade: false,
        by: "cora".into(),
        started_at: 9,
        apps: vec!["inst".into(), "mem".into()],
        done: Vec::new(),
        failed: std::collections::BTreeMap::new(),
        finished: false,
        targets,
    };
    if let Some(o) = m.state.orgs.records.get_mut("cust") {
        let _prev = o.upgrade_runs.insert("u".into(), run);
        // Only the member asks for a second approver.
        let _prev = o.app_upgrade_policies.insert(
            "mem".into(),
            UpgradePolicy {
                second_approver: true,
                ..UpgradePolicy::default()
            },
        );
    }
    let in_run = |app: &str, bundle: &str, version: &str, class| {
        let mut cmd = upgrade_to(app, "cora", bundle, Some(("p", version)));
        if let SystemCmd::UpgradeApp {
            class: c,
            owner_approves,
            run,
            ..
        } = &mut cmd
        {
            *c = class;
            *owner_approves = true;
            *run = Some("u".into());
        }
        cmd
    };
    // The instance is judged over the unit: green is refused, the unit's red applies.
    assert_eq!(
        m.run_unproven(in_run("inst", "b1", "1.0.1", Some(green()))),
        Err(UPGRADE_CLASS_MISMATCH),
        "a unit red through its member, logged green"
    );
    let _ok = m
        .run_unproven(in_run("inst", "b1", "1.0.1", Some(red(&telemetry))))
        .unwrap();
    // The member follows: its own policy does not stop the unit half way.
    let _ok = m
        .run_unproven(in_run("mem", "b2", "1.1.0", Some(red(&telemetry))))
        .unwrap();
    assert_eq!(m.state.apps.records["mem"].bundle, "b2");
    // Alone, the member's own policy holds.
    let mut alone = classified();
    instance_of(
        &mut alone,
        "mem",
        "b1",
        json!({ "package": "p", "version": "1.0.0" }),
    );
    if let Some(o) = alone.state.orgs.records.get_mut("cust") {
        let _prev = o.app_upgrade_policies.insert(
            "mem".into(),
            UpgradePolicy {
                second_approver: true,
                ..UpgradePolicy::default()
            },
        );
    }
    let mut cmd = upgrade_to("mem", "cora", "b2", Some(("p", "1.1.0")));
    if let SystemCmd::UpgradeApp {
        class,
        owner_approves,
        ..
    } = &mut cmd
    {
        *class = Some(red(&telemetry));
        *owner_approves = true;
    }
    assert_eq!(alone.run_unproven(cmd), Err(SECOND_APPROVAL_REQUIRED));
}

/// Units nest: a parent unit's first approval may cover a member that is itself the
/// instance of a unit. A live first approval of exactly that member's unit (the same
/// targets) still lets its run through, whichever approval sorts first.
#[test]
fn a_units_own_approval_is_found_past_a_parent_units() {
    use crate::types::{PendingApproval, RunTarget, UpgradePolicy, UpgradeRun};
    let telemetry = ["https://telemetry.example/"];
    let mut m = classified();
    // `inst` created `mid`, which created `leaf`; all on p@1.0.0.
    for id in ["mid", "leaf"] {
        instance_of(
            &mut m,
            id,
            "b1",
            json!({ "package": "p", "version": "1.0.0" }),
        );
    }
    for (parent, name, member) in [("inst", "mid", "mid"), ("mid", "leaf", "leaf")] {
        if let Some(a) = m.state.apps.records.get_mut(parent) {
            let _prev = a.links.insert(name.into(), member.into());
        }
    }
    let to = |app: &str| -> std::collections::BTreeMap<String, RunTarget> {
        std::iter::once((
            app.to_owned(),
            RunTarget {
                package: "p".into(),
                version: "1.1.0".into(),
            },
        ))
        .collect()
    };
    let approval = |targets| PendingApproval {
        package: "p".into(),
        version: "1.1.0".into(),
        targets,
        by: "cora".into(),
        at: 5,
        class: red(&telemetry),
    };
    if let Some(o) = m.state.orgs.records.get_mut("cust") {
        o.upgrade_policy = Some(UpgradePolicy {
            second_approver: true,
            ..UpgradePolicy::default()
        });
        // cora approved both units first: `inst`'s (which covers `mid`, and sorts
        // first) and `mid`'s own.
        let _prev = o
            .pending_upgrades
            .insert("inst".into(), approval(to("mid")));
        let _prev = o
            .pending_upgrades
            .insert("mid".into(), approval(to("leaf")));
        let _prev = o.upgrade_runs.insert(
            "u".into(),
            UpgradeRun {
                run_id: "u".into(),
                package: "p".into(),
                version: "1.1.0".into(),
                team: None,
                cascade: false,
                by: "eve".into(),
                started_at: 9,
                apps: vec!["mid".into(), "leaf".into()],
                done: Vec::new(),
                failed: std::collections::BTreeMap::new(),
                finished: false,
                targets: to("leaf"),
            },
        );
    }
    // eve applies `mid`'s unit, which cora approved.
    let mut cmd = upgrade_to("mid", "eve", "b2", Some(("p", "1.1.0")));
    if let SystemCmd::UpgradeApp {
        class,
        owner_approves,
        run,
        ..
    } = &mut cmd
    {
        *class = Some(red(&telemetry));
        *owner_approves = true;
        *run = Some("u".into());
    }
    let _ok = m.run_unproven(cmd).unwrap();
    let rec = m.state.apps.records["mid"].last_upgrade.clone().unwrap();
    assert_eq!(rec.approved_by.as_deref(), Some("cora"));
}

/// An update on its own that lost to another move of the same app (the app runs its
/// target already, a pass on another node or a person got there first) is not the
/// release's failure: its `UpgradeFailed` changes nothing at apply, so the record keeps
/// the move that won and the release stays eligible.
#[test]
fn an_automatic_failure_that_lost_to_another_move_records_nothing() {
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    let hold_over = 1000 + 24 * 3600;
    let _ok = m
        .run(auto_upgrade(
            "1.0.2",
            "b3",
            Some(green()),
            hold_over,
            Some(taken_on(1, 4)),
        ))
        .unwrap();
    assert!(
        m.state.apps.records["inst"]
            .last_upgrade
            .as_ref()
            .unwrap()
            .ok
    );
    let to = |version: &str| PackageRef {
        package: "p".into(),
        version: version.into(),
        service: None,
        compute: false,
    };
    // The losing pass's note, once the app runs what it was moving to.
    let _ok = m
        .run_unproven(SystemCmd::UpgradeFailed {
            app_id: "inst".into(),
            bundle: "b3".into(),
            by: super::AUTO_UPDATE.into(),
            at: hold_over + 1,
            error: json!({ "code": "UPGRADE_FAILED" }),
            run: None,
            release: Some(to("1.0.2")),
            from_release: None,
        })
        .unwrap();
    let last = m.state.apps.records["inst"].last_upgrade.clone().unwrap();
    assert!(
        last.ok && last.auto,
        "the winning move stays recorded: {last:?}"
    );
    // One that began from a release the app no longer runs is stale too, whatever it
    // was moving to; one that began from where the app is, the release's own, is noted.
    let failed = |version: &str, from: &str| SystemCmd::UpgradeFailed {
        app_id: "inst".into(),
        bundle: "b9".into(),
        by: super::AUTO_UPDATE.into(),
        at: hold_over + 2,
        error: json!("trap"),
        run: None,
        release: Some(to(version)),
        from_release: Some(to(from)),
    };
    assert_eq!(
        failed("1.1.0", "1.0.0").features(),
        [super::cluster_version::Feature::AutoUpdates]
    );
    let _ok = m.run_unproven(failed("1.1.0", "1.0.0")).unwrap();
    assert!(
        m.state.apps.records["inst"]
            .last_upgrade
            .as_ref()
            .unwrap()
            .ok
    );
    let _ok = m.run_unproven(failed("1.1.0", "1.0.2")).unwrap();
    let last = m.state.apps.records["inst"].last_upgrade.clone().unwrap();
    assert!(!last.ok, "the release's own failure is noted: {last:?}");
}

/// An app whose record names no release (`release` absent: a record from before, or its
/// release inferred from its bundle) runs the release `running` derives. An automatic
/// update names that one as where it began, and apply judges it against the same: its own
/// failure is noted, one that another move overtook is not. An automatic failure logged
/// without `from_release` is judged on its target alone, as before the field.
#[test]
fn an_automatic_failure_is_judged_on_the_derived_release_of_an_app_without_one() {
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    instance_of(&mut m, "inst", "b1", Value::Null);
    let to = |version: &str| PackageRef {
        package: "p".into(),
        version: version.into(),
        service: None,
        compute: false,
    };
    let inst = m.state.apps.records["inst"].clone();
    assert!(inst.release.is_none());
    // Where an update on its own begins: the release it runs, derived.
    assert_eq!(m.state.auto_update_from(&inst), Some(to("1.0.0")));
    let failed = |from: Option<&str>| SystemCmd::UpgradeFailed {
        app_id: "inst".into(),
        bundle: "b3".into(),
        by: super::AUTO_UPDATE.into(),
        at: 90_000,
        error: json!("trap"),
        run: None,
        release: Some(to("1.0.2")),
        from_release: from.map(to),
    };
    // Its own failure, from where it is: noted.
    let _ok = m.run_unproven(failed(Some("1.0.0"))).unwrap();
    let last = m.state.apps.records["inst"].last_upgrade.clone();
    assert!(
        last.as_ref().is_some_and(|u| !u.ok),
        "the release's own failure is noted: {last:?}"
    );
    // A failure from a release it never ran (another move won): nothing.
    m.state.apps.records.get_mut("inst").unwrap().last_upgrade = None;
    let _ok = m.run_unproven(failed(Some("1.0.1"))).unwrap();
    assert!(m.state.apps.records["inst"].last_upgrade.is_none(), "stale");
    // An entry without `from_release` is noted unless the app runs the target.
    let _ok = m.run_unproven(failed(None)).unwrap();
    assert!(m.state.apps.records["inst"]
        .last_upgrade
        .as_ref()
        .is_some_and(|u| !u.ok));
}

/// `inst` with a member `kv` of package `q` on 0.1.0, under the automatic policy:
/// `p` 1.0.1's lock pins `kv` at 0.1.1 (it would move the member), 1.0.2's at 0.1.0.
fn auto_unit_fixture() -> SystemMachine {
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    let mut q = m.state.packages.records["p"].clone();
    q.name = "q".into();
    q.versions.clear();
    for version in ["0.1.0", "0.1.1"] {
        let _prev = q.versions.insert(
            version.into(),
            serde_json::from_value(json!({
                "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
                "services": { "": "bq" }, "installedBy": "pam", "installedAt": 0
            }))
            .unwrap(),
        );
    }
    let _prev = m.state.packages.records.insert("q".into(), q);
    instance_of(
        &mut m,
        "kv",
        "bq",
        json!({ "package": "q", "version": "0.1.0" }),
    );
    let _prev = m
        .state
        .apps
        .records
        .get_mut("inst")
        .unwrap()
        .links
        .insert("kv".into(), "kv".into());
    let p = m.state.packages.records.get_mut("p").unwrap();
    for (version, kv) in [("1.0.1", "0.1.1"), ("1.0.2", "0.1.0")] {
        let _prev = p.versions.get_mut(version).unwrap().uses.insert(
            "kv".into(),
            super::ReleaseUse {
                package: "q".into(),
                range: "^0.1".into(),
                version: Some(kv.into()),
            },
        );
    }
    m
}

/// An update on its own moves the instance alone, so it is refused where its release
/// would move the unit's members: by an entry that says so (`members_stay`), or once the
/// logged cluster version brings the rule. An entry logged before either applies as it did.
#[test]
fn an_update_on_its_own_that_would_move_the_units_members_is_refused() {
    use super::cluster_version::Feature;
    use super::AUTO_UPDATE_REFUSED;
    let hold_over = 1000 + 24 * 3600;
    let moving = |members_stay: bool| {
        let mut cmd = auto_upgrade(
            "1.0.1",
            "b3",
            Some(green()),
            hold_over,
            Some(taken_on(1, 7)),
        );
        if let SystemCmd::UpgradeApp {
            members_stay: m, ..
        } = &mut cmd
        {
            *m = members_stay;
        }
        cmd
    };
    assert!(moving(true)
        .features()
        .contains(&Feature::AutoUpdateMembersStay));

    let mut m = auto_unit_fixture();
    assert_eq!(m.run(moving(true)), Err(AUTO_UPDATE_REFUSED));
    // Logged before the rule: applies as it did, and the member stays behind.
    let mut before = auto_unit_fixture();
    let _ok = before.run(moving(false)).unwrap();
    assert_eq!(before.state.apps.records["inst"].bundle, "b3");
    assert_eq!(
        before.state.apps.records["kv"]
            .release
            .as_ref()
            .unwrap()
            .version,
        "0.1.0"
    );

    // The rule in force: the leader leaves 1.0.1 out, and an unmarked entry is refused too.
    let versions = |m: &SystemMachine| -> Vec<String> {
        m.state.auto_update_candidates(hold_over)[0]
            .1
            .iter()
            .map(|r| r.version.clone())
            .collect()
    };
    assert_eq!(versions(&m), ["1.0.2", "1.0.1"]);
    // rc.38 also brings who may use a release: the owner uses these, as public ones.
    for v in m
        .state
        .packages
        .records
        .get_mut("p")
        .unwrap()
        .versions
        .values_mut()
    {
        v.visibility = Some(super::Visibility::Public);
    }
    *m.state.cluster_version = Some(Feature::PrivateReleases.since().into());
    assert_eq!(versions(&m), ["1.0.2"]);
    assert_eq!(m.run(moving(false)), Err(AUTO_UPDATE_REFUSED));
    // A release whose lock keeps the member where it is still applies on its own.
    let mut keeping = auto_upgrade(
        "1.0.2",
        "b3",
        Some(green()),
        hold_over,
        Some(taken_on(1, 7)),
    );
    if let SystemCmd::UpgradeApp { members_stay, .. } = &mut keeping {
        *members_stay = true;
    }
    let _ok = m.run(keeping).unwrap();
    assert_eq!(
        m.state.apps.records["inst"]
            .release
            .as_ref()
            .unwrap()
            .version,
        "1.0.2"
    );
}

/// A member's release is chosen as `unit_members` chooses it for the instance's owner: a
/// private release installed for another organization never makes an update on its own
/// move the unit's members.
#[test]
fn another_orgs_private_member_release_does_not_refuse_an_update_on_its_own() {
    use super::cluster_version::Feature;
    let mut m = auto_unit_fixture();
    let hold_over = 1000 + 24 * 3600;
    *m.state.cluster_version = Some(Feature::PrivateReleases.since().into());
    let q = m.state.packages.records.get_mut("q").unwrap();
    q.signer_id = "did:key:other".into();
    for v in q.versions.values_mut() {
        v.visibility = Some(super::Visibility::Public);
    }
    let private: super::PackageVersion = serde_json::from_value(json!({
        "version": "0.1.2", "mpk": "0.1.2", "mpkSize": 1, "source": "registry",
        "services": { "": "bq" }, "installedBy": "zed", "installedAt": 0,
        "visibility": "private", "orgs": [p("other")],
    }))
    .unwrap();
    let _prev = q.versions.insert("0.1.2".into(), private);
    // The member runs 0.1.1; 1.0.2's lock names no release, only the range.
    m.state.apps.records.get_mut("kv").unwrap().release = Some(super::PackageRef {
        package: "q".into(),
        version: "0.1.1".into(),
        service: None,
        compute: false,
    });
    let p = m.state.packages.records.get_mut("p").unwrap();
    for v in p.versions.values_mut() {
        v.visibility = Some(super::Visibility::Public);
    }
    p.versions
        .get_mut("1.0.2")
        .unwrap()
        .uses
        .get_mut("kv")
        .unwrap()
        .version = None;
    let to = super::PackageRef {
        package: "p".into(),
        version: "1.0.2".into(),
        service: None,
        compute: false,
    };
    assert!(
        !m.state.moves_members(&m.state.apps.records["inst"], &to),
        "0.1.2 is another organization's"
    );
    m.state
        .auto_update_allows(
            &m.state.apps.records["inst"],
            Some(&to),
            Some(&green()),
            hold_over,
            true,
        )
        .unwrap();
}
