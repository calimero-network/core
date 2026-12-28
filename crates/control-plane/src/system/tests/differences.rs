//! Differences between an app's replicas: the [`super::super::differences`] records.

use super::*;
use crate::system::{
    difference_args, DifferenceRecord, Sighting, DIFFERENCE_CHANGED, MAX_DIFFERING_NODES,
    MAX_SIGHTINGS, STILL_IN_GROUP,
};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn digests(of: &[(u64, &str)]) -> BTreeMap<u64, String> {
    of.iter().map(|(n, d)| (*n, (*d).to_owned())).collect()
}

fn sighting(index: u64, of: &[(u64, &str)]) -> Sighting {
    Sighting::of(index, 1, &digests(of)).unwrap()
}

/// Node `by`'s report on group `group` of `proven_cluster`'s app, which runs on group 2.
fn report(group: u64, index: u64, by: u64, of: &[(u64, &str)]) -> SystemCmd {
    SystemCmd::ReportDifference {
        app_id: "app".into(),
        group,
        index,
        version: 1,
        digests: digests(of),
        more: false,
        founding: None,
        confirmed: false,
        by,
        at: 1000 + by,
    }
}

fn record(m: &SystemMachine, group: u64) -> DifferenceRecord {
    let held = m.state.apps.differences.get(&group);
    held.cloned().unwrap_or_default()
}

/// The signed decision that `right` was right in the sighting at `index` as `m` holds it now.
fn decide(m: &SystemMachine, group: u64, index: u64, right: &str) -> SystemCmd {
    let held = record(m, group);
    let open = held.open.iter().find(|s| s.index == index).unwrap();
    decision(group, Some(index), &open.seen("app", group), Some(right))
}

/// The signed decision that no replica of `group` was right.
fn none_right(m: &SystemMachine, group: u64) -> SystemCmd {
    decision(group, None, &record(m, group).seen(group), None)
}

fn decision(group: u64, index: Option<u64>, seen: &str, right: Option<&str>) -> SystemCmd {
    SystemCmd::DecideDifference {
        app_id: "app".into(),
        group,
        index,
        seen: seen.into(),
        right: right.map(Into::into),
        at: 5000,
        proof: signed(
            "app",
            "__digest_difference",
            &difference_args(group, index, seen, right),
        ),
    }
}

/// The app of `proven_cluster` as its organization's mirror brings it to root.
fn mirror(m: &mut SystemMachine, group: u64, replicas: &[u64]) {
    use crate::system::tenant_sync::{apply_mirror, TenantRecord};
    let mut app = m.state.apps.records["app"].clone();
    app.group = group;
    app.replicas = replicas.to_vec();
    let org = app.org.clone();
    let tenant = *m.state.tenant_groups.entry(org.clone()).or_insert(7);
    let base = m.state.mirrored.get(&org).copied().unwrap_or_default();
    let record = TenantRecord::App {
        id: "app".into(),
        record: Some(Box::new(app)),
        moved_to: None,
    };
    apply_mirror(&mut m.state, &org, tenant, base, base + 1, vec![record]).unwrap();
}

/// The operator's signature names the group, the index, what it saw and which side is right.
#[test]
fn a_difference_is_decided_with_the_operators_signature() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let seen = record(&m, 2).open[0].seen("app", 2);
    for other in [
        difference_args(3, Some(9), &seen, Some(A)),
        difference_args(2, Some(8), &seen, Some(A)),
        difference_args(2, Some(9), "", Some(A)),
        difference_args(2, Some(9), &seen, Some(B)),
    ] {
        let cmd = SystemCmd::DecideDifference {
            app_id: "app".into(),
            group: 2,
            index: Some(9),
            seen: seen.clone(),
            right: Some(A.into()),
            at: 0,
            proof: signed("app", "__digest_difference", &other),
        };
        assert!(m.run(cmd).is_err(), "{other}");
    }
    assert!(record(&m, 2).is_open());
    let real = decide(&m, 2, 9, A);
    let _ok = m.run(real.clone()).unwrap();
    assert!(!record(&m, 2).is_open());
    assert_eq!(record(&m, 2).decided_at, Some(5000));
    assert_eq!(m.run(real).unwrap_err(), "that consent was used already");
}

