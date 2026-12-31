use std::io::Cursor;

use calimero_log::testing::entry;
use calimero_log::{StateDigest, DIGEST_VERSION};

use super::*;
use crate::backup::pack::{End, Pack, PackWriter, PieceOf, Proving, RowOf};

const KEY: [u8; 32] = [6; 32];
const OWN: &str = "1.0.0";

fn history(group: u64, founding: &str) -> History {
    History {
        app: "app".into(),
        group,
        founding: founding.into(),
    }
}

fn id(term: u64, index: u64) -> LogId {
    entry(term, index, None).log_id
}

/// The digest at `index` of the one state there is in these tests.
fn at(index: u64) -> DigestAt {
    DigestAt {
        index,
        digest: StateDigest::of_row(b"at", &index.to_be_bytes()),
    }
}

fn proof(index: u64) -> Proof {
    Proof {
        at: at(index),
        digest_version: DIGEST_VERSION,
        agreed: [1, 2].into(),
        voters: vec![[1, 2, 3].into()],
        decided_at: None,
    }
}

/// When each entry of [`minutes`]' log was applied: ten seconds into its minute.
fn applied(index: u64) -> u64 {
    match index {
        0..=10 => 10,
        11..=20 => 70,
        21..=35 => 130,
        _ => 250,
    }
}

fn copy(last: LogId, proof: Option<Proof>) -> CopyAt {
    CopyAt {
        name: format!("copy at {}", last.index),
        manifest: CopyManifest {
            format: 2,
            merod: OWN.into(),
            release: "test".into(),
            node: 1,
            of: history(5, "f0"),
            last,
            digest: at(last.index).digest,
            digest_version: DIGEST_VERSION,
            state_bytes: 1,
            state_rows: 1,
            at: applied(last.index),
            guessed: false,
            confirmed_at: None,
            file_bytes: 0,
            sha256: String::new(),
            needed_to_read: Vec::new(),
        },
        proof,
    }
}

/// What a node's pack says of the app: a log up to `committed`, and the entries `piece` of it.
#[derive(Clone)]
struct Says {
    minute: u64,
    node: NodeId,
    of: History,
    /// The term of every entry, and of the one before them.
    term: (u64, u64),
    piece: Option<(u64, u64)>,
    committed: u64,
    complete: bool,
    proof: Option<Proof>,
    doubt: Option<Doubt>,
    digest_version: u32,
    /// When its last entry was applied, by its node's clock.
    at: u64,
    guessed: bool,
    proving: Proving,
}

fn says(minute: u64, piece: Option<(u64, u64)>, committed: u64) -> Says {
    Says {
        minute,
        node: 1,
        of: history(5, "f0"),
        term: (1, 1),
        piece,
        committed,
        complete: true,
        proof: Some(proof(committed)),
        doubt: None,
        digest_version: DIGEST_VERSION,
        at: match piece {
            Some(_) => minute * 60 + 10,
            None => applied(committed).min(minute * 60 + 10),
        },
        guessed: false,
        proving: Proving::Proven,
    }
}

/// The row as it is read back from a pack that was written and sealed.
fn row(s: Says) -> RowAt {
    let pack = format!("{}.{}.0000000000000000.pack", s.minute, s.node);
    let mut w = PackWriter::new(Vec::new(), &KEY, &pack, s.minute, s.node, OWN).unwrap();
    let (term, before) = s.term;
    let piece = s.piece.map(|(first, last)| PieceOf {
        before: first.checked_sub(1).map(|i| id(before, i)),
        last: id(term, last),
        entries: Box::new((first..=last).map(move |i| Ok(entry(term, i, None)))),
        added: &[],
        removed: &[],
        whole_parts: false,
        digests: &[],
        end: End {
            digest_before: None,
            digest: at(last).digest,
            digest_version: s.digest_version,
            state_bytes: 1,
            state_rows: 1,
            at: s.at,
            guessed: s.guessed,
        },
    });
    w.app(RowOf {
        of: s.of,
        committed: Some(id(term, s.committed)),
        complete: s.complete,
        at: Some(s.at),
        guessed: s.guessed,
        confirmed_at: s.complete.then_some(s.minute * 60 + 40),
        proving: match s.proving {
            Proving::Proven if s.proof.is_none() => Proving::NotYet,
            proving => proving,
        },
        proof: s.proof,
        doubt: s.doubt,
        piece,
    })
    .unwrap();
    let bytes = w.finish().unwrap();
    let read = Pack::open(Cursor::new(&bytes), &KEY, &pack, OWN).unwrap();
    RowAt {
        row: read.row(0).unwrap().clone(),
        pack,
        number: 0,
        minute: s.minute,
        node: s.node,
        merod: OWN.into(),
    }
}

/// A copy at 10, and minutes 1 to 4: entries 11-20, 21-35, none, 36-40.
fn minutes() -> Vec<Says> {
    vec![
        says(1, Some((11, 20)), 20),
        says(2, Some((21, 35)), 35),
        says(3, None, 35),
        says(4, Some((36, 40)), 40),
    ]
}

fn backups(copies: Vec<CopyAt>, rows: Vec<Says>) -> Backups {
    Backups::new(
        copies,
        rows.into_iter().map(row).collect(),
        &[],
        DIGEST_VERSION,
    )
}

fn good() -> Vec<CopyAt> {
    vec![copy(id(1, 10), Some(proof(10)))]
}

fn plan(b: &Backups, minute: u64) -> Result<Plan, Refusal> {
    let want = Want {
        minute,
        ..Want::default()
    };
    b.plan(&want, &CancellationToken::new())
}

fn unproven(b: &Backups, minute: u64) -> Result<Plan, Refusal> {
    let want = Want {
        minute,
        founding: None,
        unproven: true,
    };
    b.plan(&want, &CancellationToken::new())
}

fn further(file: &str, than: &str, near: Near) -> Refusal {
    Refusal::FurtherBefore {
        file: format!("pieces/{file}").into(),
        than: format!("pieces/{than}").into(),
        near,
    }
}

fn near(before: Option<u64>, after: Option<u64>) -> Near {
    Near { before, after }
}

/// The copy it starts from, the last entry of each piece, the end, and the proofs it passes.
fn told(p: &Plan) -> (u64, Vec<u64>, u64, Vec<u64>) {
    (
        p.copy.manifest.last.index,
        p.steps.iter().map(|s| s.what.last.index).collect(),
        p.end.index,
        p.checks.iter().map(|d| d.index).collect(),
    )
}

#[test]
fn a_minute_is_the_copy_before_it_and_every_piece_up_to_it() {
    let mut copies = good();
    copies.push(copy(id(1, 35), Some(proof(35))));
    let b = backups(copies, minutes());
    let of = |m| told(&plan(&b, m).unwrap());
    assert_eq!(of(1), (10, vec![20], 20, vec![10, 20]));
    assert_eq!(of(2), (35, vec![], 35, vec![35]));
    assert_eq!(of(3), of(2), "nothing was written in it");
    assert_eq!(of(4), (35, vec![40], 40, vec![35, 40]));
    assert_eq!(of(4), told(&plan(&b, 4).unwrap()));
    let one = plan(&b, 4).unwrap();
    assert!(one.proven && one.minute == 4);
    assert_eq!(
        (one.steps[0].pack.as_str(), one.steps[0].piece),
        ("4.1.0000000000000000.pack", 0)
    );

    // The first copy alone gives every minute too.
    let b = backups(good(), minutes());
    let all = told(&plan(&b, 4).unwrap());
    assert_eq!(all, (10, vec![20, 35, 40], 40, vec![10, 20, 35, 40]));
}

