//! Differences between an app's replicas: the [`super::super::differences`] records.

use super::*;
use crate::system::{
    difference_args, DifferenceRecord, FoundedAgain, Sighting, DIFFERENCE_CHANGED,
    MAX_DIFFERING_NODES, MAX_SIGHTINGS, STILL_IN_GROUP,
};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
/// How many histories each test of [`no_difference_is_lost`] makes up, and how long each is.
const CASES: u64 = 500;
const STEPS: usize = 40;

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
        agreed: BTreeMap::new(),
        confirmed: None,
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
        record: None,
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
            record: None,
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

/// At the limit nothing is dropped: the record is full, and open until that is signed off.
#[test]
fn a_full_record_is_open_until_it_is_signed_off() {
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
        let _ok = m.run(checked(2, 9, 1, &[(1, A), (2, A), (3, B)])).unwrap();
        let cmd = decide(&m, 2, 9, A);
        let _ok = m.run(cmd).unwrap();
        m
    };
    let again = |m: &mut SystemMachine, index: u64, of: &[(u64, &str)]| {
        let _ok = m.run(checked(2, index, 1, of)).unwrap();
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
    let _ok = m.run(checked(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let _ok = m.run(checked(2, 20, 2, &[(2, A), (3, B)])).unwrap();
    let cmd = decide(&m, 2, 9, A);
    let _ok = m.run(cmd).unwrap();
    let cmd = decide(&m, 2, 20, B);
    let _ok = m.run(cmd).unwrap();
    let _ok = m.run(checked(2, 40, 1, &[(1, A), (3, B)])).unwrap();
    assert!(record(&m, 2).is_open());
}

/// A proof given before a decision counts no more from the first index they differed at: a later
/// decision, or a report that comes after one, does not make that index a later one.
#[test]
fn a_record_keeps_the_lowest_index_and_tells_two_decisions_apart() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(checked(2, 20, 1, &[(1, A), (3, B)])).unwrap();
    let cmd = decide(&m, 2, 20, A);
    let _ok = m.run(cmd).unwrap();
    let first = record(&m, 2);
    assert_eq!(first.from, Some(20));
    // The same node at a lower index, told late: nothing to decide, and it counts from there.
    let _ok = m.run(checked(2, 9, 2, &[(2, A), (3, B)])).unwrap();
    assert!(!record(&m, 2).is_open());
    assert_eq!(record(&m, 2).from, Some(9));
    let _ok = m.run(checked(2, 40, 1, &[(1, B), (2, A)])).unwrap();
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
    let open = record(&m, 2).seen(2);
    for (group, replicas) in [(2, [4, 5, 6]), (2, [1, 2, 3]), (6, [1, 2, 3])] {
        mirror(&mut m, group, &replicas);
        assert_eq!(record(&m, 2).seen(2), open);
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
            FoundedAgain {
                at: 9000,
                backup_at: None,
            },
        );
    };
    founded(&mut m);
    assert_eq!(record(&m, 2).seen(2), open);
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
    let _ok = m.run(checked(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let _ok = m
        .run(checked(2, 9, 1, &[(1, A), (4, A), (3, B), (5, B)]))
        .unwrap();
    assert_eq!(record(&m, 2).open[0].confirmed, [3, 5].into());
    let _ok = m.run(report(2, 9, 2, &[(2, A), (6, B)])).unwrap();
    assert!(record(&m, 2).open[0].confirmed.is_empty());
    let _ok = m.run(checked(2, 9, 7, &[(7, A), (6, B)])).unwrap();
    let held = record(&m, 2);
    assert_eq!((held.open.len(), held.open[0].nodes().count()), (1, 7));
    assert!(held.open[0].confirmed.is_empty(), "nor by a later one");
    let mut cmd = report(2, 5, 1, &[(1, A), (3, B)]);
    if let SystemCmd::ReportDifference { confirmed, .. } = &mut cmd {
        *confirmed = Some(7);
    }
    let _ok = m.run(cmd).unwrap();
    assert!(
        record(&m, 2).open[1].confirmed.is_empty(),
        "it is not named"
    );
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

/// [`report`] borne out by the node that heard it, the last one named.
fn checked(group: u64, index: u64, by: u64, of: &[(u64, &str)]) -> SystemCmd {
    let mut cmd = report(group, index, by, of);
    if let SystemCmd::ReportDifference { confirmed, .. } = &mut cmd {
        *confirmed = of.last().map(|(node, _)| *node);
    }
    cmd
}

fn agreement(index: u64, nodes: &[u64], by: u64) -> SystemCmd {
    SystemCmd::NoteAgreement {
        group: 2,
        index,
        nodes: nodes.iter().copied().collect(),
        by,
    }
}

/// Nodes that agreed since are not in the difference that is shown any more: what they show later is
/// one of its own, and the decision on the first says nothing of it.
#[test]
fn a_difference_after_an_agreement_is_another_one() {
    for heard in [report, checked] {
        let (mut m, ..) = proven_cluster();
        // 3 is wrong at 100, agrees again, then 1 is wrong at 500; 2 has not answered either time.
        let _ok = m.run(heard(2, 100, 1, &[(1, A), (3, B)])).unwrap();
        let _ok = m.run(heard(2, 200, 1, &[(1, A), (3, C)])).unwrap();
        assert_eq!(record(&m, 2).open.len(), 1, "it goes on");
        let _ok = m.run(agreement(300, &[3], 1)).unwrap();
        let _ok = m.run(heard(2, 500, 1, &[(1, B), (3, C)])).unwrap();
        let cmd = decide(&m, 2, 100, A);
        let _ok = m.run(cmd).unwrap();
        let open = record(&m, 2).open;
        assert_eq!(open.iter().map(|s| s.index).collect::<Vec<_>>(), [500]);
        let cmd = decide(&m, 2, 500, C);
        let _ok = m.run(cmd).unwrap();
        assert!(!record(&m, 2).is_open());
    }
}

/// Nodes of one side agree all along, and one with a node the sighting does not name may be of
/// another state now.
#[test]
fn an_agreement_within_a_side_ends_nothing() {
    let (mut m, ..) = proven_cluster();
    let three = [(1, A), (2, A), (3, B)];
    let _ok = m.run(checked(2, 100, 1, &three)).unwrap();
    let _ok = m.run(agreement(150, &[2], 1)).unwrap();
    let _ok = m.run(checked(2, 160, 1, &three)).unwrap();
    assert_eq!(record(&m, 2).open.len(), 1);
    let _ok = m.run(agreement(170, &[3], 4)).unwrap();
    let _ok = m.run(checked(2, 180, 1, &three)).unwrap();
    assert_eq!(record(&m, 2).open.len(), 2);
}

/// [`checked`] from a node that knows of these later agreements.
fn told(index: u64, of: &[(u64, &str)], since: &[(u64, u64)]) -> SystemCmd {
    let mut cmd = checked(2, index, 1, of);
    if let SystemCmd::ReportDifference { agreed, .. } = &mut cmd {
        *agreed = since.iter().copied().collect();
    }
    cmd
}

/// An agreement counts however root heard of it: with the first report, with one that goes on or
/// joins another, or by what was decided before.
#[test]
fn an_agreement_told_with_a_report_counts() {
    let two = [(1, A), (3, B)];
    let shown_after = |cmds: &[SystemCmd], last: &[(u64, &str)]| {
        let (mut m, ..) = proven_cluster();
        for cmd in cmds {
            let _ok = m.run(cmd.clone()).unwrap();
        }
        let _ok = m.run(checked(2, 12, 1, last)).unwrap();
        let open = record(&m, 2).open;
        open.iter().map(|s| s.index).collect::<Vec<_>>()
    };
    let first = [told(5, &two, &[(3, 10)])];
    assert_eq!(shown_after(&first, &two), [5, 12]);
    let goes_on = [told(5, &two, &[]), told(8, &two, &[(3, 10)])];
    assert_eq!(shown_after(&goes_on, &two), [5, 12]);
    let other = [(1, A), (2, C)];
    let joins = [told(5, &two, &[]), told(5, &other, &[(2, 10)])];
    assert_eq!(shown_after(&joins, &other), [5, 12]);
}

/// What was known of a node decided wrong outlasts a later decision on it.
#[test]
fn an_agreement_after_a_decision_outlasts_the_next_one() {
    let wrong_at_5 = |of: &[(u64, &str)]| {
        let (mut m, ..) = proven_cluster();
        let _ok = m.run(checked(2, 5, 1, of)).unwrap();
        let cmd = decide(&m, 2, 5, A);
        let _ok = m.run(cmd).unwrap();
        m
    };
    let open = |m: &SystemMachine| {
        let open = record(m, 2).open;
        open.iter().map(|s| s.index).collect::<Vec<_>>()
    };
    let three = [(1, A), (2, B), (3, C)];

    let mut m = wrong_at_5(&[(1, A), (3, B)]);
    let _ok = m.run(agreement(10, &[3], 1)).unwrap();
    let _ok = m.run(checked(2, 7, 1, &three)).unwrap();
    let _ok = m.run(checked(2, 12, 1, &[(1, A), (3, C)])).unwrap();
    assert_eq!(open(&m), [7, 12], "one told late does not hide it");

    let mut m = wrong_at_5(&[(1, A), (3, B)]);
    let _ok = m.run(checked(2, 7, 1, &three)).unwrap();
    let alike = [(1, A), (2, C), (3, C)];
    let _ok = m.run(told(8, &alike, &[(3, 10)])).unwrap();
    let cmd = decide(&m, 2, 7, A);
    let _ok = m.run(cmd).unwrap();
    let _ok = m.run(checked(2, 12, 1, &[(1, A), (3, C)])).unwrap();
    assert_eq!(open(&m), [8, 12]);

    // Two found wrong that agree may both still be.
    let mut m = wrong_at_5(&[(1, A), (2, B), (3, B)]);
    let _ok = m.run(agreement(10, &[2, 3], 2)).unwrap();
    let _ok = m.run(checked(2, 12, 1, &[(1, A), (3, C)])).unwrap();
    assert!(!record(&m, 2).is_open());
}

/// The lowest agreement after a decision counts: one at a made-up index hides nothing before it.
#[test]
fn an_agreement_at_a_high_index_hides_nothing() {
    let decided = || {
        let (mut m, ..) = proven_cluster();
        let _ok = m.run(checked(2, 9, 1, &[(1, A), (3, B)])).unwrap();
        let cmd = decide(&m, 2, 9, A);
        let _ok = m.run(cmd).unwrap();
        let _ok = m.run(agreement(u64::MAX, &[3], 7)).unwrap();
        m
    };
    let differs = |m: &mut SystemMachine| {
        let _ok = m.run(report(2, 40, 1, &[(1, A), (3, C)])).unwrap();
        record(m, 2).is_open()
    };
    assert!(!differs(&mut decided()), "it was never repaired");
    let mut m = decided();
    let _ok = m.run(agreement(30, &[3], 1)).unwrap();
    let _ok = m.run(agreement(35, &[3], 1)).unwrap();
    assert_eq!(record(&m, 2).settled[&3].again_after, Some(30));
    assert!(differs(&mut m), "repaired at 30, different at 40");
    let mut m = decided();
    mirror(&mut m, 2, &[1, 2]);
    mirror(&mut m, 2, &[1, 2, 3]);
    assert!(differs(&mut m), "it left the app");
}

/// One that leaves the app while its difference is open starts anew where it is added again.
#[test]
fn a_node_that_left_while_its_difference_was_open_counts_again() {
    let (mut m, ..) = proven_cluster();
    let two = [(1, A), (3, B)];
    let _ok = m.run(checked(2, 9, 1, &two)).unwrap();
    mirror(&mut m, 2, &[1, 2]);
    mirror(&mut m, 2, &[1, 2, 3]);
    let cmd = decide(&m, 2, 9, A);
    let _ok = m.run(cmd).unwrap();
    let _ok = m.run(checked(2, 40, 1, &two)).unwrap();
    assert!(record(&m, 2).is_open());
}

/// A decision on what nobody confirmed closes it and settles no node, and it hides no difference
/// before the index it names.
#[test]
fn a_decision_on_an_unconfirmed_index_hides_nothing() {
    let (mut m, ..) = proven_cluster();
    let made_up = report(2, u64::MAX, 7, &[(1, A), (3, B), (7, A)]);
    let _ok = m.run(made_up).unwrap();
    let _ok = m.run(checked(2, 20, 1, &[(1, A), (3, B)])).unwrap();
    assert_eq!(record(&m, 2).open.len(), 2);
    let cmd = decide(&m, 2, u64::MAX, A);
    let _ok = m.run(cmd).unwrap();
    assert!(record(&m, 2).settled.is_empty());
    let cmd = decide(&m, 2, 20, A);
    let _ok = m.run(cmd).unwrap();
    assert!(!record(&m, 2).is_open());
    let _ok = m.run(agreement(30, &[3], 1)).unwrap();
    let _ok = m.run(report(2, 40, 1, &[(1, A), (3, C)])).unwrap();
    assert!(record(&m, 2).is_open());

    // The same where the whole record of a group the app left is closed.
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(report(2, 90, 7, &[(1, A), (7, B)])).unwrap();
    let _ok = m.run(checked(2, 20, 1, &[(1, A), (3, B)])).unwrap();
    mirror(&mut m, 6, &[1, 2, 3]);
    let cmd = none_right(&m, 2);
    let _ok = m.run(cmd).unwrap();
    let settled = record(&m, 2).settled;
    assert_eq!(settled.into_keys().collect::<Vec<_>>(), [1, 3]);
}

/// Who said that there was more than it holds is shown, also where the rest is known, and the
/// operator signs that off in the app's group once each sighting is decided.
#[test]
fn a_report_of_more_names_its_node_and_can_be_signed_off() {
    let (mut m, ..) = proven_cluster();
    let _ok = m.run(checked(2, 9, 1, &[(1, A), (3, B)])).unwrap();
    let _ok = m.run(checked(2, 9, 7, &[(1, A), (7, B)])).unwrap();
    let more = |by: u64, of: &[(u64, &str)]| {
        let mut cmd = checked(2, 9, by, of);
        if let SystemCmd::ReportDifference { more, .. } = &mut cmd {
            *more = true;
        }
        cmd
    };
    let _ok = m.run(more(3, &[(1, A), (3, B)])).unwrap();
    let held = record(&m, 2);
    assert!(held.open[0].reported.contains_key(&3));
    assert_eq!(held.full_by, [(3, 1003)].into());
    let cmd = none_right(&m, 2);
    assert_eq!(m.run(cmd).unwrap_err(), STILL_IN_GROUP);
    let cmd = decide(&m, 2, 9, A);
    let _ok = m.run(cmd).unwrap();
    let signed_before = none_right(&m, 2);
    let _ok = m.run(more(7, &[(1, A), (7, B)])).unwrap();
    assert_eq!(m.run(signed_before).unwrap_err(), DIFFERENCE_CHANGED);
    let cmd = none_right(&m, 2);
    let _ok = m.run(cmd).unwrap();
    let held = record(&m, 2);
    assert!(!held.is_open() && held.full_by.is_empty());
}

/// Root refuses a report on a group it does not know the app ran on. The operator ends what the node
/// that found it shows, with the record itself, and only for a group no app runs on.
#[test]
fn a_difference_of_a_group_root_never_noted_ends_with_a_decision() {
    let (mut m, ..) = proven_cluster();
    *m.state.cluster_version = Some("1.0.15".into());
    mirror(&mut m, 3, &[1, 2, 3]);
    *m.state.cluster_version = Some("1.0.16".into());
    assert!(m.run(report(2, 9, 1, &[(1, A), (3, B)])).is_err());
    let mut found = DifferenceRecord {
        app: "app".into(),
        ..DifferenceRecord::default()
    };
    found.add(sighting(9, &[(1, A), (3, B)]));
    let end = |group: u64, seen: &str, found: &DifferenceRecord| {
        let mut cmd = decision(group, None, seen, None);
        if let SystemCmd::DecideDifference { record, .. } = &mut cmd {
            *record = Some(Box::new(found.clone()));
        }
        cmd
    };
    let there = end(3, &found.seen(3), &found);
    assert_eq!(m.run(there).unwrap_err(), DIFFERENCE_CHANGED);
    let mut other = found.clone();
    other.add(sighting(20, &[(1, A), (2, B)]));
    let not_signed_for = end(2, &found.seen(2), &other);
    assert_eq!(m.run(not_signed_for).unwrap_err(), DIFFERENCE_CHANGED);
    let mut many = found.clone();
    for i in 0..=MAX_SIGHTINGS as u64 {
        many.open.push(sighting(30 + i, &[(1, A), (3, B)]));
    }
    let too_many = end(2, &many.seen(2), &many);
    assert_eq!(m.run(too_many).unwrap_err(), DIFFERENCE_CHANGED);
    assert!(m.state.apps.differences.is_empty());
    let mut told = found.clone();
    (told.decided_at, told.settled) = (Some(u64::MAX), record(&m, 2).settled);
    let _ok = m.run(end(2, &found.seen(2), &told)).unwrap();
    let held = record(&m, 2);
    assert_eq!((held.is_open(), held.from), (false, Some(9)));
    assert_eq!(held.decided_at, Some(5000));
}

/// A decision is later than each before it on any group of the app, and than the reports it is on.
#[test]
fn decisions_on_an_app_are_in_order_over_its_groups() {
    let (mut m, ..) = proven_cluster();
    let two = [(1, A), (3, B)];
    let at = |m: &mut SystemMachine, group: u64, index: u64, when: u64| {
        let mut cmd = decide(m, group, index, A);
        if let SystemCmd::DecideDifference { at, .. } = &mut cmd {
            *at = when;
        }
        let _ok = m.run(cmd).unwrap();
        record(m, group).decided_at
    };
    let early = |mut cmd: SystemCmd| {
        if let SystemCmd::ReportDifference { at, .. } = &mut cmd {
            *at = 1;
        }
        cmd
    };
    let _ok = m.run(early(checked(2, 9, 1, &two))).unwrap();
    mirror(&mut m, 6, &[1, 2, 3]);
    let _ok = m.run(early(checked(6, 9, 1, &two))).unwrap();
    assert_eq!(at(&mut m, 6, 9, 100), Some(100));
    assert_eq!(at(&mut m, 2, 9, 50), Some(101));
    let _ok = m.run(checked(6, 40, 2, &[(1, A), (2, B)])).unwrap();
    assert_eq!(at(&mut m, 6, 40, 50), Some(1002), "reported then");
}

/// What a decision or an agreement may say at each step of [`no_difference_is_lost`].
#[derive(Default)]
struct Told {
    /// Each decision that named the node wrong: its index and the step its sighting came at.
    wrong: Vec<(u64, usize)>,
    /// Each agreement with a node never found wrong: its index and step, and since which index that
    /// node was right. Two that were wrong alike agree all along.
    agreed: Vec<(u64, usize, u64)>,
}

impl Told {
    /// Whether it was right again after `from`, by what came since step `since`, and by `until`.
    fn was_right(&self, from: u64, since: usize, until: u64) -> bool {
        let says = |(at, step, right): &(u64, usize, u64)| {
            *step > since && *right <= from && from < *at && *at <= until
        };
        self.agreed.iter().any(says)
    }
}

/// Three replicas that become wrong and right again at random, a leader that compares when it can,
/// reports that come late or that nobody could confirm, false agreements and an operator who decides
/// late: each true report is shown when it comes, or was decided at its index or later, or is a node
/// found wrong that nothing said was right since.
fn no_difference_is_lost(first: u64) {
    use crate::system::differences::{decide, note_agreement, report};
    let hex = |of: u64| format!("{of:064x}");
    let (mut shown, mut hidden) = (0_u32, 0_u32);
    let founded = proven_cluster().0.state;
    for seed in first..first + CASES {
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut roll = |below: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random % below
        };
        let mut state = founded.clone();
        // By node, what is wrong with its state: 0 is right.
        let mut now = BTreeMap::from([(1_u64, 0_u64), (2, 0), (3, 0)]);
        let mut right_since = BTreeMap::from([(1_u64, 0_u64), (2, 0), (3, 0)]);
        let mut told: BTreeMap<u64, Told> = BTreeMap::new();
        let mut came: BTreeMap<(u64, u32), usize> = BTreeMap::new();
        let mut late: Vec<(u64, BTreeMap<u64, u64>)> = Vec::new();
        let mut index = 10;
        for step in 0..STEPS {
            index += 1 + roll(3);
            let node = 1 + roll(3);
            let was = now[&node];
            match roll(4) {
                0 => {
                    let _was = now.insert(node, 1 + roll(3));
                }
                1 => {
                    let _was = now.insert(node, 0);
                }
                _ => {}
            }
            if now[&node] != 0 {
                let _wrong = right_since.insert(node, u64::MAX);
            } else if was != 0 {
                let _again = right_since.insert(node, index);
            }
            let leader = 1 + roll(3);
            let mut reports = Vec::new();
            for peer in (1..=3).filter(|p| *p != leader) {
                if roll(4) == 0 {
                    continue; // it does not answer
                }
                if now[&leader] != now[&peer] {
                    let mut found = now.clone();
                    found.retain(|n, _| [leader, peer].contains(n) || roll(2) == 0);
                    reports.push((index, found));
                    continue;
                }
                let nodes = [leader, peer].into();
                let _ok = note_agreement(&mut state, 2, index, &nodes);
                for (n, other) in [(leader, peer), (peer, leader)] {
                    if told.get(&other).is_none_or(|t| t.wrong.is_empty()) {
                        let right = right_since[&other];
                        told.entry(n).or_default().agreed.push((index, step, right));
                    }
                }
            }
            if roll(6) == 0 {
                let nodes = [1 + roll(3), 1 + roll(3)].into();
                let _ok = note_agreement(&mut state, 2, roll(200), &nodes);
            }
            if roll(4) == 0 {
                late.append(&mut reports);
            } else if roll(3) == 0 {
                reports.append(&mut late);
            }
            for (at, found) in reports {
                let digests: BTreeMap<_, _> = found.iter().map(|(n, d)| (*n, hex(*d))).collect();
                let by = *digests.keys().next().unwrap();
                let confirmed = (roll(3) > 0).then_some(by);
                let of = ("app".to_owned(), 2, None);
                let said = (by, 1, confirmed);
                let _ok = report(
                    &mut state,
                    of,
                    (at, 1),
                    &digests,
                    BTreeMap::new(),
                    said,
                    false,
                );
                let held = &state.apps.differences[&2];
                let new = Sighting::of(at, 1, &digests).unwrap();
                let _first = came.entry((at, 1)).or_insert(step);
                let is_shown = held.full
                    || held.open.iter().any(|s| {
                        s.shows(&new)
                            && !(found.keys()).any(|n| {
                                let since = came[&(s.index, 1)];
                                let other_side = s.digest_of(*n) != Some(hex(0).as_str());
                                let told = told.get(n).filter(|_| other_side);
                                told.is_some_and(|t| t.was_right(s.index, since, at))
                            })
                    });
                let decided = |n: &u64| {
                    told.get(n).is_some_and(|t| {
                        let still = |(wrong, since): &(u64, usize)| {
                            at <= *wrong || !t.was_right(*wrong, *since, at)
                        };
                        t.wrong.iter().any(still)
                    })
                };
                let left = new.sides.values().filter(|side| !side.iter().all(decided));
                let is_decided = left.count() < 2;
                assert!(
                    is_shown || is_decided,
                    "seed {seed} step {step}: {found:?} at {at} is lost: {held:#?}"
                );
                (shown, hidden) = (shown + u32::from(is_shown), hidden + u32::from(!is_shown));
            }
            if roll(5) == 0 {
                let held = state.apps.differences.get(&2).cloned().unwrap_or_default();
                let right = hex(0);
                let can = |s: &&Sighting| s.sides.contains_key(&right);
                let some: Vec<_> = held.open.iter().filter(can).collect();
                if some.is_empty() {
                    continue;
                }
                let one = some[usize::try_from(roll(some.len() as u64)).unwrap()];
                let seen = one.seen("app", 2);
                let of = ("app", 2);
                let _ok = decide(
                    &mut state,
                    of,
                    Some(one.index),
                    &seen,
                    Some(&right),
                    None,
                    1,
                )
                .unwrap();
                if !one.confirmed.is_empty() {
                    for n in one.nodes().filter(|n| !one.sides[&right].contains(n)) {
                        let since = came[&(one.index, 1)];
                        told.entry(n).or_default().wrong.push((one.index, since));
                    }
                }
            }
        }
    }
    assert!(
        shown > 1000 && hidden > 1000,
        "{shown} shown, {hidden} hidden"
    );
}

/// One test per 500 seeds, so each stays within CI's per-test time.
macro_rules! no_difference_is_lost {
    ($($name:ident = $first:literal),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                no_difference_is_lost($first);
            }
        )*
    };
}

no_difference_is_lost!(
    no_difference_is_lost_from_seed_0 = 0,
    no_difference_is_lost_from_seed_500 = 500,
    no_difference_is_lost_from_seed_1000 = 1000,
    no_difference_is_lost_from_seed_1500 = 1500,
    no_difference_is_lost_from_seed_2000 = 2000,
    no_difference_is_lost_from_seed_2500 = 2500
);