/// A report adds to the record, whoever sends it and whatever it holds, and says it only once.
#[test]
fn reports_only_add() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let _ok = m.run(report(2, 40, 1, &[(1, C), (3, A)])).unwrap();
    assert_eq!(record(&m, 2).open.len(), 1, "the same two nodes differ on");
    let _ok = m.run(report(2, 41, 2, &[(1, C), (2, B)])).unwrap();
    let _ok = m.run(report(2, 9, 2, &[(1, B), (2, A), (3, A)])).unwrap();
    let held = record(&m, 2);
    let first = (held.open.iter()).map(|s| (s.index, s.digests()));
    assert_eq!(
        first.collect::<Vec<_>>(),
        [
            (9, digests(&[(1, A), (3, B)])),
            (41, digests(&[(1, C), (2, B)])),
            (9, digests(&[(1, B), (2, A), (3, A)])),
        ]
    );
    let reporters = held.open.iter().map(|s| s.reported.clone());
    let want = [[(1, 1001)], [(2, 1002)], [(2, 1002)]].map(BTreeMap::from);
    assert_eq!(reporters.collect::<Vec<_>>(), want);
}

/// Reports on one index that do not contradict each other are one sighting, of every node.
#[test]
fn reports_on_one_index_join() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let _ok = m.run(report(2, 9, 2, &[(1, A), (2, A), (3, B)])).unwrap();
    let held = record(&m, 2);
    assert_eq!(held.open.len(), 1);
    assert_eq!(held.open[0].digests(), digests(&[(1, A), (2, A), (3, B)]));
    assert_eq!(held.open[0].reported.len(), 2);
}

/// A report is refused unless its node is in it, it shows a difference, and it fits its app.
#[test]
fn a_report_names_its_node_a_difference_and_the_app() {
    let (mut m, ..) = proven_cluster();
    let many: Vec<(u64, &str)> = (0..=MAX_DIFFERING_NODES as u64)
        .map(|n| (n, if n == 0 { A } else { B }))
        .collect();
    for (what, cmd) in [
        ("not its own", report(2, 9, 2, &[(1, A), (3, B)])),
        ("alike", report(2, 9, 1, &[(1, A), (3, A)])),
        ("alone", report(2, 9, 1, &[(1, A)])),
        ("no digest", report(2, 9, 1, &[(1, A), (3, "zz")])),
        ("too many", report(2, 9, 1, &many)),
    ] {
        assert!(m.run(cmd).is_err(), "{what}");
    }
    let mut unknown = report(2, 9, 1, &[(1, A), (3, B)]);
    if let SystemCmd::ReportDifference { app_id, .. } = &mut unknown {
        *app_id = "gone".into();
    }
    assert_eq!(m.run(unknown).unwrap_err(), "no such app");
    assert!(m.state.apps.differences.is_empty());

    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    m.state.apps.differences.get_mut(&2).unwrap().app = "other".into();
    assert!(m.run(report(2, 50, 1, &[(1, A), (2, B)])).is_err());
    assert_eq!(record(&m, 2).app, "other");
}

/// At the limit nothing is dropped: the record is full, and only "none was right" closes it.
#[test]
fn a_full_record_closes_only_with_none_right() {
    let (mut m, ..) = proven_cluster();
    let nodes = |i: u64| [(1, A), (10 + i, B)];
    for i in 0..MAX_SIGHTINGS as u64 {
        let _ok = m.run(report(2, 9 + i, 1, &nodes(i))).unwrap();
    }
    assert!(!record(&m, 2).full);
    let _ok = m.run(report(2, 90, 1, &nodes(80))).unwrap();
    let held = record(&m, 2);
    assert_eq!((held.open.len(), held.full), (MAX_SIGHTINGS, true));
    let other = |index| sighting(index, &[(1, A), (99, B)]);
    assert!(held.needs_no(&other(9)) && !held.needs_no(&other(8)));
    for i in 0..MAX_SIGHTINGS as u64 {
        let cmd = decide(&m, 2, 9 + i, A);
        let _ok = m.run(cmd).unwrap();
    }
    assert!(record(&m, 2).open.is_empty());
    assert!(record(&m, 2).is_open(), "more was reported than it shows");
    mirror(&mut m, 6, &[1, 2, 3]);
    let cmd = none_right(&m, 2);
    let _ok = m.run(cmd).unwrap();
    assert!(!record(&m, 2).is_open());
}