#[test]
fn a_missing_piece_ends_the_chain_where_it_was() {
    for (missing, near) in [(1, near(Some(1), None)), (0, near(None, None))] {
        let mut rows = minutes();
        // The pack is lost, or its row for the app is.
        rows[missing].piece = None;
        rows[missing].complete = false;
        let after = if missing == 0 { 10 } else { 20 };
        let gap = plan(&backups(good(), rows), 4).unwrap_err();
        assert_eq!(gap, Refusal::Gap { after, near });
        assert_eq!(gap.code(), "BACKUP_GAP");
    }
    // A copy after the hole gives what came after it.
    let mut rows = minutes();
    let _lost = rows.remove(1);
    let mut copies = good();
    copies.push(copy(id(1, 35), Some(proof(35))));
    let b = backups(copies, rows);
    assert_eq!(told(&plan(&b, 4).unwrap()).0, 35);
    assert_eq!(told(&plan(&b, 2).unwrap()), (35, vec![], 35, vec![35]));
    let no_copy = plan(&backups(vec![], minutes()), 4).unwrap_err();
    assert!(matches!(no_copy, Refusal::Gap { after: 0, .. }));
}

/// By index alone it would go on: the replay takes entry 21 of a later term after 20 of the first.
#[test]
fn a_piece_that_stands_on_another_term_does_not_join() {
    let mut rows = minutes();
    rows[1].term = (2, 2);
    rows.truncate(2);
    let gap = plan(&backups(good(), rows.clone()), 2).unwrap_err();
    let near = near(Some(1), None);
    assert_eq!(gap, Refusal::Gap { after: 20, near });
    rows[1].term = (2, 1);
    let b = backups(good(), rows);
    assert_eq!(plan(&b, 2).unwrap().end, id(2, 35));
}

#[test]
fn pieces_of_two_writers_may_overlap_and_the_furthest_is_taken() {
    let mut rows = minutes();
    let mut second = says(2, Some((15, 38)), 38);
    second.node = 2;
    rows.push(second);
    let _idle = rows.remove(2); // it ends at 35
    let b = backups(good(), rows);
    // The minute ends at the later of the two ends it was given.
    assert_eq!(
        told(&plan(&b, 2).unwrap()),
        (10, vec![20, 38], 38, vec![10, 20, 35, 38])
    );
    assert_eq!(told(&plan(&b, 4).unwrap()).1, [20, 38, 40]);
    // Also when a shorter one begins after it.
    let mut rows = minutes();
    rows.push(says(2, Some((5, 38)), 38));
    rows.push(says(2, Some((9, 12)), 12));
    let b = backups(good(), rows);
    assert_eq!(told(&plan(&b, 4).unwrap()).1, [38, 40]);
}

#[test]
fn an_idle_app_whose_last_piece_was_lost_is_a_gap() {
    let mut rows = minutes();
    rows[1].piece = None;
    let b = backups(good(), rows);
    let near = near(Some(1), None);
    assert_eq!(plan(&b, 3).unwrap_err(), Refusal::Gap { after: 20, near });
}

#[test]
fn a_minute_no_pack_names_or_calls_complete_is_refused_with_the_nearest() {
    let mut rows = minutes();
    rows[0].complete = false;
    let b = backups(good(), rows);
    let e = plan(&b, 1).unwrap_err();
    assert_eq!(e, Refusal::NotNamed(near(None, Some(2))));
    assert_eq!(e.code(), "MINUTE_NOT_BACKED_UP");
    assert!(
        e.to_string().contains("before it is none, after it 2"),
        "{e}"
    );
    // Only after the last minute that can be had may a later pack still say more.
    let quiet = "named only every 10 minutes: ask again after that, or take the nearest";
    let e = plan(&b, 9).unwrap_err();
    assert_eq!(e, Refusal::NotNamed(near(Some(4), None)));
    assert!(e.to_string().contains(quiet), "{e}");
    for near in [
        near(Some(1), Some(4)),
        near(None, Some(2)),
        near(None, None),
    ] {
        let e = Refusal::NotNamed(near);
        assert!(!e.to_string().contains(quiet), "{e}");
    }
    let empty = plan(&backups(vec![], vec![]), 1).unwrap_err();
    assert_eq!((&empty, empty.code()), (&Refusal::None, "BACKUP_NOT_FOUND"));
}

#[test]
fn two_foundings_are_told_apart_and_never_mixed() {
    // The other founding's pieces fit by index and term.
    let mut rows = minutes();
    let mut foreign = says(2, Some((21, 35)), 35);
    foreign.of = history(5, "f1");
    rows[1] = foreign;
    let b = backups(good(), rows);
    let e = plan(&b, 2).unwrap_err();
    assert_eq!(e, Refusal::Foundings(["f0".into(), "f1".into()].into()));
    assert_eq!(e.code(), "FOUNDING_NOT_CLEAR");
    let of = |founding: &str, minute| {
        let want = Want {
            minute,
            founding: Some(founding.into()),
            unproven: false,
        };
        b.plan(&want, &CancellationToken::new())
    };
    assert_eq!(of("f0", 1).unwrap().end.index, 20);
    let gap = of("f0", 4).unwrap_err();
    assert!(matches!(gap, Refusal::Gap { after: 20, .. }), "{gap}");
    let gap = of("f1", 2).unwrap_err();
    assert!(matches!(gap, Refusal::Gap { after: 0, .. }), "{gap}");
    // One that is not at hand is answered with those that are.
    assert_eq!(of("f2", 1).unwrap_err(), e);
}

#[test]
fn an_app_that_moved_to_another_log_is_taken_from_the_one_it_ran_in() {
    let mut rows = minutes();
    rows.truncate(2);
    let mut after = says(5, None, 7);
    (after.of, after.at) = (history(6, "f0"), 310);
    rows.push(after);
    let mut copies = good();
    let mut second = copy(id(1, 7), Some(proof(7)));
    (second.manifest.of, second.manifest.at) = (history(6, "f0"), 310);
    copies.push(second);
    let b = backups(copies.clone(), rows.clone());
    assert_eq!(
        told(&plan(&b, 2).unwrap()),
        (10, vec![20, 35], 35, vec![10, 20, 35])
    );
    assert_eq!(told(&plan(&b, 5).unwrap()), (7, vec![], 7, vec![7]));
    let e = plan(&b, 4).unwrap_err();
    assert_eq!(e, Refusal::BetweenGroups(near(Some(2), Some(5))));
    assert_eq!(e.code(), "APP_BETWEEN_GROUPS");

    // Nothing tells the minute of the move, where both are named, from one a clock behind names.
    (rows[2].minute, rows[2].node, rows[2].at) = (2, 2, 130);
    for _either_first in 0..2 {
        let b = backups(copies.clone(), rows.clone());
        let e = further(
            "2.2.0000000000000000.pack",
            "2.1.0000000000000000.pack",
            near(Some(1), None),
        );
        assert_eq!(plan(&b, 2).unwrap_err(), e);
        rows.reverse();
    }
}

