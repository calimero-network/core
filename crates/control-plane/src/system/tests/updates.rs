//! Update policies, updates on their own, red updates' first approvals and undo: the
//! [`super::super::updates`] area.

use super::*;
use crate::system::cluster_version::Feature;

/// The cluster version the rules of whole undos hold from.
const WHOLE_UNDOS: &str = Feature::WholeUndos.since();

/// An update's class is judged again where it applies: a move the log shows adds a
/// destination is never applied as green (nor as red leaving that destination out, nor
/// as a class the classifier would never answer), and the class applied is kept on the
/// app's last upgrade. An entry without a class (one whose release could not be read)
/// records none.
#[test]
fn an_updates_class_is_judged_against_the_log_and_recorded() {
    use super::UPGRADE_CLASS_MISMATCH;
    let mut m = classified();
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
    // An entry logged without a class records none.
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

/// A first approval names only a release its approver may use: one private to another
/// organization is refused as a missing one.
#[test]
fn a_first_approval_of_a_release_its_approver_may_not_use_is_refused() {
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

/// An update on its own that changes only the compute component runs on the app's group: from
/// cluster version [`WHOLE_UNDOS`] it needs a restore point with a file, which every version takes.
#[test]
fn an_update_of_the_compute_component_alone_needs_a_restore_point() {
    use super::RESTORE_POINT_REQUIRED;
    let hold_over = 1000 + 24 * 3600;
    let updated = |version: &str, taken| {
        let mut m = auto_fixture();
        *m.state.cluster_version = Some(version.into());
        automatic(&mut m, 24);
        let p = m.state.packages.records.get_mut("p").unwrap();
        let to = p.versions.get_mut("1.0.1").unwrap();
        let _prev = to.services.insert(String::new(), "b1".into());
        let _prev = to.compute.insert(String::new(), "j2".into());
        let mut cmd = auto_upgrade("1.0.1", "b1", Some(green()), hold_over, Some(taken));
        if let SystemCmd::UpgradeApp { compute_bundle, .. } = &mut cmd {
            *compute_bundle = Some("j2".into());
        }
        m.run(cmd)
    };
    let none = crate::types::TakenRestorePoint::default;
    assert_eq!(updated("1.0.13", none()), Ok(Value::Null));
    assert_eq!(updated(WHOLE_UNDOS, none()), Err(RESTORE_POINT_REQUIRED));
    for version in ["1.0.13", WHOLE_UNDOS] {
        assert_eq!(
            updated(version, taken_on(1, 7)),
            Ok(Value::Null),
            "{version}"
        );
    }
}

/// An update applies on its own only to a release the app's owner may use: a stranger to
/// the organization a private release was installed for never moves onto it, from a public
/// one or any other.
#[test]
fn an_update_on_its_own_moves_only_to_a_release_its_owner_may_use() {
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
        left: std::collections::BTreeMap::new(),
        use_backup_secrets: false,
        app_id: "inst".into(),
        apps: serde_json::from_value(apps).unwrap(),
        actor: actor.into(),
        at,
        consent: Value::Null,
        standing: None,
    };
    let within = hold_over + UNDO_WINDOW_SECS;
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
    let args = m.state.undo_args(["inst".to_owned()].iter(), false);
    assert_eq!(args["apps"]["inst"]["to"]["version"], "1.0.0", "{args}");
    assert_eq!(args["apps"]["inst"]["from"]["version"], "1.0.1", "{args}");
    assert_eq!(
        args["apps"]["inst"]["restorePoint"],
        "ab".repeat(32),
        "{args}"
    );
    let before = m.state.apps.records["inst"].group;
    if let Some(a) = m.state.apps.records.get_mut("inst") {
        a.moving = Some("a move under way".into());
    }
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
    assert_eq!(a.moving, None, "the undo takes the place of the move");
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
            secrets_confirmed: false,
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

/// From cluster version [`WHOLE_UNDOS`] a second record of the upgrade the app's record names already keeps
/// the restore point of the first, and is the app's last upgrade as before. A move to another
/// release of the same code, and the same upgrade after an undo, take their own.
#[test]
fn an_upgrade_recorded_twice_keeps_its_first_restore_point() {
    let up = |version: &str, taken| {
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
    let none = crate::types::TakenRestorePoint::default;
    for (version, keeps) in [("1.0.13", false), (WHOLE_UNDOS, true)] {
        let mut m = auto_fixture();
        *m.state.cluster_version = Some(version.into());
        let inst = |m: &SystemMachine| m.state.apps.records["inst"].clone();
        let _ok = (m.run_unproven(up("1.0.1", Some(taken_on(1, 3))))).unwrap();
        let first = inst(&m).restore_point;
        for taken in [Some(none()), None] {
            let _ok = m.run_unproven(up("1.0.1", taken)).unwrap();
            let app = inst(&m);
            assert_eq!(app.restore_point == first, keeps, "{version}: {app:?}");
            let from = app.last_upgrade.unwrap().from_release.unwrap();
            assert_eq!(from.version, "1.0.1", "{version}");
        }
        let _ok = m.run_unproven(up("1.0.2", Some(none()))).unwrap();
        let from = inst(&m).restore_point.unwrap().from_release.unwrap();
        assert_eq!(from.version, "1.0.1", "{version}");

        let mut m = auto_fixture();
        *m.state.cluster_version = Some(version.into());
        let _ok = (m.run_unproven(up("1.0.1", Some(taken_on(1, 3))))).unwrap();
        let _ok = m
            .run_unproven(SystemCmd::UndoUpgrade {
                left: std::collections::BTreeMap::new(),
                use_backup_secrets: false,
                app_id: "inst".into(),
                apps: serde_json::from_value(json!({ "inst": [1, 2] })).unwrap(),
                actor: "cora".into(),
                at: 60,
                consent: Value::Null,
                standing: None,
            })
            .unwrap();
        let (app_id, group) = ("inst".into(), inst(&m).group);
        let _ok = (m.run_unproven(SystemCmd::FinishRestore {
            secrets_confirmed: false,
            app_id,
            group,
        }))
        .unwrap();
        let _ok = (m.run_unproven(up("1.0.1", Some(taken_on(2, 9))))).unwrap();
        let again = inst(&m).restore_point.unwrap();
        assert_eq!(again.file, taken_on(2, 9).file, "{version}");
        assert_eq!(again.from_release.unwrap().version, "1.0.0", "{version}");
    }
}

/// From the cluster version that names restore points in the switch, an upgrade to the code the app's
/// record names already keeps no file, which holds the state of the code before that.
#[test]
fn a_restore_point_beside_code_the_record_names_already_keeps_no_file() {
    let up = |version: &str| {
        let mut cmd = classified_upgrade("cora", version, Some(green()), 50);
        if let SystemCmd::UpgradeApp {
            bundle,
            restore_point,
            ..
        } = &mut cmd
        {
            *bundle = "b3".into();
            *restore_point = Some(taken_on(1, 3));
        }
        cmd
    };
    for (cluster, kept) in [
        (WHOLE_UNDOS, true),
        (Feature::NamedRestorePoints.since(), false),
    ] {
        let mut m = auto_fixture();
        *m.state.cluster_version = Some(cluster.into());
        let _ok = m.run_unproven(up("1.0.1")).unwrap();
        let point = |m: &SystemMachine| m.state.apps.records["inst"].restore_point.clone();
        assert!(point(&m).unwrap().file.is_some(), "{cluster}: other code");
        let _ok = m.run_unproven(up("1.0.2")).unwrap();
        let point = point(&m).unwrap();
        assert_eq!(point.from_release.unwrap().version, "1.0.1", "{cluster}");
        assert_eq!(point.file.is_some(), kept, "{cluster}");
    }
}

/// An undo goes back only to a release that is still installed: a developer who
/// uninstalls a release it no longer offers takes it from the customers' undo too, even
/// where another release ships the same WASM and the bundle stays.
#[test]
fn an_undo_never_returns_to_a_release_that_is_no_longer_installed() {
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
    let undo = || SystemCmd::UndoUpgrade {
        left: std::collections::BTreeMap::new(),
        use_backup_secrets: false,
        app_id: "inst".into(),
        apps: serde_json::from_value(json!({ "inst": [] })).unwrap(),
        actor: "cora".into(),
        at: 60,
        consent: Value::Null,
        standing: None,
    };
    let mut m = moved_to_the_shared_wasm();
    assert_eq!(m.run_unproven(undo()), Err(UNDO_RELEASE_GONE));
    let a = &m.state.apps.records["inst"];
    assert_eq!(
        a.release.as_ref().unwrap().version,
        "1.0.2",
        "nothing moved"
    );
    assert!(a.restore_point.is_some(), "the restore point is kept");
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
    let seeded = || SystemCmd::UndoUpgrade {
        left: std::collections::BTreeMap::new(),
        use_backup_secrets: false,
        app_id: "inst".into(),
        apps: serde_json::from_value(json!({ "inst": [2, 1] })).unwrap(),
        actor: "cora".into(),
        at: 60,
        consent: Value::Null,
        standing: None,
    };
    *m.state.cluster_version = Some(crate::system::cluster_version::supported().to_owned());
    let epoch = m.state.apps.records["inst"].replicas_epoch;
    let _ok = m.run_unproven(seeded()).unwrap();
    assert_eq!(
        m.state.apps.records["inst"].replicas_epoch,
        epoch + 1,
        "a move whose writer read the app before the undo begins no more"
    );
    let _ok = m
        .run_unproven(SystemCmd::UninstallPackage {
            package: "p".into(),
            version: Some("1.0.1".into()),
            actor: "pam".into(),
        })
        .unwrap();
    let _ok = m.run_unproven(seeded()).unwrap();
    // Installed, the release is undone to as ever.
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
    let _ok = m.run_unproven(undo()).unwrap();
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
        if let SystemCmd::UpgradeApp { class: c, run, .. } = &mut cmd {
            *c = class;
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
    if let SystemCmd::UpgradeApp { class, .. } = &mut cmd {
        *class = Some(red(&telemetry));
    }
    assert_eq!(alone.run_unproven(cmd), Err(SECOND_APPROVAL_REQUIRED));
}

/// `app`'s upgrade to `version` at `time`, by run `by_run` or, without one, by a person.
fn moved(app: &str, version: &str, by_run: Option<&str>, time: u64) -> SystemCmd {
    let bundle = if version == "1.1.0" { "b2" } else { "b1" };
    let mut cmd = upgrade_to(app, "cora", bundle, Some(("p", version)));
    if let SystemCmd::UpgradeApp {
        run,
        at,
        restore_point,
        ..
    } = &mut cmd
    {
        *run = by_run.map(str::to_owned);
        *at = time;
        *restore_point = Some(taken_on(1, time));
    }
    cmd
}

/// `inst` and its member `mem` in a cluster at `cluster`, with the unit's runs `first` and `late`
/// to `inst`'s 1.0.1, as `edit` leaves the late one.
fn unit_and_runs(cluster: &str, edit: impl FnOnce(&mut crate::types::UpgradeRun)) -> SystemMachine {
    let mut m = classified();
    register(&mut m, 1, "replica");
    *m.state.cluster_version = Some(cluster.into());
    let release = json!({ "package": "p", "version": "1.0.0" });
    instance_of(&mut m, "mem", "b1", release);
    let inst = m.state.apps.records.get_mut("inst").unwrap();
    let _prev = inst.links.insert("store".into(), "mem".into());
    let to = json!({ "package": "p", "version": "1.0.1" });
    let run = |id: &str| -> crate::types::UpgradeRun {
        let run = json!({
            "runId": id, "package": "p", "version": "1.0.1", "by": "cora", "startedAt": 9,
            "apps": ["inst", "mem"], "done": [], "failed": {}, "finished": false,
            "targets": { "mem": to },
        });
        serde_json::from_value(run).unwrap()
    };
    let mut late = run("late");
    edit(&mut late);
    let org = m.state.orgs.records.get_mut("cust").unwrap();
    for run in [run("first"), late] {
        let _prev = org.upgrade_runs.insert(run.run_id.clone(), run);
    }
    m
}

/// [`unit_and_runs`] with `inst` moved by run `first` (`None`: by a person), then `mem` by `late`.
fn unit_in_two(
    cluster: &str,
    first: Option<&str>,
    edit: impl FnOnce(&mut crate::types::UpgradeRun),
) -> SystemMachine {
    let mut m = unit_and_runs(cluster, edit);
    for (app, run, time) in [("inst", first, 10), ("mem", Some("late"), 20)] {
        let _ok = m.run_unproven(moved(app, "1.0.1", run, time)).unwrap();
    }
    m
}

/// The apps an undo of `inst` reverts.
fn undone_with_inst(m: &SystemMachine) -> Vec<String> {
    m.state.undo_set("inst").unwrap().into_iter().collect()
}

fn undo_unit(apps: Value) -> SystemCmd {
    SystemCmd::UndoUpgrade {
        left: std::collections::BTreeMap::new(),
        use_backup_secrets: false,
        app_id: "inst".into(),
        apps: serde_json::from_value(apps).unwrap(),
        actor: "cora".into(),
        at: 60,
        consent: Value::Null,
        standing: None,
    }
}

/// From cluster version [`WHOLE_UNDOS`] an undo of an instance takes back the members a later run of its unit
/// moved to the release it runs, whether a run or a person moved the instance; not a member moved
/// on since, nor one from before.
#[test]
fn an_undo_takes_back_the_members_a_later_run_of_the_unit_moved() {
    for first in [Some("first"), None] {
        let before = undone_with_inst(&unit_in_two("1.0.13", first, |_| {}));
        assert_eq!(before, ["inst"], "{first:?}");
        let mut m = unit_in_two(WHOLE_UNDOS, first, |_| {});
        *m.state.cluster_version = Some("1.0.13".into());
        assert_eq!(undone_with_inst(&m), ["inst"], "{first:?}: judged by it");
        *m.state.cluster_version = Some(WHOLE_UNDOS.into());
        assert_eq!(undone_with_inst(&m), ["inst", "mem"], "{first:?}");
        for app in ["inst", "mem"] {
            m.state.apps.records.get_mut(app).unwrap().moving = Some("a move under way".into());
        }
        let undo = undo_unit(json!({ "inst": [1], "mem": [1] }));
        let _ok = m.run_unproven(undo.clone()).unwrap();
        for app in ["inst", "mem"] {
            let record = m.state.apps.records[app].clone();
            assert_eq!(record.release.unwrap().version, "1.0.0", "{first:?}: {app}");
            assert_eq!(record.moving, None, "{first:?}: the undo ends {app}'s move");
        }
        let _again = m.run_unproven(undo).unwrap();

        let mut m = unit_in_two(WHOLE_UNDOS, first, |_| {});
        let _ok = m.run_unproven(moved("mem", "1.1.0", None, 30)).unwrap();
        assert_eq!(undone_with_inst(&m), ["inst"], "{first:?}: moved on since");
        let mut m = unit_in_two(WHOLE_UNDOS, first, |_| {});
        let mem = m.state.apps.records.get_mut("mem").unwrap();
        mem.restore_point.as_mut().unwrap().at = 9;
        assert_eq!(undone_with_inst(&m), ["inst"], "{first:?}: from before");
    }
}

/// ... nor one a run moved for another instance, or for another release or package.
#[test]
fn an_undo_leaves_the_members_a_run_moved_for_another_unit() {
    type Edit = fn(&mut crate::types::UpgradeRun);
    let apart: [(&str, Edit); 3] = [
        ("instance", |r| r.apps = vec!["rawapp".into(), "mem".into()]),
        ("release", |r| r.version = "1.1.0".into()),
        ("package", |r| r.package = "q".into()),
    ];
    for (what, edit) in apart {
        let m = unit_in_two(WHOLE_UNDOS, Some("first"), edit);
        assert_eq!(undone_with_inst(&m), ["inst"], "another {what}");
    }
}

/// The members of the instance's own run go back with it at every cluster version.
#[test]
fn an_undo_takes_back_the_members_of_the_same_run() {
    for cluster in ["1.0.13", WHOLE_UNDOS] {
        let mut m = unit_and_runs(cluster, |_| {});
        for (app, time) in [("inst", 10), ("mem", 20)] {
            let cmd = moved(app, "1.0.1", Some("first"), time);
            let _ok = m.run_unproven(cmd).unwrap();
        }
        assert_eq!(undone_with_inst(&m), ["inst", "mem"], "{cluster}");
    }
}

/// An organization keeps its newest runs only; an undo needs none of them.
#[test]
fn an_undo_takes_back_a_units_members_once_their_run_is_forgotten() {
    let mut m = unit_in_two(WHOLE_UNDOS, Some("first"), |_| {});
    for n in 0..crate::types::UPGRADE_RUNS_KEPT {
        let run = json!({
            "runId": format!("next-{n}"), "package": "p", "version": "1.1.0", "by": "cora",
            "startedAt": 30 + n, "apps": [], "done": [], "failed": {}, "finished": false,
        });
        let start = SystemCmd::StartUpgradeRun {
            org: "cust".into(),
            run: Box::new(serde_json::from_value(run).unwrap()),
            consent: Value::Null,
            published: None,
        };
        let _ok = m.run_unproven(start).unwrap();
    }
    assert!(!m.state.orgs.records["cust"]
        .upgrade_runs
        .contains_key("late"));
    assert_eq!(undone_with_inst(&m), ["inst", "mem"]);
}

/// Once an instance moved to another organization, an undo reverts it alone, as the state that
/// holds every organization and the one that holds only its new one say alike.
#[test]
fn an_undo_leaves_the_members_in_another_organization() {
    use super::UNDO_NOT_AS_NAMED;
    for by in ["first", "late"] {
        let mut m = unit_and_runs(WHOLE_UNDOS, |_| {});
        for (app, run, time) in [("inst", "first", 10), ("mem", by, 20)] {
            let _ok = m
                .run_unproven(moved(app, "1.0.1", Some(run), time))
                .unwrap();
        }
        assert_eq!(undone_with_inst(&m), ["inst", "mem"], "{by}");
        m.state.apps.records.get_mut("inst").unwrap().org = "pub".into();
        assert_eq!(undone_with_inst(&m), ["inst"], "{by}: every organization");
        let alone = m.state.undo_set("mem").unwrap();
        assert_eq!(Vec::from_iter(alone), ["mem"], "{by}: the member alone");
        *m.state.cluster_version = Some("1.0.13".into());
        assert_eq!(m.state.undo_set("mem"), Err(UNDO_NOT_AS_NAMED), "{by}");
        *m.state.cluster_version = Some(WHOLE_UNDOS.into());
        let _mem = m.state.apps.records.remove("mem");
        assert_eq!(undone_with_inst(&m), ["inst"], "{by}: its own alone");
    }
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
    if let SystemCmd::UpgradeApp { class, run, .. } = &mut cmd {
        *class = Some(red(&telemetry));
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
                methods: None,
            },
        );
    }
    m
}

/// An update on its own moves the instance alone, so it is refused where its release
/// would move the unit's members.
#[test]
fn an_update_on_its_own_that_would_move_the_units_members_is_refused() {
    use super::AUTO_UPDATE_REFUSED;
    let hold_over = 1000 + 24 * 3600;
    let moving = || {
        auto_upgrade(
            "1.0.1",
            "b3",
            Some(green()),
            hold_over,
            Some(taken_on(1, 7)),
        )
    };

    let mut m = auto_unit_fixture();
    assert_eq!(m.run(moving()), Err(AUTO_UPDATE_REFUSED));

    // The leader leaves 1.0.1 out.
    let versions = |m: &SystemMachine| -> Vec<String> {
        m.state.auto_update_candidates(hold_over)[0]
            .1
            .iter()
            .map(|r| r.version.clone())
            .collect()
    };
    // The owner uses these, as public ones.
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
    assert_eq!(versions(&m), ["1.0.2"]);
    assert_eq!(m.run(moving()), Err(AUTO_UPDATE_REFUSED));
    // A release whose lock keeps the member where it is still applies on its own.
    let keeping = auto_upgrade(
        "1.0.2",
        "b3",
        Some(green()),
        hold_over,
        Some(taken_on(1, 7)),
    );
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
    let mut m = auto_unit_fixture();
    let hold_over = 1000 + 24 * 3600;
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
        )
        .unwrap();
}

/// An upgrade that names its group and frames more pages needs what each brings: an older node
/// can decode neither.
#[test]
fn an_upgrade_that_names_its_group_and_frames_pages_needs_both_features() {
    let framed = crate::types::UpgradeClass {
        class: calimero_bundle::update::Class::Red,
        reasons: vec![calimero_bundle::update::Reason::EmbedAdded {
            member: None,
            package: "p".into(),
            patterns: vec!["widget/*".into()],
        }],
    };
    let mut cmd = classified_upgrade("cora", "1.0.1", Some(framed), 50);
    if let SystemCmd::UpgradeApp { group, .. } = &mut cmd {
        *group = Some(1);
    }
    let needs = cmd.features();
    assert_eq!(needs, vec![Feature::EmbedPages, Feature::WholeUndos]);
}

/// An upgrade's record that names a group, its own or its restore point's, is refused where that is
/// not the app's, or a restore still fills it, and changes nothing. One who may not upgrade the app
/// learns only that. It needs `WholeUndos`; one that names none is as it was.
#[test]
fn an_upgrades_record_is_of_the_apps_present_group() {
    let up = |named: Option<u64>, taken_of: u64| {
        let mut cmd = classified_upgrade("cora", "1.0.1", Some(green()), 50);
        if let SystemCmd::UpgradeApp {
            bundle,
            restore_point,
            group,
            ..
        } = &mut cmd
        {
            *bundle = "b3".into();
            let mut taken = taken_on(1, 3);
            taken.file.as_mut().unwrap().group = taken_of;
            *restore_point = Some(taken);
            *group = named;
        }
        cmd
    };
    let mut m = auto_fixture();
    let before = m.state.apps.records["inst"].clone();
    let (ours, other) = (before.group, before.group + 1);
    for cmd in [up(Some(other), ours), up(Some(ours), other)] {
        assert_eq!(
            cmd.features(),
            vec![crate::system::cluster_version::Feature::WholeUndos]
        );
        assert_eq!(m.run_unproven(cmd), Err(UPGRADED_GROUP_GONE));
        assert_eq!(json!(m.state.apps.records["inst"]), json!(before));
    }
    let mut outsiders = up(Some(other), ours);
    if let SystemCmd::UpgradeApp { actor, .. } = &mut outsiders {
        *actor = "zed".into();
    }
    assert_eq!(
        m.run_unproven(outsiders),
        Err(NOT_AN_UPGRADE_APPROVER.into())
    );
    let filling = crate::types::PendingRestore {
        secrets_as_of: None,
        seed: Some(1),
        source: None,
        use_backup_secrets: false,
    };
    m.state.apps.records.get_mut("inst").unwrap().restore = Some(filling);
    assert_eq!(
        m.run_unproven(up(Some(ours), ours)),
        Err(UPGRADED_GROUP_GONE)
    );
    m.state.apps.records.get_mut("inst").unwrap().restore = None;
    let _ok = m.run_unproven(up(Some(ours), ours)).unwrap();
    assert_eq!(m.state.apps.records["inst"].bundle, "b3");
    let mut m = auto_fixture();
    assert!(up(None, other).features().is_empty());
    let _ok = m.run_unproven(up(None, other)).unwrap();
}

/// An undo is refused where an app is in another group than it says that app leaves.
#[test]
fn an_undo_leaves_the_groups_its_seeds_read() {
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    upgrade_with_point(&mut m, "1.0.1", 50);
    let before = m.state.apps.records["inst"].clone();
    let undo = |group: u64| SystemCmd::UndoUpgrade {
        use_backup_secrets: false,
        left: serde_json::from_value(json!({ "inst": { "group": group, "secretsAsOf": 60 } }))
            .unwrap(),
        app_id: "inst".into(),
        apps: serde_json::from_value(json!({ "inst": [1, 2] })).unwrap(),
        actor: "cora".into(),
        at: 100,
        consent: Value::Null,
        standing: None,
    };
    let refused = m.run_unproven(undo(before.group + 1));
    assert_eq!(refused.unwrap_err(), crate::system::APP_GROUP_CHANGED);
    assert_eq!(json!(m.state.apps.records["inst"]), json!(before));
    let _ok = m.run_unproven(undo(before.group)).unwrap();
    let restore = m.state.apps.records["inst"].restore.clone().unwrap();
    assert_eq!(restore.secrets_as_of, Some(60));
}

/// `inst` upgraded to 1.0.1 and taken back at 100, on a cluster of `version`.
fn undone_at_100(version: &str) -> SystemMachine {
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    *m.state.cluster_version = Some(version.into());
    upgraded_and_undone(&mut m, "1.0.1", 50);
    m
}

/// Upgrades `inst` to `to` at `at`, with a restore point.
fn upgrade_with_point(m: &mut SystemMachine, to: &str, at: u64) {
    let mut up = classified_upgrade("cora", to, Some(green()), at);
    let mut taken = taken_on(1, 3);
    taken.file.as_mut().unwrap().group = m.state.apps.records["inst"].group;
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

/// Upgrades `inst` to `to` at `at` and takes it back 50 seconds later.
fn upgraded_and_undone(m: &mut SystemMachine, to: &str, at: u64) {
    upgrade_with_point(m, to, at);
    let undo = SystemCmd::UndoUpgrade {
        left: std::collections::BTreeMap::new(),
        use_backup_secrets: false,
        app_id: "inst".into(),
        apps: serde_json::from_value(json!({ "inst": [1, 2] })).unwrap(),
        actor: "cora".into(),
        at: at + 50,
        consent: Value::Null,
        standing: None,
    };
    let _ok = m.run_unproven(undo).unwrap();
    let group = m.state.apps.records["inst"].group;
    let app_id = "inst".into();
    let _ok = (m.run_unproven(SystemCmd::FinishRestore {
        secrets_confirmed: false,
        app_id,
        group,
    }))
    .unwrap();
}

/// `cust`'s run `r` of `inst` to 1.0.2, begun at `started_at`.
fn run_begun_at(m: &mut SystemMachine, started_at: u64) {
    let run = json!({
        "runId": "r", "package": "p", "version": "1.0.2", "by": "cora", "startedAt": started_at,
        "apps": ["inst"], "done": [], "failed": {}, "finished": false,
    });
    let org = m.state.orgs.records.get_mut("cust").unwrap();
    let run = serde_json::from_value(run).unwrap();
    let _prev = org.upgrade_runs.insert("r".into(), run);
}

fn failed_to(version: &str, by: &str, run: Option<&str>) -> SystemCmd {
    SystemCmd::UpgradeFailed {
        app_id: "inst".into(),
        bundle: "b3".into(),
        by: by.into(),
        at: 300,
        error: json!("trap"),
        run: run.map(Into::into),
        release: serde_json::from_value(json!({ "package": "p", "version": version })).unwrap(),
        from_release: serde_json::from_value(json!({ "package": "p", "version": "1.0.0" }))
            .unwrap(),
    }
}

/// The releases `inst` could move to on its own.
fn on_its_own(m: &SystemMachine) -> Vec<String> {
    let found = m.state.auto_update_candidates(100_000);
    let to = found.into_iter().filter(|(a, _)| a.app_id == "inst");
    to.flat_map(|(_, to)| to).map(|to| to.version).collect()
}

/// From cluster version [`WHOLE_UNDOS`] a run's failure on an app whose last upgrade is an undo is the run's
/// alone: the app's record goes on naming the undo, and the undone release stays out.
#[test]
fn a_runs_failure_leaves_an_undo_the_apps_last_upgrade() {
    for (version, keeps) in [("1.0.13", false), (WHOLE_UNDOS, true)] {
        let mut m = undone_at_100(version);
        run_begun_at(&mut m, 200);
        let before = m.state.apps.records["inst"].last_upgrade.clone();
        let _ok = (m.run_unproven(failed_to("1.0.2", "cora", Some("r")))).unwrap();
        let after = m.state.apps.records["inst"].last_upgrade.clone();
        assert_eq!(after == before, keeps, "{version}: {after:?}");
        let run = &m.state.orgs.records["cust"].upgrade_runs["r"];
        assert_eq!(run.failed["inst"], json!("trap"), "{version}");
        let left: &[&str] = if keeps { &["1.0.2"] } else { &["1.0.1"] };
        assert_eq!(on_its_own(&m), left, "{version}");
    }
}

/// From cluster version [`WHOLE_UNDOS`] the record of an upgrade that failed after an undo names both
/// releases, so neither applies on its own; it does so through later failures too.
#[test]
fn an_upgrade_that_failed_after_an_undo_keeps_the_undone_release_out() {
    for by in [super::AUTO_UPDATE, "cora"] {
        for (version, keeps) in [("1.0.13", false), (WHOLE_UNDOS, true)] {
            let mut m = undone_at_100(version);
            assert_eq!(on_its_own(&m), ["1.0.2"], "{version}: {by}");
            for _ in 0..2 {
                let _ok = m.run_unproven(failed_to("1.0.2", by, None)).unwrap();
                let left: &[&str] = if keeps { &[] } else { &["1.0.1"] };
                assert_eq!(on_its_own(&m), left, "{version}: {by}");
            }
            let last = json!(m.state.apps.records["inst"].last_upgrade);
            assert_eq!(last["ok"], false, "{last}");
            assert_eq!(last.get("afterUndo").is_some(), keeps, "{last}");
        }
    }
}

/// From cluster version [`WHOLE_UNDOS`] a run moves no app an undo took back since the run began, also where
/// another upgrade failed in between; that failure stays the app's. A later run moves it.
#[test]
fn an_undo_wins_over_a_run_that_began_before_it() {
    use super::RUN_UNDONE;
    let up = || {
        let mut cmd = classified_upgrade("cora", "1.0.2", Some(green()), 250);
        if let SystemCmd::UpgradeApp { bundle, run, .. } = &mut cmd {
            *bundle = "b3".into();
            *run = Some("r".into());
        }
        cmd
    };
    for (version, began, moves) in [
        ("1.0.13", 99, true),
        (WHOLE_UNDOS, 99, false),
        (WHOLE_UNDOS, 100, false),
        (WHOLE_UNDOS, 101, true),
    ] {
        for failed_since in [false, true] {
            let mut m = undone_at_100(version);
            run_begun_at(&mut m, began);
            if failed_since {
                let _ok = m.run_unproven(failed_to("1.1.0", "cora", None)).unwrap();
            }
            let before = m.state.apps.records["inst"].last_upgrade.clone();
            let ran = m.run_unproven(up()).map(drop);
            let want = if moves {
                Ok(())
            } else {
                Err(RUN_UNDONE.into())
            };
            assert_eq!(ran, want, "{version}: begun at {began}");
            if moves {
                continue;
            }
            let _ok = (m.run_unproven(failed_to("1.0.2", "cora", Some("r")))).unwrap();
            assert_eq!(m.state.apps.records["inst"].last_upgrade, before);
            let run = &m.state.orgs.records["cust"].upgrade_runs["r"];
            assert!(run.failed.contains_key("inst"), "{run:?}");
        }
    }
}

/// A run's record of code the app's present group runs already is taken though an undo took the app
/// back since the run began, with its restore point. One of the same code, one that names no group
/// and one of an app without an app component moved nothing there, and are refused.
#[test]
fn a_runs_record_follows_the_code_the_apps_group_runs() {
    use super::RUN_UNDONE;
    let compute_only = |m: &mut SystemMachine| {
        let only = crate::types::Components::ComputeOnly;
        m.state.apps.records.get_mut("inst").unwrap().components = only;
        let package = m.state.packages.records.get_mut("p").unwrap();
        for release in package.versions.values_mut() {
            release.components = only;
            release.compute = std::mem::take(&mut release.services);
        }
    };
    let same_code = |m: &mut SystemMachine| {
        m.state.apps.records.get_mut("inst").unwrap().bundle = "b3".into();
    };
    type Edit<'a> = &'a dyn Fn(&mut SystemMachine);
    let cases: [(&str, bool, Edit<'_>, bool); 4] = [
        ("other code", true, &|_| {}, true),
        ("no group named", false, &|_| {}, false),
        ("the same code", true, &same_code, false),
        ("no app component", true, &compute_only, false),
    ];
    for (what, names_group, edit, taken) in cases {
        let mut m = undone_at_100(WHOLE_UNDOS);
        run_begun_at(&mut m, 99);
        edit(&mut m);
        let now = m.state.apps.records["inst"].clone();
        let mut up = classified_upgrade("cora", "1.0.2", Some(green()), 98);
        if let SystemCmd::UpgradeApp {
            bundle,
            run,
            group,
            restore_point,
            ..
        } = &mut up
        {
            *bundle = "b3".into();
            *run = Some("r".into());
            *group = names_group.then_some(now.group);
            let mut point = taken_on(1, 9);
            point.file.as_mut().unwrap().group = now.group;
            *restore_point = Some(point);
        }
        let ran = m.run_unproven(up).map(drop);
        let want = if taken {
            Ok(())
        } else {
            Err(RUN_UNDONE.into())
        };
        assert_eq!(ran, want, "{what}");
        let after = &m.state.apps.records["inst"];
        if !taken {
            assert_eq!(json!(after), json!(now), "{what}");
            continue;
        }
        assert_eq!(after.bundle, "b3");
        let last = after.last_upgrade.as_ref().unwrap();
        assert!(last.ok && !last.undo && last.run.as_deref() == Some("r"));
        let back = after.restore_point.as_ref().unwrap();
        assert_eq!(back.from_release.as_ref().unwrap().version, "1.0.0");
        assert!(back.file.is_some(), "{back:?}");
    }
}

/// After an undo no release at or below the undone one applies on its own: neither an older one
/// nor one undone before it.
#[test]
fn no_release_at_or_below_an_undone_one_applies_on_its_own() {
    let mut m = undone_at_100(WHOLE_UNDOS);
    assert_eq!(on_its_own(&m), ["1.0.2"]);
    upgraded_and_undone(&mut m, "1.0.2", 200);
    assert!(on_its_own(&m).is_empty(), "undone one after the other");
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    upgraded_and_undone(&mut m, "1.0.2", 50);
    assert!(on_its_own(&m).is_empty(), "1.0.1 is below it");
}

/// Adds `version` to `inst`'s package, as 1.0.2 is.
fn also_released(m: &mut SystemMachine, version: &str) {
    let p = m.state.packages.records.get_mut("p").unwrap();
    let mut v = p.versions["1.0.2"].clone();
    v.version = version.into();
    let _new = p.versions.insert(version.into(), v);
}

/// An upgrade that fails between two undos, or after them, brings no undone release back.
#[test]
fn a_failure_between_two_undos_leaves_the_undone_releases_out() {
    for by in [super::AUTO_UPDATE, "cora"] {
        let mut m = undone_at_100(WHOLE_UNDOS);
        let _ok = m.run_unproven(failed_to("1.0.2", by, None)).unwrap();
        assert!(on_its_own(&m).is_empty());
        upgraded_and_undone(&mut m, "1.0.2", 400);
        assert!(on_its_own(&m).is_empty());
        let _ok = m.run_unproven(failed_to("1.0.2", by, None)).unwrap();
        assert!(on_its_own(&m).is_empty());
        also_released(&mut m, "1.0.3");
        assert_eq!(on_its_own(&m), ["1.0.3"], "a newer one still applies");
    }
}

/// "At or below the undone release" is the order of versions, a pre-release below its release, and
/// only within the undone release's package.
#[test]
fn an_undone_pre_release_leaves_out_what_is_at_or_below_it() {
    let mut m = undone_at_100(WHOLE_UNDOS);
    for v in ["1.0.1-rc.1", "1.0.3-rc.1", "1.0.3-rc.2", "1.0.3"] {
        also_released(&mut m, v);
    }
    let newer = ["1.0.3", "1.0.3-rc.2", "1.0.3-rc.1", "1.0.2"];
    assert_eq!(on_its_own(&m), newer);
    let undone = |m: &mut SystemMachine, package: &str, v: &str| {
        let app = m.state.apps.records.get_mut("inst").unwrap();
        let last = app.last_upgrade.as_mut().unwrap();
        let from = last.from_release.as_mut().unwrap();
        from.package = package.into();
        from.version = v.into();
    };
    undone(&mut m, "p", "1.0.3-rc.2");
    assert_eq!(on_its_own(&m), ["1.0.3"]);
    undone(&mut m, "p", "1.0.3");
    assert!(on_its_own(&m).is_empty());
    undone(&mut m, "q", "9.0.0");
    assert_eq!(on_its_own(&m).len(), 6, "another package's release");
}

/// An app that runs a release its record cannot name is no candidate for any, until a person's
/// upgrade or another group ends that.
#[test]
fn an_app_with_no_undo_left_waits_for_a_person() {
    let hold_over = 1000 + 24 * 3600;
    let mut m = auto_fixture();
    automatic(&mut m, 24);
    let candidates = |m: &SystemMachine| m.state.auto_update_candidates(hold_over).len();
    assert_eq!(candidates(&m), 1);
    let group = m.state.apps.records["inst"].group;
    let noted = |version: &str, code: &str| SystemCmd::UpgradeFailed {
        app_id: "inst".into(),
        bundle: "b9".into(),
        by: crate::system::AUTO_UPDATE.into(),
        at: hold_over,
        error: json!({ "code": code, "group": group }),
        run: None,
        release: Some(
            serde_json::from_value(json!({ "package": "p", "version": version })).unwrap(),
        ),
        from_release: None,
    };
    let _ok = m.run_unproven(noted("1.0.1", "UPGRADE_FAILED")).unwrap();
    assert_eq!(candidates(&m), 1, "another release may still apply");
    let _ok = (m.run_unproven(noted("1.0.1", crate::system::NO_UNDO_LEFT))).unwrap();
    assert_eq!(candidates(&m), 0);
    m.state.apps.records.get_mut("inst").unwrap().group += 1;
    assert_eq!(candidates(&m), 1, "a restore gave it another group");
}