/// A node that could not keep all it saw says so with `more`, and the record is full.
#[test]
fn a_report_of_more_than_it_holds_marks_the_record_full() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let mut again = report(2, 9, 1, &[(1, A), (3, B)]);
    if let SystemCmd::ReportDifference { more, .. } = &mut again {
        *more = true;
    }
    let _ok = m.run(again).unwrap();
    assert!(record(&m, 2).full);
}

/// A decision signed before a report added to its sighting, or for another one, decides nothing.
#[test]
fn a_decision_lands_only_on_what_was_signed_for() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let signed_before = decide(&m, 2, 9, A);
    let _ok = m.run(report(2, 9, 2, &[(2, B), (1, A)])).unwrap();
    assert_eq!(m.run(signed_before).unwrap_err(), DIFFERENCE_CHANGED);
    let seen = record(&m, 2).open[0].seen("app", 2);
    for cmd in [
        decision(2, Some(9), &seen, Some(C)),
        decision(2, Some(8), &seen, Some(A)),
        decision(3, Some(9), &seen, Some(A)),
    ] {
        assert_eq!(m.run(cmd).unwrap_err(), DIFFERENCE_CHANGED);
    }
    assert_eq!(record(&m, 2).open.len(), 1);

    mirror(&mut m, 6, &[1, 2, 3]);
    let whole = none_right(&m, 2);
    let _ok = m.run(report(2, 41, 2, &[(2, B), (4, C)])).unwrap();
    assert_eq!(m.run(whole).unwrap_err(), DIFFERENCE_CHANGED);
    assert!(record(&m, 2).is_open());
}

/// While the app runs on the group, one of its replicas is right or it is restored first.
#[test]
fn a_decision_in_the_apps_group_names_a_side_that_is_there() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 4, &[(4, A), (3, B)])).unwrap();
    let cmd = none_right(&m, 2);
    assert_eq!(m.run(cmd).unwrap_err(), STILL_IN_GROUP);
    let cmd = decide(&m, 2, 9, A);
    assert!(m.run(cmd).is_err(), "node 4 is no replica");
    assert!(record(&m, 2).is_open());
    mirror(&mut m, 6, &[1, 2, 3]);
    let cmd = decide(&m, 2, 9, A);
    let _ok = m.run(cmd).unwrap();
    assert!(!record(&m, 2).is_open(), "of an earlier group, any side");
}

/// A node decided wrong is not reported again as it differs on, but another node is, and so is
/// the same one after it left the app or had the leader's state again.
#[test]
fn a_node_decided_wrong_counts_again_once_it_was_repaired() {
    let decided = || {
        let (mut m, ..) = proven_cluster();
        let _ok = m.run(report(2, 9, 1, &[(1, A), (2, A), (3, B)])).unwrap();
        let cmd = decide(&m, 2, 9, A);
        let _ok = m.run(cmd).unwrap();
        m
    };
    let again = |m: &mut SystemMachine, index: u64, of: &[(u64, &str)]| {
        let _ok = m.run(report(2, index, 1, of)).unwrap();
        record(m, 2).is_open()
    };
    let three = [(1, A), (2, A), (3, C)];
    let agrees = |m: &mut SystemMachine, index: u64| {
        let _ok = m
            .run(SystemCmd::NoteAgreement {
                group: 2,
                index,
                nodes: [2, 3].into(),
                by: 1,
            })
            .unwrap();
    };
    assert!(!again(&mut decided(), 40, &three));
    assert!(again(&mut decided(), 40, &[(1, A), (2, B), (3, C)]));

    let mut m = decided();
    mirror(&mut m, 2, &[1, 2]);
    mirror(&mut m, 2, &[1, 2, 3]);
    assert!(!again(&mut m, 8, &three), "told late");
    assert!(again(&mut m, 40, &three), "added again");

    let mut m = decided();
    agrees(&mut m, 9);
    assert!(!again(&mut m, 30, &three), "not later than the decision");
    agrees(&mut m, 30);
    assert!(!again(&mut m, 29, &three), "told late");
    assert!(again(&mut m, 30, &three), "repaired, then different");
}