/// A state is proven by a proof at its end or after it, reached by the entries at hand, and only
/// from a copy that is proven itself.
#[test]
fn an_end_is_proven_only_at_or_after_it_and_from_a_proven_copy() {
    let refused = |b: &Backups, minute| {
        let e = plan(b, minute).unwrap_err();
        assert_eq!(e.code(), "NOT_PROVEN", "{e}");
        let accepted = unproven(b, minute).unwrap();
        assert!(!accepted.proven);
        accepted
    };
    // Before the end only.
    let mut rows = minutes();
    rows[1].proof = Some(proof(30));
    rows.truncate(2);
    let p = refused(&backups(good(), rows.clone()), 2);
    assert_eq!(
        told(&p),
        (10, vec![20, 35], 35, vec![10, 20, 30]),
        "still compared"
    );
    // After it, by the next minute's pack: the replay goes on to there.
    rows.push(says(4, Some((36, 40)), 40));
    let p = plan(&backups(good(), rows.clone()), 2).unwrap();
    assert_eq!(told(&p), (10, vec![20, 35, 40], 35, vec![10, 20, 30, 40]));
    // After it, but the entries up to there are not at hand.
    rows[2].piece = None;
    let _p = refused(&backups(good(), rows), 2);

    // The copy: not proven, proven at the next digest after it, and at one too far.
    let from = |proof| backups(vec![copy(id(1, 10), proof)], minutes());
    let _p = refused(&from(None), 1);
    assert_eq!(told(&plan(&from(Some(proof(16))), 1).unwrap()).3, [16, 20]);
    // Sixteen entries after it is the furthest, whatever minute is asked.
    let to = |at| plan(&from(Some(proof(at))), 2).map(|p| told(&p).3);
    assert_eq!(to(26).unwrap(), [20, 26, 35]);
    assert_eq!(to(27).unwrap_err().code(), "NOT_PROVEN");
    let wrong = Proof {
        at: DigestAt {
            index: 10,
            ..at(11)
        },
        ..proof(10)
    };
    let _p = refused(&from(Some(wrong)), 1);
    let mut minority = proof(10);
    minority.agreed = [1].into();
    let _p = refused(&from(Some(minority)), 1);
    let mut other = proof(10);
    other.digest_version += 1;
    let _p = refused(&from(Some(other)), 1);
    // An older proven copy is better than a newer one that is not.
    let mut copies = good();
    copies.push(copy(id(1, 20), None));
    assert_eq!(told(&plan(&backups(copies, minutes()), 2).unwrap()).0, 10);
}

#[test]
fn a_proof_counts_only_voters_in_each_set_and_no_more_than_was_committed() {
    let of = |edit: fn(&mut Proof)| {
        let mut rows = minutes();
        rows.truncate(1);
        let mut p = proof(20);
        edit(&mut p);
        rows[0].proof = Some(p);
        plan(&backups(good(), rows), 1).is_ok()
    };
    assert!(of(|_| {}));
    assert!(
        of(|p| (p.agreed, p.voters) = ([1].into(), vec![[1].into()])),
        "one voter"
    );
    assert!(!of(|p| p.agreed = [1, 4, 5].into()), "4 and 5 have no vote");
    assert!(
        !of(|p| p.voters = vec![[1, 2, 3, 4].into()]),
        "half is no majority"
    );
    assert!(!of(|p| p.voters.push([3, 4, 5].into())), "of one set only");
    assert!(of(|p| {
        p.voters.push([2, 4, 5].into());
        p.agreed = [1, 2, 4].into();
    }));
    assert!(!of(|p| p.digest_version += 1), "not comparable");
}

/// The entries up to the proof are at hand: only the row's own words speak against it.
#[test]
fn a_proof_past_what_its_row_calls_committed_is_none() {
    let mut rows = minutes();
    rows.truncate(2);
    (rows[0].proof, rows[1].proof) = (Some(proof(35)), None);
    let e = plan(&backups(good(), rows.clone()), 1).unwrap_err();
    assert_eq!(e.code(), "NOT_PROVEN", "{e}");
    (rows[0].proof, rows[1].proof) = (None, Some(proof(35)));
    assert!(plan(&backups(good(), rows), 1).unwrap().proven);
}

/// Between the copy and its proof a row that was wrong in both may have been written anew: the
/// writer's own digest at 12 is of that wrong state too.
#[test]
fn a_copy_proven_only_after_the_end_does_not_prove_it() {
    let newer = copy(id(1, 10), Some(proof(16)));
    let rows = vec![says(1, Some((6, 12)), 12), says(2, Some((13, 20)), 20)];
    let b = backups(vec![newer.clone()], rows.clone());
    assert_eq!(
        plan(&b, 1).unwrap_err(),
        Refusal::NotProven {
            why: Unproven::TooFew,
            near: near(None, Some(2)),
        }
    );
    assert!(!unproven(&b, 1).unwrap().proven);
    // From its proof on it is a proven one, and that proof is still looked for.
    assert_eq!(
        told(&plan(&b, 2).unwrap()),
        (10, vec![12, 20], 20, vec![12, 16, 20])
    );
    // An older copy that was proven in time is taken for the minute.
    let older = copy(id(1, 5), Some(proof(5)));
    let b = backups(vec![newer, older], rows);
    assert_eq!(told(&plan(&b, 1).unwrap()), (5, vec![12], 12, vec![5, 12]));
}

#[test]
fn a_minute_another_node_saw_go_on_says_so() {
    let later = |edit: fn(&mut Says)| {
        let mut rows = minutes();
        let mut other = says(2, None, 38);
        (other.node, other.complete, other.proof) = (2, false, None);
        edit(&mut other);
        rows.push(other);
        plan(&backups(good(), rows), 2)
    };
    let known = |p: Plan| (p.end.index, p.as_of, p.later);
    // From the start of that pack's minute on the state may lack something.
    assert_eq!(known(later(|_| {}).unwrap()), (35, 120, Some(38)));
    assert_eq!(
        known(later(|s| s.term = (2, 2)).unwrap()),
        (35, 120, Some(38))
    );
    // The app had moved to a newer group by then.
    let not_named = Refusal::NotNamed(near(Some(1), None));
    assert_eq!(
        later(|s| (s.of.group, s.committed) = (6, 1)).unwrap_err(),
        not_named
    );
    // It knew of nothing later.
    assert_eq!(known(later(|s| s.committed = 35).unwrap()), (35, 180, None));
    assert!(later(|s| s.committed = 30).is_ok());
    // It was behind in the group the app had left, which a file shows, or that one went on.
    let left = |ended| {
        let mut rows = minutes();
        let mut behind = says(2, None, 38);
        (behind.node, behind.complete, behind.of.group) = (2, false, 4);
        let mut end = says(0, None, ended);
        end.of.group = 4;
        rows.extend([behind, end]);
        plan(&backups(good(), rows), 2)
    };
    assert!(left(38).is_ok());
    // The full copy names the newer group first.
    let e = Refusal::FurtherBefore {
        file: "app/copy at 10".into(),
        than: "pieces/2.2.0000000000000000.pack".into(),
        near: near(None, Some(3)),
    };
    assert_eq!(left(37).unwrap_err(), e);
    let e = later(|s| s.of.group = 4).unwrap_err();
    assert_eq!(
        e.code(),
        "MINUTE_NOT_BACKED_UP",
        "no other file of it is there"
    );
}

/// A pack is named by the clock of its node, and that may run ahead.
#[test]
fn a_minute_does_not_end_before_an_earlier_one() {
    let mut rows = minutes();
    rows.truncate(2);
    let mut ahead = says(3, Some((11, 20)), 20);
    ahead.node = 2;
    rows.push(ahead);
    let b = backups(good(), rows.clone());
    let not_named = further(
        "2.1.0000000000000000.pack",
        "3.2.0000000000000000.pack",
        near(Some(1), None), // entry 20 came in the first minute, whatever the clock ahead says
    );
    assert_eq!(plan(&b, 3).unwrap_err(), not_named);
    assert_eq!(unproven(&b, 3).unwrap_err(), not_named);

    // Nor in a group the app had left by then, also where that is only named.
    rows[2] = says(3, None, 40);
    let mut left = says(2, None, 1);
    (left.node, left.complete, left.proof) = (2, false, None);
    left.of.group = 6;
    rows.push(left);
    let b = backups(good(), rows);
    let not_named = further(
        "2.2.0000000000000000.pack",
        "3.1.0000000000000000.pack",
        near(Some(1), None),
    );
    assert_eq!(plan(&b, 3).unwrap_err(), not_named);
}

/// Nor does it end after a later one: of a clock that runs behind, or of one that runs ahead.
#[test]
fn a_minute_does_not_end_after_a_later_one() {
    let mut rows = minutes();
    let mut behind = says(2, Some((36, 50)), 50);
    behind.node = 2;
    rows.push(behind);
    // The same node's next one ends later still: its own word does not hide the other's.
    let mut next = says(3, Some((51, 60)), 60);
    next.node = 2;
    rows.push(next);
    let b = backups(good(), rows.clone());
    let near_2 = near(Some(1), None);
    assert_eq!(
        plan(&b, 2).unwrap_err(),
        further(
            "2.2.0000000000000000.pack",
            "3.1.0000000000000000.pack",
            near_2
        )
    );
    assert_eq!(plan(&b, 3).unwrap_err().nearest(), Some(near_2));
    assert_eq!(plan(&b, 1).unwrap().end.index, 20);
    // Without its files every minute is as it was.
    rows.truncate(4);
    let b = backups(good(), rows);
    assert!((1..=4).all(|m| plan(&b, m).is_ok()));
}

/// The log an app has left may be ended a minute later, beside the one it runs in, and a node cut off
/// from the others names it long after.
#[test]
fn the_minutes_of_a_move_are_refused_and_those_after_it_are_not() {
    let mut rows = minutes();
    let _fourth = rows.remove(3);
    for minute in 3..=9 {
        let mut new = says(minute, None, 7);
        (new.node, new.of.group, new.at) = (2, 6, 190);
        rows.push(new);
    }
    let mut late = says(4, None, 35);
    let mut cut_off = says(8, None, 35);
    (cut_off.node, cut_off.complete) = (3, false);
    late.node = 3;
    rows.extend([late, cut_off]);
    let mut second = copy(id(1, 7), Some(proof(7)));
    (second.manifest.of.group, second.manifest.at) = (6, 190);
    let mut copies = good();
    copies.push(second);
    let b = backups(copies, rows.clone());
    assert_eq!(told(&plan(&b, 2).unwrap()).2, 35);
    let e = further(
        "3.2.0000000000000000.pack",
        "4.3.0000000000000000.pack",
        near(Some(2), Some(5)),
    );
    assert_eq!(plan(&b, 3).unwrap_err(), e);
    assert_eq!(plan(&b, 4).unwrap_err(), e);
    assert!((5..=9).all(|m| told(&plan(&b, m).unwrap()).2 == 7));

    // A file of the new one from before the move is named, though the app did move.
    rows.truncate(3);
    let mut early = says(1, None, 7);
    (early.node, early.of.group, early.complete) = (2, 6, false);
    let mut later = says(5, None, 8);
    (later.of.group, later.at) = (6, 310);
    rows.extend([early, later]);
    rows.insert(0, says(0, None, 10));
    let mut copies = good();
    let mut second = copy(id(1, 8), Some(proof(8)));
    (second.manifest.of.group, second.manifest.at) = (6, 310);
    copies.push(second);
    let e = further(
        "1.2.0000000000000000.pack",
        "2.1.0000000000000000.pack",
        near(Some(0), Some(5)),
    );
    assert_eq!(plan(&backups(copies, rows), 2).unwrap_err(), e);
}

/// The clock behind is that of the node that writes the new log: every minute after the move is
/// labelled as one before it.
#[test]
fn a_minute_is_not_of_a_newer_log_while_the_one_before_goes_on() {
    let mut rows = minutes();
    for (minute, piece, end) in [(2, None, 2), (3, Some((3, 4)), 4), (4, Some((5, 6)), 6)] {
        let mut behind = says(minute, piece, end);
        (behind.node, behind.of.group, behind.at) = (2, 6, minute * 60 + 10);
        rows.push(behind);
    }
    let mut right = says(5, None, 6);
    (right.of.group, right.at) = (6, 310);
    rows.push(right);
    let mut second = copy(id(1, 2), Some(proof(2)));
    (second.manifest.of.group, second.manifest.at) = (6, 130);
    let mut copies = good();
    copies.push(second);
    let refused = |b: Backups, by: &str| {
        for minute in 2..=4 {
            match plan(&b, minute).unwrap_err() {
                Refusal::FurtherBefore { file, than, near } => {
                    assert_eq!(
                        (&*file, &*than),
                        ("pieces/2.2.0000000000000000.pack", by),
                        "{minute}"
                    );
                    assert_eq!(
                        near,
                        Near {
                            before: Some(1),
                            after: Some(5)
                        }
                    );
                }
                e => panic!("{minute}: {e}"),
            }
        }
        assert_eq!(plan(&b, 1).unwrap().end.index, 20);
        assert_eq!(plan(&b, 5).unwrap().end.index, 6);
    };
    refused(
        backups(copies.clone(), rows.clone()),
        "pieces/4.1.0000000000000000.pack",
    );
    // The last of the old log only named, by a row or by a copy.
    rows[3].complete = false;
    refused(
        backups(copies.clone(), rows.clone()),
        "pieces/4.1.0000000000000000.pack",
    );
    // The node whose clock is behind named that entry before, of the old log.
    let mut early = says(1, None, 40);
    early.node = 2;
    let mut both = rows.clone();
    both.push(early);
    let b = backups(copies.clone(), both);
    for minute in 2..=4 {
        let e = plan(&b, minute).unwrap_err();
        assert!(matches!(e, Refusal::FurtherBefore { .. }), "{minute}: {e}");
    }
    let _lost = rows.remove(3);
    let mut last = copy(id(1, 40), None);
    last.manifest.at = 4 * 60;
    copies.push(last);
    refused(backups(copies, rows), "app/copy at 40");
}

/// The same where every row is complete and the old log ended only a minute after.
#[test]
fn a_clock_behind_across_a_move_gives_no_minute_the_log_after_it() {
    let mut rows = minutes();
    rows.truncate(2);
    rows.push(says(3, Some((36, 40)), 40));
    let mut early = says(1, Some((21, 40)), 40);
    early.node = 2;
    rows.push(early);
    let of_6 = [
        (2, 2, None, 2),
        (3, 2, Some((3, 4)), 4),
        (4, 1, None, 2),
        (5, 1, Some((3, 4)), 4),
    ];
    for (minute, node, piece, end) in of_6 {
        let mut new = says(minute, piece, end);
        (new.node, new.of.group, new.at) = (node, 6, minute * 60 + 10);
        rows.push(new);
    }
    let mut second = copy(id(1, 2), Some(proof(2)));
    (second.manifest.of.group, second.manifest.at) = (6, 130);
    let mut copies = good();
    copies.push(second);
    let b = backups(copies, rows);
    let refused = (1..=5).filter(|m| plan(&b, *m).is_err());
    // The fourth ends before the third, by the clock behind. By that clock entry 40 is of the first
    // minute, before entry 35 of the second.
    assert_eq!(refused.collect::<Vec<_>>(), [1, 2, 3, 4]);
}