/// A node decided wrong and later found right differs anew from then on.
#[test]
fn a_later_decision_for_a_node_ends_what_an_earlier_one_said_of_it() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let _ok = m.run(report(2, 20, 2, &[(2, A), (3, B)])).unwrap();
    let cmd = decide(&m, 2, 9, A);
    let _ok = m.run(cmd).unwrap();
    let cmd = decide(&m, 2, 20, B);
    let _ok = m.run(cmd).unwrap();
    let _ok = m.run(report(2, 40, 1, &[(1, A), (3, B)])).unwrap();
    assert!(record(&m, 2).is_open());
}

/// A proof given before a decision counts no more from the first index they differed at: a later
/// decision, or a report that comes after one, does not make that index a later one.
#[test]
fn a_record_keeps_the_lowest_index_and_tells_two_decisions_apart() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 20, 1, &[(1, A), (3, B)])).unwrap();
    let cmd = decide(&m, 2, 20, A);
    let _ok = m.run(cmd).unwrap();
    let first = record(&m, 2);
    assert_eq!(first.from, Some(20));
    // The same node at a lower index, told late: nothing to decide, and it counts from there.
    let _ok = m.run(report(2, 9, 2, &[(2, A), (3, B)])).unwrap();
    assert!(!record(&m, 2).is_open());
    assert_eq!(record(&m, 2).from, Some(9));
    let _ok = m.run(report(2, 40, 1, &[(1, B), (2, A)])).unwrap();
    let cmd = decide(&m, 2, 40, A);
    let _ok = m.run(cmd).unwrap();
    let second = record(&m, 2);
    assert_eq!(second.from, Some(9));
    assert!(second.decided_at > first.decided_at, "both at one time");
    let mut more_than_it_holds = report(2, 50, 1, &[(1, B), (2, A)]);
    if let SystemCmd::ReportDifference { more, .. } = &mut more_than_it_holds {
        *more = true;
    }
    let _ok = m.run(more_than_it_holds).unwrap();
    assert_eq!(record(&m, 2).from, Some(0));
}

/// An open record outlasts a move, its undo, a restore and a new founding, a closed one stays a
/// closed one, and both go with the app.
#[test]
fn a_record_stays_until_it_is_decided_or_its_app_is_deleted() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let open = record(&m, 2);
    for (group, replicas) in [(2, [4, 5, 6]), (2, [1, 2, 3]), (6, [1, 2, 3])] {
        mirror(&mut m, group, &replicas);
        assert_eq!(record(&m, 2), open);
    }
    let node = crate::types::NodeRecord {
        id: 7,
        addr: "http://n7/".into(),
        zone: String::new(),
        role: crate::types::NodeRole::Replica,
        pool: String::new(),
        slots: 0,
    };
    let founded = |m: &mut SystemMachine| {
        super::super::refound(
            &mut m.state,
            std::slice::from_ref(&node),
            3,
            "second".into(),
        );
    };
    founded(&mut m);
    assert_eq!(record(&m, 2), open);
    let mut m = {
        let (mut m, ..) = proven_cluster();
        let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
        let cmd = decide(&m, 2, 9, A);
        let _ok = m.run(cmd).unwrap();
        m
    };
    founded(&mut m);
    assert_eq!(record(&m, 2).decided_at, Some(5000));
    assert!(!record(&m, 2).is_open());

    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    *m.state.cluster_version = Some("1.0.16".into());
    mirror(&mut m, 6, &[1, 2, 3]);
    assert!(m.state.apps.earlier_groups["app"].contains(&2));
    let _ok = m.run(report(6, 9, 1, &[(1, A), (3, B)])).unwrap();
    let mut other = record(&m, 2);
    other.app = "other".into();
    let _new = m.state.apps.differences.insert(8, other);
    let _ok = m.run_unproven(delete_app("app", "alice")).unwrap();
    let left = m.state.apps.differences.keys().copied().collect::<Vec<_>>();
    assert_eq!(left, [8]);
    assert!(m.state.apps.earlier_groups.is_empty());
}