/// A node new in it may know of no entry there yet.
#[test]
fn a_newer_group_named_without_an_entry_counts_later_too() {
    let mut rows: Vec<_> = minutes().into_iter().map(row).collect();
    let mut newer = says(3, None, 1);
    (newer.node, newer.complete, newer.proof) = (2, false, None);
    newer.of.group = 6;
    let mut newer = row(newer);
    newer.row.committed = None;
    rows.push(newer);
    let b = Backups::new(good(), rows, &[], DIGEST_VERSION);
    let near = near(Some(2), None);
    assert_eq!(plan(&b, 3).unwrap_err(), Refusal::NotNamed(near));
    let e = further(
        "3.2.0000000000000000.pack",
        "4.1.0000000000000000.pack",
        near,
    );
    assert_eq!(plan(&b, 4).unwrap_err(), e);
}

/// A full copy may be all there is of the newer group, or of the entries after an end.
#[test]
fn a_copy_shows_how_far_the_app_was_too() {
    let with = |group, index, minute: u64| {
        let mut other = copy(id(1, index), None);
        other.manifest.of.group = group;
        other.manifest.at = minute * 60 + 59;
        let mut copies = good();
        copies.push(other);
        backups(copies, minutes())
    };
    let refused = |b: &Backups, minute| match plan(b, minute) {
        Err(Refusal::FurtherBefore { file, .. }) => file.starts_with("app/copy at"),
        _ => false,
    };
    let b = with(6, 1, 3);
    assert!(plan(&b, 2).is_ok());
    assert!(refused(&b, 3) && refused(&b, 4));
    // The packs of a minute may have been written before a copy of the same one.
    let b = with(5, 38, 3);
    let known = |b: &Backups, minute| {
        let p = plan(b, minute).unwrap();
        (p.end.index, p.end_at, p.as_of, p.later)
    };
    // It is of the minute too, and the entries up to it are at hand.
    assert_eq!(known(&b, 3), (38, 239, 220, None));
    assert_eq!(known(&b, 4), (40, 250, 280, None));
    // They are not: the answer names it.
    let mut lost = minutes();
    let _fourth = lost.pop();
    let mut copies = good();
    let mut other = copy(id(1, 38), None);
    other.manifest.at = 239;
    copies.push(other.clone());
    assert_eq!(
        known(&backups(copies, lost.clone()), 3),
        (35, 130, 220, Some(38))
    );
    // Alone it is proven, and is the state.
    other.proof = Some(proof(38));
    let copies = [good(), vec![other]].concat();
    assert_eq!(known(&backups(copies, lost), 3), (38, 239, 220, None));
    // One that a later pack ends before is of a wrong clock.
    let b = with(5, 38, 2);
    assert_eq!(known(&b, 2), (35, 130, 179, Some(38)));
    assert!(refused(&b, 3) && plan(&b, 4).is_ok());
}

/// What the answer says beside the state: whether anything shows that it is not the newest.
#[test]
fn a_plan_says_what_is_at_hand_after_its_end() {
    let all = plan(&backups(good(), minutes()), 1).unwrap();
    assert_eq!((all.hole_after, all.end_at), (false, 70));
    assert_eq!((all.packs_of, all.voters), ([1].into(), [1, 2, 3].into()));
    assert_eq!(
        all.at_end,
        [("1.1.0000000000000000.pack".into(), at(20).digest)]
    );
    let mut rows = minutes();
    let _lost = rows.remove(1);
    let p = plan(&backups(good(), rows.clone()), 1).unwrap();
    assert!(p.hole_after, "36-40 is at hand, and 21-35 is not");
    rows.truncate(1);
    let p = plan(&backups(good(), rows.clone()), 1).unwrap();
    assert!(!p.hole_after);
    // Every piece after it is lost, and one idle row, or one copy, shows that there were some.
    let mut idle = says(3, None, 35);
    idle.complete = false;
    let with_idle = [rows.clone(), vec![idle]].concat();
    assert!(plan(&backups(good(), with_idle), 1).unwrap().hole_after);
    let mut copies = good();
    copies.push(copy(id(1, 35), None));
    assert!(plan(&backups(copies, rows), 1).unwrap().hole_after);
    // Ended by a copy, and by no piece.
    let mut idle = says(1, None, 10);
    idle.proof = None;
    let mut first = good();
    first[0].manifest.at = 66;
    let p = plan(&backups(first, vec![idle]), 1).unwrap();
    assert_eq!((p.end_at, p.at_end.len()), (66, 0));
}

#[test]
fn a_copy_is_taken_only_from_before_the_end_and_an_older_one_where_the_newest_gives_nothing() {
    // By index before the end of minute 1, and of a later term; and the other way round.
    for last in [id(2, 15), id(1, 21), id(0, 21)] {
        let mut copies = good();
        copies.push(copy(last, Some(proof(last.index))));
        let b = backups(copies, minutes());
        assert_eq!(told(&plan(&b, 1).unwrap()).0, 10, "{last}");
    }
    // The newest is of a digest version this release does not take.
    let mut copies = good();
    let mut newest = copy(id(1, 20), Some(proof(20)));
    newest.manifest.digest_version += 1;
    copies.push(newest.clone());
    assert_eq!(told(&plan(&backups(copies, minutes()), 1).unwrap()).0, 10);
    // With nothing proven, the newest that gives a state at all.
    let copies = vec![copy(id(1, 10), None), newest];
    let b = backups(copies, minutes());
    assert_eq!(told(&unproven(&b, 1).unwrap()).0, 10);
    assert_eq!(plan(&b, 1).unwrap_err().code(), "NOT_PROVEN");
}

/// The pack's pieces go, and not what its row says: the minute still ends there, proven.
#[test]
fn a_pack_set_aside_still_names_the_end() {
    let mut rows = minutes();
    let mut second = says(2, Some((21, 38)), 38);
    second.node = 2;
    rows.push(second);
    let _idle = rows.remove(2); // it ends at 35
    let mut b = backups(good(), rows);
    let of = |b: &Backups| told(&plan(b, 2).unwrap());
    assert_eq!(of(&b), (10, vec![20, 38], 38, vec![10, 20, 35, 38]));
    b.set_aside("2.2.0000000000000000.pack");
    // By the pieces of the other node, whose next one holds the end.
    let expected = (10, vec![20, 35, 40], 38, vec![10, 20, 35, 38]);
    assert_eq!(of(&b), expected);
    assert!(plan(&b, 2).unwrap().at_end.is_empty());
    b.drop_copy("none", &["2.2.0000000000000000.pack".into()]);
    assert_eq!(of(&b), (10, vec![20, 38], 38, vec![10, 20, 35, 38]));
}

/// Ten days of minutes, and no copy proven: a refusal tries every one of them.
#[test]
fn a_refusal_over_ten_days_of_packs_takes_about_a_second() {
    const MINUTES: u64 = 10 * 24 * 60;
    let piece = row(says(1, Some((1, 2)), 2));
    let minute = |m: u64| {
        let mut r = piece.clone();
        (r.minute, r.row.proof) = (m, Some(proof(2 * m)));
        (r.row.at, r.row.confirmed_at) = (Some(m * 60 + 10), Some(m * 60 + 40));
        r.row.committed = Some(id(1, 2 * m));
        let p = &mut r.row.pieces[0];
        p.end.at = m * 60 + 10;
        (p.before, p.first, p.last) = (Some(id(1, 2 * m - 2)), id(1, 2 * m - 1), id(1, 2 * m));
        r
    };
    let rows: Vec<_> = (1..=MINUTES).map(minute).collect();
    let day = |d: u64| {
        let mut c = copy(id(1, d * 2 * 24 * 60), None);
        c.manifest.at = d * 24 * 60 * 60 + 10;
        c
    };
    let copies: Vec<_> = (0..10).map(day).collect();
    let b = Backups::new(copies, rows.clone(), &[], DIGEST_VERSION);
    let began = std::time::Instant::now();
    let e = plan(&b, MINUTES / 2).unwrap_err();
    assert_eq!(
        e,
        Refusal::NotProven {
            why: Unproven::TooFew,
            near: near(None, None),
        }
    );
    let took = began.elapsed();
    assert!(took.as_secs() < 5, "{took:?}");
    println!("ten days: {took:?}");
    // The whole way is still had, and found.
    let b = Backups::new(
        vec![copy(id(1, 0), Some(proof(0)))],
        rows,
        &[],
        DIGEST_VERSION,
    );
    let all = plan(&b, MINUTES).unwrap();
    assert_eq!(all.steps.len(), usize::try_from(MINUTES).unwrap());
}

#[test]
fn the_nearest_minute_is_looked_for_so_far_and_until_the_node_stops() {
    let far = u64::try_from(NEAR_TRIED).unwrap();
    let mut rows = vec![row(says(1, None, 10))]; // the copy alone gives it
    let mut open = row(says(3, None, 20));
    open.row.complete = false;
    rows.extend((3..=far + 2).map(|minute| RowAt {
        minute,
        ..open.clone()
    }));
    let b = Backups::new(good(), rows, &[], DIGEST_VERSION);
    let of = |minute| plan(&b, minute).unwrap_err();
    assert_eq!(of(far + 2), Refusal::NotNamed(near(Some(1), None)));
    assert_eq!(of(far + 3), Refusal::NotNamed(near(None, None)));
    assert_eq!(of(u64::MAX), Refusal::NotNamed(near(None, None)));

    let stopping = CancellationToken::new();
    stopping.cancel();
    let want = Want {
        minute: 4,
        ..Want::default()
    };
    let stopped = b.plan(&want, &stopping).unwrap_err();
    assert_eq!(stopped, Refusal::NotNamed(near(None, None)));
}

#[test]
fn a_complete_row_without_an_end_is_refused() {
    let mut r = row(says(1, None, 20));
    r.row.committed = None;
    let b = Backups::new(good(), vec![r], &[], DIGEST_VERSION);
    let e = plan(&b, 1).unwrap_err().to_string();
    assert!(e.contains("a complete log without an end"), "{e}");
}

#[test]
fn backups_that_contradict_each_other_are_refused() {
    let refused = |b: &Backups, minute, why: &str| {
        let e = plan(b, minute).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        assert!(e.to_string().contains(why), "{e}");
    };
    // Complete, and its piece ends sooner.
    let mut rows = minutes();
    rows[1].committed = 36;
    refused(&backups(good(), rows), 2, "whose piece ends elsewhere");
    // Two ends that no one log has.
    let mut rows = minutes();
    let mut other = says(3, None, 30);
    (other.node, other.term) = (2, (2, 2));
    rows.push(other);
    refused(&backups(good(), rows), 3, "two ends of one log");
    // The end named is another entry than the last one at hand.
    let mut rows = minutes();
    rows.truncate(3); // the fourth ends in the first term
    rows[2].term = (2, 2);
    refused(
        &backups(good(), rows),
        3,
        "two different entries at the end",
    );
    // Two proofs of one entry.
    let mut rows = minutes();
    let mut wrong = proof(35);
    wrong.at.digest = at(1).digest;
    rows[2].proof = Some(wrong);
    refused(&backups(good(), rows), 2, "two proofs of one entry");
}

#[test]
fn a_digest_of_another_version_is_named_so() {
    let mut rows = minutes();
    rows[1].digest_version += 1;
    let e = plan(&backups(good(), rows), 2).unwrap_err();
    let version = DIGEST_VERSION + 1;
    let near_it = near(Some(1), None);
    assert_eq!(
        e,
        Refusal::OtherDigestVersion {
            version,
            near: near_it
        }
    );
    let mut other = copy(id(1, 10), Some(proof(10)));
    other.manifest.digest_version = 9;
    let e = plan(&backups(vec![other], minutes()), 1).unwrap_err();
    let none = Refusal::OtherDigestVersion {
        version: 9,
        near: near(None, None),
    };
    assert_eq!((&e, e.code()), (&none, "OTHER_DIGEST_VERSION"));
}

/// Node 1's pack of 1 to 10 and 11 to 20 is wrong from entry 15 on.
#[test]
fn copies_are_as_wrong_as_the_pack_of_their_node_or_state_unless_proven() {
    let first = row(says(1, Some((1, 10)), 20));
    let second = row(says(1, Some((11, 20)), 20));
    let of = |node, name: &str, mut c: CopyAt| {
        (c.name, c.manifest.node) = (name.into(), node);
        c
    };
    let (none, proven) = (|i| copy(id(1, i), None), |i| copy(id(1, i), Some(proof(i))));
    let mut other_state = none(20);
    other_state.manifest.digest = at(7).digest;
    let mut other_log = none(18);
    other_log.manifest.of = history(6, "f0");
    let mut proven_there = proven(17);
    proven_there.manifest.of = history(6, "f0");
    let copies = vec![
        of(1, "own, before the last good one", none(5)),
        of(1, "own, good", proven(8)),
        of(1, "own, since", none(9)),
        of(1, "own, inside the piece", none(18)),
        of(1, "own, after the pack", none(25)),
        of(1, "own, good again", proven(30)),
        of(1, "own, after that", none(33)),
        of(1, "own, of another log", other_log),
        of(1, "own, proven in another log", proven_there),
        of(2, "says what the pack said while it was right", none(10)),
        of(2, "says what it says", none(20)),
        of(
            2,
            "so too, and later proven",
            copy(id(1, 20), Some(proof(24))),
        ),
        of(
            2,
            "so too, and proven up to the end",
            copy(id(1, 20), Some(proof(23))),
        ),
        of(2, "so too, and proven", proven(20)),
        of(2, "of another state", other_state),
        of(2, "of another entry", copy(id(2, 20), None)),
        of(2, "after the pack", none(25)),
    ];
    let backups = Backups::new(copies, vec![first, second], &[], DIGEST_VERSION);
    let wrong = [
        "own, since",
        "own, inside the piece",
        "own, after the pack",
        "says what it says",
        "so too, and later proven",
    ];
    assert_eq!(
        backups.as_wrong_as("1.1.0000000000000000.pack", 15, 23),
        wrong
    );
    assert!(backups
        .as_wrong_as("2.1.0000000000000000.pack", 15, 23)
        .is_empty());
}

/// [`minutes`] and the copy at 10, where the row of minute `n` + 1 has the `n`th doubt, and the last
/// proof, of entry 40, names the decision `decided_at`.
fn doubted(doubts: [Option<Doubt>; 4], decided_at: Option<u64>) -> Vec<Says> {
    let mut rows = minutes();
    for (r, doubt) in rows.iter_mut().zip(doubts) {
        r.doubt = doubt;
        if doubt.is_some_and(|d| d.open) {
            r.proving = Proving::Differ;
        }
    }
    rows[3].proof = Some(Proof {
        decided_at,
        ..proof(40)
    });
    rows
}

fn doubt(from: u64, decided_at: Option<u64>, open: bool) -> Option<Doubt> {
    Some(Doubt {
        from,
        decided_at,
        open,
    })
}