/// A report is on the app's present group, or on one it left while root noted it: the latest 16.
#[test]
fn a_report_names_a_group_the_app_ran_on() {
    let (mut m, ..) = proven_cluster();
    *m.state.cluster_version = Some("1.0.16".into());
    let of = [(1, A), (3, B)];
    let unknown = "the app never ran on that group, as far as this founding of the cluster knows";
    assert_eq!(m.run(report(3, 9, 1, &of)).unwrap_err(), unknown);
    for group in 3..=19 {
        mirror(&mut m, group, &[1, 2, 3]);
    }
    assert_eq!(m.run(report(2, 9, 1, &of)).unwrap_err(), unknown);
    let _ok = m.run(report(3, 9, 1, &of)).unwrap();
    let _ok = m.run(report(19, 9, 1, &of)).unwrap();

    let (mut m, ..) = proven_cluster();
    *m.state.cluster_version = Some("1.0.15".into());
    mirror(&mut m, 3, &[1, 2, 3]);
    assert!(
        m.state.apps.earlier_groups.is_empty(),
        "an older node notes none"
    );
}

/// Two foundings use the same group ids: a report from another one's logs is refused.
#[test]
fn a_report_is_of_this_founding() {
    let (mut m, ..) = proven_cluster();
    let from = |id: Option<&str>| {
        let mut cmd = report(2, 9, 1, &[(1, A), (3, B)]);
        if let SystemCmd::ReportDifference { founding, .. } = &mut cmd {
            *founding = id.map(Into::into);
        }
        cmd
    };
    assert!(m.run(from(Some("second"))).is_err());
    *m.state.founding_id = Some("second".into());
    assert!(m.run(from(None)).is_err());
    let _ok = m.run(from(Some("second"))).unwrap();
}

/// A sighting counts as confirmed while each report it joins was.
#[test]
fn a_sighting_joined_by_an_unchecked_report_is_unconfirmed() {
    let (mut m, ..) = proven_cluster();
    let checked = |mut cmd: SystemCmd| {
        if let SystemCmd::ReportDifference { confirmed, .. } = &mut cmd {
            *confirmed = true;
        }
        cmd
    };
    let _ok = m.run(checked(report(2, 9, 1, &[(1, A), (3, B)]))).unwrap();
    assert!(record(&m, 2).open[0].confirmed);
    let _ok = m
        .run(checked(report(2, 9, 2, &[(1, A), (2, A)])))
        .unwrap_err();
    let _ok = m.run(report(2, 9, 2, &[(2, A), (3, B)])).unwrap();
    let held = record(&m, 2);
    assert_eq!((held.open.len(), held.open[0].confirmed), (1, false));
}

/// What the operator signs of a sighting changes with each part of it but its reporters.
#[test]
fn what_is_signed_names_all_of_a_sighting() {
    let one = sighting(9, &[(1, A), (3, B)]);
    let seen = one.seen("app", 2);
    let mut reported = one.clone();
    let _new = reported.reported.insert(1, 5);
    assert_eq!(reported.seen("app", 2), seen);
    let mut version = one.clone();
    version.version = 2;
    for other in [
        one.seen("other", 2),
        one.seen("app", 3),
        version.seen("app", 2),
        sighting(8, &[(1, A), (3, B)]).seen("app", 2),
        sighting(9, &[(1, A), (3, C)]).seen("app", 2),
        sighting(9, &[(1, A), (4, B)]).seen("app", 2),
    ] {
        assert_ne!(other, seen);
    }
}