/// How far the proofs go that count for `minute`; `None`: it is not proven.
fn proven_up_to(b: &Backups, minute: u64) -> Option<u64> {
    match plan(b, minute) {
        Ok(p) => Some(p.checks.last().unwrap().index),
        Err(Refusal::NotProven {
            why: Unproven::ReplicasDiffer,
            ..
        }) => None,
        Err(e) => panic!("{e}"),
    }
}

/// A difference may be known only after a proof was given, for an entry up to it.
#[test]
fn a_later_doubt_takes_a_proof_away() {
    let of = |last: Option<Doubt>| backups(good(), doubted([None, None, None, last], None));
    assert_eq!(proven_up_to(&of(None), 1), Some(20));
    let b = of(doubt(20, None, true));
    assert_eq!([1, 2, 4].map(|m| proven_up_to(&b, m)), [None; 3]);
    // What was proven before the difference stays proven.
    let b = of(doubt(21, None, true));
    let all = [1, 2, 4].map(|m| proven_up_to(&b, m));
    assert_eq!(all, [Some(20), None, None]);
    // The proof beside a copy too.
    let copies = vec![copy(id(1, 35), Some(proof(35)))];
    for (from, proven) in [(35, None), (36, Some(35))] {
        let rows = doubted([None, None, None, doubt(from, None, true)], None);
        assert_eq!(proven_up_to(&backups(copies.clone(), rows), 2), proven);
    }
    // A doubt of the app's other log says nothing of this one.
    let mut rows = minutes();
    rows.push(Says {
        of: history(4, "f0"),
        node: 2,
        proving: Proving::Differ,
        doubt: doubt(0, None, true),
        ..says(0, None, 9)
    });
    assert_eq!(proven_up_to(&backups(good(), rows), 1), Some(20));
}

#[test]
fn a_proof_counts_again_once_it_names_the_decision() {
    for (decided_at, proven) in [(None, None), (Some(6), None), (Some(7), Some(40))] {
        let decided = doubt(11, Some(7), false);
        let b = backups(good(), doubted([None, None, None, decided], decided_at));
        assert_eq!(proven_up_to(&b, 1), proven, "{decided_at:?}");
        assert_eq!(proven_up_to(&b, 4), proven, "{decided_at:?}");
    }
}

/// By the decisions they name: neither the minute of a row nor its place says which is later.
#[test]
fn the_latest_doubt_counts_and_no_other() {
    let (open, closed) = (doubt(11, Some(5), true), doubt(11, Some(7), false));
    let open_again = doubt(11, Some(7), true);
    let of_less = doubt(30, Some(7), false);
    for (one, other, proven) in [
        (open, closed, Some(40)),
        (doubt(11, None, true), closed, Some(40)),
        (closed, open_again, None),
        (closed, of_less, Some(40)),
        (doubt(11, Some(5), false), doubt(30, Some(8), false), None),
    ] {
        for (first, last) in [(one, other), (other, one)] {
            let b = backups(good(), doubted([first, None, None, last], Some(7)));
            assert_eq!(proven_up_to(&b, 1), proven, "{first:?} {last:?}");
        }
    }
}

/// What the cluster itself knows counts as a row's word does.
#[test]
fn a_doubt_known_beside_the_backups_counts() {
    let rows: Vec<_> = minutes().into_iter().map(row).collect();
    for (group, founding, proven) in [
        (5, "f0", None),
        (6, "f0", Some(20)),
        (4, "f1", Some(20)),
        // The app's state came from there, whatever the index was.
        (4, "f0", None),
    ] {
        let known = [(history(group, founding), doubt(41, None, true))];
        let own = [(history(group, founding), doubt(11, None, true))];
        let known = if group == 5 { own } else { known };
        let b = Backups::new(good(), rows.clone(), &known, DIGEST_VERSION);
        assert_eq!(proven_up_to(&b, 1), proven, "group {group} of {founding}");
    }
    for (decided_at, proven) in [(None, None), (Some(7), Some(40))] {
        let rows = doubted([None; 4], decided_at).into_iter().map(row);
        let known = [(history(4, "f0"), doubt(41, Some(7), false))];
        let after = Proof {
            decided_at,
            ..proof(10)
        };
        let copies = vec![copy(id(1, 10), Some(after))];
        let b = Backups::new(copies, rows.collect(), &known, DIGEST_VERSION);
        assert_eq!(proven_up_to(&b, 4), proven, "{decided_at:?}");
    }
}

/// The end of a minute goes by when its last entry was applied, not by the minute in a name.
#[test]
fn an_entry_after_the_minute_is_never_in_its_state() {
    // The pack of the first minute was written late, and holds an entry of second 125.
    let rows = [says(0, None, 10), says(1, Some((11, 20)), 20)];
    let of = |at: u64, confirmed: u64| {
        let mut rows: Vec<_> = rows.iter().cloned().map(row).collect();
        let r = &mut rows[1].row;
        (r.at, r.confirmed_at, r.pieces[0].end.at) = (Some(at), Some(confirmed), at);
        let b = Backups::new(good(), rows, &[], DIGEST_VERSION);
        plan(&b, 1).map(|p| (p.end.index, p.end_at, p.as_of))
    };
    // The state before it is given instead, as of when that was confirmed.
    assert_eq!(of(125, 126), Ok((10, 10, 40)));
    // The last second of the minute is of it, and the first of the next is not.
    assert_eq!(of(119, 119), Ok((20, 119, 119)));
    assert_eq!(of(119, 121), Ok((20, 119, 120)));
    assert_eq!(of(120, 121), Ok((10, 10, 40)));
    // An entry may come between the time taken and the end learnt.
    assert_eq!(of(80, 79), Ok((20, 80, 79)));
}

/// The end before such a one is given as far as it is confirmed: to two minutes before, no sooner.
#[test]
fn a_state_says_up_to_when_it_is_whole() {
    let of = |confirmed: u64| {
        let mut rows = vec![
            row(says(1, Some((11, 20)), 20)),
            row(says(2, Some((21, 35)), 35)),
        ];
        rows[0].row.confirmed_at = Some(confirmed);
        let r = &mut rows[1].row;
        (r.at, r.pieces[0].end.at) = (Some(185), 185);
        r.confirmed_at = Some(186);
        plan(&Backups::new(good(), rows, &[], DIGEST_VERSION), 2).map(|p| (p.end.index, p.as_of))
    };
    assert_eq!(of(100), Ok((20, 100)));
    assert_eq!(of(60), Ok((20, 60)));
    assert!(matches!(of(59), Err(Refusal::NotNamed(_))));
}

/// Of two times for one entry the later counts, as far as two clocks may differ. One later than that
/// is of a replica that was down.
#[test]
fn an_entry_two_nodes_time_otherwise_is_of_the_later_minute() {
    for (at, minute) in [(185, 3), (190, 3), (191, 2)] {
        let mut rows = minutes();
        let mut other = says(3, None, 35);
        (other.node, other.at) = (2, at);
        rows.push(other);
        let b = backups(good(), rows);
        let p = plan(&b, 2).unwrap();
        // The other file still says that entry 35 came by then.
        let of_2 = [(20, 100, Some(35)), (35, 180, None)][usize::from(minute == 2)];
        assert_eq!((p.end.index, p.as_of, p.later), of_2, "{at}");
        assert_eq!(plan(&b, 3).unwrap().end.index, 35);
    }
}

/// Entry 35 came at 130, and nothing after it until a node that started again, or was down when it
/// came, wrote the pack of minute 10.
#[test]
fn a_time_long_after_the_first_changes_no_minute() {
    for guessed in [true, false] {
        let mut rows = minutes();
        rows.truncate(2);
        rows.extend((3..10).map(|minute| Says {
            at: 130,
            ..says(minute, None, 35)
        }));
        rows.push(Says {
            node: 2,
            at: 605,
            guessed,
            ..says(10, None, 35)
        });
        let b = backups(good(), rows);
        for minute in 2..=10 {
            let p = plan(&b, minute).unwrap();
            let end = end_of_minute(minute).min(640);
            assert_eq!((p.end.index, p.end_at, p.as_of), (35, 130, end));
            assert!(p.proven && p.later.is_none());
        }
    }
}

/// A guess gives way to a time that is known, however near; without any, the earliest guess counts.
#[test]
fn a_guess_counts_only_where_no_file_knows_the_time() {
    let end_at = |times: &[(u64, bool)]| {
        let mut rows = minutes();
        rows.truncate(2);
        (rows[1].at, rows[1].guessed) = times[0];
        for (node, (at, guessed)) in (2..).zip(&times[1..]) {
            rows.push(Says {
                node,
                at: *at,
                guessed: *guessed,
                ..says(5, None, 35)
            });
        }
        let p = plan(&backups(good(), rows), 5).unwrap();
        assert_eq!(p.end.index, 35);
        p.end_at
    };
    assert_eq!(end_at(&[(130, false), (150, true)]), 130);
    assert_eq!(end_at(&[(170, true), (175, false), (130, true)]), 175);
    assert_eq!(end_at(&[(170, true), (320, true)]), 170);
    // The one that knows was down.
    assert_eq!(end_at(&[(170, true), (320, false)]), 170);
    // So for a full copy of that state.
    let mut late = copy(id(1, 35), Some(proof(35)));
    (late.manifest.at, late.manifest.guessed) = (605, true);
    late.manifest.confirmed_at = Some(604);
    let mut rows = minutes();
    rows.truncate(2);
    let b = backups([good(), vec![late]].concat(), rows);
    assert_eq!(plan(&b, 2).unwrap().end.index, 35);
    // Also where the copy's time is near the one that is known.
    for (guessed, end_at) in [(true, 130), (false, 150)] {
        let mut near = copy(id(1, 35), Some(proof(35)));
        (near.manifest.at, near.manifest.guessed) = (150, guessed);
        let mut rows = minutes();
        rows.truncate(2);
        let b = backups([good(), vec![near]].concat(), rows);
        assert_eq!(plan(&b, 2).unwrap().end_at, end_at, "guessed: {guessed}");
    }
}

/// Minutes 2 and 4 to 9 have no row: in 2 the log went on, from 4 to 9 it did not.
#[test]
fn a_minute_without_a_row_is_whole_only_between_two_that_name_one_end() {
    let rows = vec![
        says(1, Some((11, 20)), 20),
        says(3, Some((21, 35)), 35),
        says(10, None, 35),
    ];
    let mut rows = rows;
    rows[2].at = 190;
    let b = backups(good(), rows.clone());
    let known = |b: &Backups, minute: u64| {
        let p = plan(b, minute)?;
        Ok((p.end.index, p.as_of == (minute + 1) * 60))
    };
    for minute in 3..10 {
        assert_eq!(known(&b, minute), Ok((35, true)), "{minute}");
    }
    assert_eq!(known(&b, 2), Ok((20, false)));
    let not_named = |before, after| Err(Refusal::NotNamed(near(before, after)));
    assert_eq!(known(&b, 0), not_named(None, Some(1)));
    assert_eq!(known(&b, 13), not_named(Some(10), None));

    let of = |edit: fn(&mut [Says])| {
        let mut rows = rows.clone();
        edit(&mut rows);
        known(&backups(good(), rows), 7)
    };
    // A pack with 36 to 38 was lost, or only that the log did not end there is known.
    let lost = |r: &mut [Says]| (r[2].committed, r[2].proof, r[2].at) = (38, None, 610);
    assert_eq!(of(lost), not_named(Some(3), None));
    assert_eq!(of(|r| r[2].complete = false), not_named(Some(3), None));
    assert!(of(|r| r[2].of.group = 6).is_err());
}

/// Whether the replicas are known to differ, in the refusal and beside a state taken all the same.
#[test]
fn a_state_not_proven_says_whether_the_replicas_differ() {
    let of = |proving| {
        let mut rows = minutes();
        rows.truncate(2);
        (rows[1].proof, rows[1].proving) = (None, proving);
        backups(good(), rows)
    };
    for (proving, says) in [
        (Proving::NotYet, Unproven::TooFew),
        (Proving::Differ, Unproven::ReplicasDiffer),
    ] {
        let b = of(proving);
        let e = plan(&b, 2).unwrap_err();
        assert!(
            matches!(e, Refusal::NotProven { why, .. } if why == says),
            "{e}"
        );
        assert!(e.to_string().starts_with(&says.to_string()), "{e}");
        assert_eq!(unproven(&b, 2).unwrap().not_proven, Some(says));
        assert_eq!(plan(&b, 1).unwrap().not_proven, None);
    }
    // One that was settled before the end is no word on it.
    let mut rows = minutes();
    (rows[0].proof, rows[0].proving) = (None, Proving::Differ);
    rows[1].proof = Some(proof(30));
    rows.truncate(2);
    let p = unproven(&backups(good(), rows), 2).unwrap();
    assert_eq!(p.not_proven, Some(Unproven::TooFew));
    // They differ from entry 36 on, which is after the minute.
    let mut rows = minutes();
    (rows[1].proof, rows[1].proving) = (None, Proving::NotYet);
    for (from, says) in [(36, Unproven::TooFew), (35, Unproven::ReplicasDiffer)] {
        let mut rows = rows.clone();
        for r in &mut rows[2..] {
            (r.proof, r.proving) = (None, Proving::Differ);
            r.doubt = doubt(from, None, true);
        }
        rows[3].committed = 40;
        let b = backups(good(), rows);
        assert_eq!(unproven(&b, 2).unwrap().not_proven, Some(says), "{from}");
    }
    // The same where the last pack was written before the difference was known, which takes its
    // proof away.
    let mut rows: Vec<_> = minutes().into_iter().map(row).collect();
    for r in &mut rows[1..3] {
        (r.row.proof, r.row.proving) = (None, Proving::NotYet);
    }
    for (from, says) in [(36, Unproven::TooFew), (35, Unproven::ReplicasDiffer)] {
        let known = [(history(5, "f0"), doubt(from, None, true))];
        let b = Backups::new(good(), rows.clone(), &known, DIGEST_VERSION);
        assert_eq!(unproven(&b, 2).unwrap().not_proven, Some(says), "{from}");
    }
}

/// A copy says where the log ended, and is proven: without a pack that names the log, a difference
/// that was known later would not show.
#[test]
fn without_a_word_on_differences_nothing_is_proven() {
    let mut one = copy(id(1, 20), Some(proof(20)));
    (one.manifest.at, one.manifest.confirmed_at) = (70, Some(115));
    let mut later = says(9, None, 20);
    later.at = 70;
    let of = |rows| Backups::new(vec![one.clone()], rows, &[], DIGEST_VERSION);
    let e = plan(&of(Vec::new()), 1).unwrap_err();
    assert!(
        matches!(
            e,
            Refusal::NotProven {
                why: Unproven::NoPack,
                ..
            }
        ),
        "{e}"
    );
    assert!(plan(&of(vec![row(later)]), 1).unwrap().proven);
}
