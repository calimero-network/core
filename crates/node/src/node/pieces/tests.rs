use calimero_log::testing::entry;
use calimero_log::DIGEST_VERSION;

use super::*;

const KEY: [u8; 32] = [3; 32];

fn history(app: &str, group: u64, founding: &str) -> History {
    History {
        app: app.into(),
        group,
        founding: founding.into(),
    }
}

fn place(dir: &Path, node: NodeId) -> Place<'_> {
    Place {
        root: dir,
        until: None,
        dir: dir.to_owned(),
        key: &KEY,
        node,
        minute: 9,
    }
}

fn id(index: u64) -> LogId {
    entry(1, index, None).log_id
}

fn digest(index: u64) -> StateDigest {
    StateDigest::of_row(b"at", &index.to_be_bytes())
}

/// An app's history, its piece from one entry to another, where its log ended, and whether it is all
/// there.
type Said = (History, Option<(u64, u64)>, u64, bool);

/// A pack in `dir` that says so of each app.
fn pack(dir: &Path, name: &str, rows: &[Said]) {
    let (minute, node) = pack::parse_name(name).unwrap();
    let own = crate::RELEASE_VERSION;
    let mut w = PackWriter::new(Vec::new(), &KEY, name, minute, node, own).unwrap();
    for (of, piece, committed, complete) in rows {
        let piece = piece.map(|(first, last)| PieceOf {
            before: first.checked_sub(1).map(id),
            last: id(last),
            entries: Box::new((first..=last).map(|i| Ok(entry(1, i, None)))),
            added: &[],
            removed: &[],
            whole_parts: false,
            digests: &[],
            end: End {
                digest_before: None,
                digest: digest(last),
                digest_version: DIGEST_VERSION,
                state_bytes: 1,
                state_rows: 1,
                at: 1,
                guessed: true,
            },
        });
        let row = RowOf {
            of: of.clone(),
            committed: Some(id(*committed)),
            complete: *complete,
            at: Some(1),
            guessed: true,
            confirmed_at: complete.then_some(1),
            proof: None,
            proving: Proving::NotYet,
            piece,
            doubt: None,
        };
        w.app(row).unwrap();
    }
    std::fs::write(dir.join(name), w.finish().unwrap()).unwrap();
}

#[test]
fn the_time_of_an_entry_is_that_of_the_pack_or_copy_that_ends_at_it() {
    let mut chain = since(1, 1);
    let known = |at| Applied { at, guessed: false };
    chain.applied_at = Some(known(1_000));
    assert_eq!(chain.when_applied(id(20)), Some(known(1_000)));
    assert_eq!(chain.when_applied(id(10)), Some(known(900)), "the copy's");
    assert_eq!(chain.when_applied(id(21)), None);

    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (history("a", 5, "f0"), history("b", 6, "f0"));
    let rows = [
        (a.clone(), Some((1, 4)), 4, true),
        (b.clone(), None, 7, true),
    ];
    pack(dir.path(), "9.1.00000000000000aa.pack", &rows);
    let chains = read_chains(&place(dir.path(), 1)).unwrap().0;
    // [`pack`] says of every time that it is guessed: after a start it still is.
    let guess = Some(Applied {
        at: 1,
        guessed: true,
    });
    assert_eq!(chains[&a].when_applied(id(4)), guess);
    assert_eq!(chains[&b].when_applied(id(7)), guess, "without a piece");
}

#[test]
fn the_time_of_an_entry_is_a_guess_once_another_came_after_it() {
    let ago = Duration::from_secs(30);
    let of = |newest| {
        let of = Applied::of(id(4), newest, 100);
        (of.at, of.guessed)
    };
    assert_eq!(of(Some((id(4), ago))), (70, false));
    assert_eq!(of(Some((id(5), ago))), (100, true));
    assert_eq!(of(None), (100, true), "since a start");
}

/// The app wrote its last entry long before the copy: the copy is as old as its writing.
#[test]
fn a_copy_is_as_old_as_its_writing_and_not_as_its_last_entry() {
    let dir = tempfile::tempdir().unwrap();
    let of = history("app", 5, "f0");
    let name = copy::write_one(dir.path(), &KEY, of.clone(), id(10), (b"k", b"v"));
    for (confirmed_at, written) in [(Some(900), 900), (Some(90), 100), (None, 100)] {
        copy::reseal(dir.path(), &KEY, &name, |m| {
            (m.at, m.guessed, m.confirmed_at) = (100, true, confirmed_at);
        });
        let own = own_copy(&place(dir.path(), 1), &of).unwrap();
        let guess = Applied {
            at: 100,
            guessed: true,
        };
        assert_eq!((own.applied_at, own.at), (guess, written));
    }
}

#[test]
fn a_mark_is_the_last_entry_the_nodes_own_packs_hold() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let (a, b) = (history("a", 5, "f0"), history("b", 6, "f0"));
    let (moved, refounded) = (history("a", 7, "f0"), history("a", 5, "f1"));
    // By name, minute 10 comes before minute 9.
    pack(
        at,
        "9.1.00000000000000aa.pack",
        &[(a.clone(), Some((1, 4)), 4, true)],
    );
    pack(
        at,
        "10.1.00000000000000aa.pack",
        &[
            (a.clone(), Some((5, 9)), 9, true),
            (b.clone(), Some((0, 3)), 3, true),
            (refounded.clone(), Some((1, 50)), 50, true),
        ],
    );
    // An entry no pack of this node holds is known to be committed.
    pack(
        at,
        "11.1.00000000000000aa.pack",
        &[(a.clone(), None, 12, false), (b.clone(), None, 3, true)],
    );
    pack(
        at,
        "12.2.00000000000000aa.pack",
        &[(a.clone(), Some((1, 40)), 40, true)],
    );
    let chains = read_chains(&place(at, 1)).unwrap().0;
    let of = |h: &History| chains.get(h).map(|c| (c.mark, c.digest, c.told));
    let known = |i| (Some(id(i)), Some(digest(i)));
    let ((mark, d), told) = (known(9), Some((id(12), false)));
    assert_eq!(of(&a), Some((mark, d, told)));
    let (mark, d) = known(3);
    assert_eq!(of(&b), Some((mark, d, Some((id(3), true)))));
    assert_eq!(of(&refounded).unwrap().0, Some(id(50)));
    assert_eq!(of(&moved), None);
    assert!(read_chains(&place(&at.join("none"), 1))
        .unwrap()
        .0
        .is_empty());
}

#[test]
fn a_pack_that_does_not_read_back_moves_no_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (at, a) = (dir.path(), history("a", 5, "f0"));
    pack(
        at,
        "9.1.00000000000000aa.pack",
        &[(a.clone(), Some((1, 4)), 4, true)],
    );
    pack(
        at,
        "10.1.00000000000000aa.pack",
        &[(a.clone(), Some((5, 9)), 9, true)],
    );
    let file = at.join("10.1.00000000000000aa.pack");
    // In the first piece: the table, by which alone it opens, is whole.
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[60] ^= 1;
    std::fs::write(&file, bytes).unwrap();
    assert!(open(&place(at, 1), "10.1.00000000000000aa.pack").is_ok());
    let chains = read_chains(&place(at, 1)).unwrap().0;
    assert_eq!(chains[&a].mark, Some(id(4)));
    assert!(file.exists(), "another release may read it");
}

#[test]
fn what_the_node_left_unfinished_goes() {
    let dir = tempfile::tempdir().unwrap();
    let left = |name: &str| dir.path().join(name);
    for name in [
        ".9.1.00000000000000aa.pack.tmp",
        ".9.2.00000000000000aa.pack.tmp",
        ".x.tmp",
    ] {
        std::fs::write(left(name), b"half").unwrap();
    }
    assert!(read_chains(&place(dir.path(), 1)).unwrap().0.is_empty());
    assert!(!left(".9.1.00000000000000aa.pack.tmp").exists());
    assert!(left(".9.2.00000000000000aa.pack.tmp").exists() && left(".x.tmp").exists());
}

#[test]
fn a_pack_never_takes_the_place_of_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let (tmp, there) = (dir.path().join(".p.tmp"), dir.path().join("p"));
    std::fs::write(&tmp, b"new").unwrap();
    std::fs::write(&there, b"old").unwrap();
    assert!(publish(dir.path(), &tmp, "p").is_err());
    assert_eq!(std::fs::read(&there).unwrap(), b"old");
    std::fs::remove_file(&there).unwrap();
    publish(dir.path(), &tmp, "p").unwrap();
    assert_eq!(std::fs::read(&there).unwrap(), b"new");
}

const MIB: u64 = 1 << 20;

/// A chain with a copy at 10, and pieces of `bytes` and `work` since, the first at 1,000.
fn since(bytes: u64, work: u64) -> Chain {
    Chain {
        mark: Some(id(20)),
        copy: Some(Copied {
            name: "a.copy".to_owned(),
            file_bytes: 1,
            proof: Some(proof_of(10, digest(10))),
            as_kept: true,
            last: id(10),
            applied_at: Applied {
                at: 900,
                guessed: false,
            },
            at: 900,
            digest_version: DIGEST_VERSION,
            bytes: 1,
            rows: 1,
        }),
        since: vec![Since {
            at: 1_000,
            last: 20,
            bytes,
            work,
        }],
        ..Chain::default()
    }
}

#[test]
fn a_full_copy_is_due_by_time_size_and_work() {
    let week = 7 * DAY;
    let small = since(1, 1);
    assert!(!small.copy_due(1, 1_000 + week - 1));
    assert!(small.copy_due(1, 1_000 + week));
    // Nothing written since: never.
    let mut idle = small.clone();
    (idle.since, idle.gap) = (Vec::new(), Some(id(20)));
    assert!(!idle.copy_due(1, u64::MAX));

    let due = |bytes, work, state| since(bytes, work).copy_due(state, 1_000);
    // Ten times the state, from 256 MiB up to 10 GiB.
    assert!(!due(256 * MIB, 1, 1) && due(256 * MIB + 1, 1, 1));
    assert!(!due(1_000 * MIB, 1, 100 * MIB) && due(1_000 * MIB + 1, 1, 100 * MIB));
    assert!(!due(10_240 * MIB, 1, 20_000 * MIB) && due(10_240 * MIB + 1, 1, 20_000 * MIB));
    let units = |millions: u64| millions * 1_000_000 * ENTRY_WORK;
    assert!(due(0, units(10), 5) && !due(0, units(10) - 1, 5));

    let mut chain = small.clone();
    chain.gap = Some(id(15));
    assert!(chain.copy_due(1, 1_000), "after a gap");
    chain.gap = None;
    chain.copy.as_mut().unwrap().digest_version += 1;
    assert!(chain.copy_due(1, 1_000), "nothing compares with it");
    let quiet = Chain {
        since: Vec::new(),
        ..chain.clone()
    };
    assert!(quiet.copy_due(1, 1_000), "though the app is quiet");
    chain.copy = None;
    assert!(chain.copy_due(1, 1_000), "the first of a node that began");
}

/// The copy of [`since`] is at entry 10 and was made at 900.
#[test]
fn a_copy_never_proven_is_followed_by_another_a_day_later() {
    let with = |proven: bool, at| {
        let mut chain = since(1, 1);
        chain.copy.as_mut().unwrap().proof = proven.then(|| proof_of(10, digest(10)));
        chain.proof = Some(proof_of(at, digest(at)));
        chain
    };
    let later = 10 + DIGEST_EVERY + 1;
    assert!(with(false, later).copy_due(1, 900 + DAY));
    assert!(!with(false, later).copy_due(1, 900 + DAY - 1), "one a day");
    assert!(!with(true, later).copy_due(1, 900 + DAY));
    // Its own proof may still come.
    assert!(!with(false, later - 1).copy_due(1, 900 + DAY));
}

/// The clock was ahead when the copy and the pieces after it were written, and is right again at 500.
#[test]
fn a_date_to_come_blocks_no_copy() {
    let mut chain = since(1, 1);
    assert!(chain.copy_due(1, 500), "its pieces are dated later too");
    chain.since[0].at = 400;
    assert!(!chain.copy_due(1, 500));
    let copy = chain.copy.as_mut().unwrap();
    copy.proof = None;
    let later = 10 + DIGEST_EVERY + 1;
    chain.proof = Some(proof_of(later, digest(later)));
    assert!(chain.copy_due(1, 500), "it was never proven");
    // What the next copy leaves is dated now, so no other follows at once.
    chain.since[0].at = 1_000;
    let copy = Copied {
        proof: Some(proof_of(15, digest(15))),
        last: id(15),
        at: 450,
        ..chain.copy.clone().unwrap()
    };
    chain.copied(copy, 500);
    assert_eq!(chain.since[0].at, 500);
    assert!(!chain.copy_due(1, 501));
}

#[test]
fn an_app_whose_copy_is_gone_is_due_for_one_ten_minutes_later() {
    let mut chain = since(1, 1);
    chain.since.clear();
    assert!(!chain.lacks_copy());
    chain.copy_gone(2_000);
    assert!(chain.lacks_copy());
    assert!(!chain.copy_due(1, 2_000 + 599) && chain.copy_due(1, 2_000 + 600));
    chain.copied(since(1, 1).copy.unwrap(), 3_000);
    assert!(!chain.lacks_copy());
    let mut gap = since(1, 1);
    gap.gap = Some(id(15));
    assert!(gap.lacks_copy(), "no copy its pieces go on from");
}

/// A pass found the log cut and took the last applied entry, 20, to go on from.
#[test]
fn a_mark_without_a_piece_waits_for_a_copy() {
    let mut chain = since(1, 1);
    chain.mark = Some(id(12));
    chain.go_on_from(id(20), 1_000);
    assert_eq!(
        (chain.mark, chain.digest, chain.gap),
        (Some(id(20)), None, Some(id(20)))
    );
    assert!(chain.copy_due(1, 1_000));
    // One that was begun before does not hold the state there, and does not end the wait.
    let of = |last| Copied {
        last: id(last),
        ..chain.copy.clone().unwrap()
    };
    let (early, after) = (of(19), of(20));
    chain.copied(early, 1_000);
    assert!(chain.lacks_copy() && chain.copy_due(1, 1_000));
    chain.copied(after, 1_000);
    assert!(!chain.lacks_copy());
    // The first of the app, though nothing more is written.
    let mut first = Chain::default();
    first.go_on_from(id(20), 1_000);
    assert!(first.copy_due(1, 1_000));
}

/// The names of the packs a node wrote for one minute say nothing of their order.
#[test]
fn packs_of_one_minute_are_read_as_their_entries_go_on() {
    let dir = tempfile::tempdir().unwrap();
    let a = history("a", 5, "f0");
    let rows = [
        ("cc", Some((0, 4)), 4, true),
        ("bb", Some((5, 6)), 9, false),
        ("aa", Some((7, 9)), 9, true),
    ];
    for (name, piece, committed, complete) in rows {
        let name = format!("9.1.00000000000000{name}.pack");
        pack(
            dir.path(),
            &name,
            &[(a.clone(), piece, committed, complete)],
        );
    }
    let chain = read_chains(&place(dir.path(), 1)).unwrap().0[&a].clone();
    assert_eq!((chain.mark, chain.gap), (Some(id(9)), None));
    assert_eq!(chain.told, Some((id(9), true)));
}

#[test]
fn a_copy_leaves_only_the_pieces_after_it() {
    let mut chain = since(5, 5);
    chain.count(1_000 + 2 * HOUR, id(30), 7, 7);
    chain.count(1_010 + 2 * HOUR, id(40), 1, 1);
    assert_eq!(chain.since.len(), 2, "one for each hour");
    let at = 1_005 + 2 * HOUR;
    let of = |last| Copied {
        last: id(last),
        at,
        ..chain.copy.clone().unwrap()
    };
    let (some, all) = (of(35), of(40));
    let mut after = chain.clone();
    after.copied(some, at);
    let left = Since {
        at,
        last: 40,
        bytes: 8,
        work: 8,
    };
    assert_eq!(after.since, [left]);
    chain.copied(all, at);
    assert_eq!(chain.since, []);
}

#[test]
fn the_directory_says_what_a_full_copy_waits_for() {
    let dir = tempfile::tempdir().unwrap();
    let (at, a, b) = (dir.path(), history("a", 5, "f0"), history("b", 6, "f0"));
    let of_both = |a_from, b_from, last| {
        [
            (a.clone(), Some((a_from, last)), last, true),
            (b.clone(), Some((b_from, last)), last, true),
        ]
    };
    pack(at, "9.1.00000000000000aa.pack", &of_both(1, 1, 4));
    // Entries 5 and 6 of `b` were cut from its log.
    pack(at, "10.1.00000000000000aa.pack", &of_both(5, 7, 9));
    let chains = read_chains(&place(at, 1)).unwrap().0;
    let (a, b) = (&chains[&a], &chains[&b]);
    assert_eq!(
        (a.gap, b.gap),
        (Some(id(0)), Some(id(6))),
        "or from the start"
    );
    let [hour] = &a.since[..] else {
        panic!("{:?}", a.since);
    };
    assert_eq!((hour.at, hour.last, hour.work), (9 * 60, 9, 9 * 5));
    let sizes = [9, 10]
        .map(|m| std::fs::metadata(at.join(format!("{m}.1.00000000000000aa.pack"))).unwrap());
    let files = sizes.iter().map(std::fs::Metadata::len).sum::<u64>();
    assert!(hour.bytes > 0 && hour.bytes + b.since[0].bytes < files);
}

/// No majority said where the log ends: the minute that begins then can be built, no later one.
#[test]
fn an_unknown_end_of_the_log_counts_from_the_first_row_that_says_so() {
    let mut chain = Chain::default();
    chain.tell(id(4), true, 600);
    assert!(!chain.ends_unknown(6_000));
    chain.tell(id(4), false, 660);
    chain.tell(id(5), false, 780);
    assert!(!chain.ends_unknown(719));
    assert!(chain.ends_unknown(720));
    chain.tell(id(5), true, 840);
    assert!(!chain.ends_unknown(6_000));

    let dir = tempfile::tempdir().unwrap();
    let of = history("a", 5, "f0");
    let said = |name: &str, complete| {
        let row = (of.clone(), None, 4, complete);
        pack(dir.path(), name, &[row]);
    };
    said("9.1.00000000000000aa.pack", true);
    said("10.1.00000000000000aa.pack", false);
    said("11.1.00000000000000aa.pack", false);
    let chains = read_chains(&place(dir.path(), 1)).unwrap().0;
    assert_eq!(chains[&of].open_since, Some(600), "after a start");
}

/// A clean-up leaves of the packs before the copy only those another app needs.
#[test]
fn packs_gone_from_before_the_copy_are_no_gap() {
    let dir = tempfile::tempdir().unwrap();
    let (at, a) = (dir.path(), history("app", 5, "f0"));
    let _name = copy::write_one(at, &KEY, a.clone(), id(8), (b"k", b"v"));
    let says = |piece: (u64, u64)| [(a.clone(), Some(piece), piece.1, true)];
    pack(at, "9.1.00000000000000aa.pack", &says((1, 4)));
    pack(at, "11.1.00000000000000aa.pack", &says((9, 12)));
    let gap = || read_chains(&place(at, 1)).unwrap().0[&a].gap;
    assert_eq!(gap(), None);
    // Entry 9 is in no pack, nor in the copy.
    pack(at, "11.1.00000000000000aa.pack", &says((10, 12)));
    assert_eq!(gap(), Some(id(9)));
}

#[test]
fn a_state_is_unproven_from_its_piece_to_its_proof() {
    let dir = tempfile::tempdir().unwrap();
    let a = history("a", 5, "f0");
    pack(
        dir.path(),
        "9.1.00000000000000aa.pack",
        &[(a.clone(), Some((1, 4)), 4, true)],
    );
    pack(
        dir.path(),
        "11.1.00000000000000aa.pack",
        &[(a.clone(), Some((5, 9)), 9, true)],
    );
    let mut chain = read_chains(&place(dir.path(), 1)).unwrap().0[&a].clone();
    assert_eq!(
        (chain.unproven_since, chain.at),
        (Some(9 * 60), Some(11 * 60))
    );
    let proof = |index| Proof {
        at: DigestAt {
            index,
            digest: digest(index),
        },
        digest_version: DIGEST_VERSION,
        agreed: [1].into(),
        voters: vec![[1].into()],
        decided_at: None,
    };
    chain.proof = Some(proof(4));
    chain.judge_proof(None, 12 * 60);
    assert_eq!(chain.unproven_since, Some(12 * 60));
    chain.judge_proof(Some(4), 13 * 60);
    assert_eq!(chain.unproven_since, Some(12 * 60));
    chain.proof = Some(proof(9));
    chain.judge_proof(Some(4), 14 * 60);
    assert_eq!(chain.unproven_since, None);
}

#[test]
fn a_proof_goes_with_a_difference_until_another_names_its_decision() {
    let doubt = |decided_at, open| {
        Some(Doubt {
            from: 4,
            decided_at,
            open,
        })
    };
    let proof = |decided_at| Proof {
        decided_at,
        ..proof_of(4, digest(4))
    };
    let mut copy = since(1, 1).copy.unwrap();
    copy.proof = Some(proof(None));
    let mut chain = Chain {
        proof: Some(proof(None)),
        copy: Some(copy),
        ..Chain::default()
    };
    let proven = |c: &Chain| (c.proven_at(), c.copy.as_ref().unwrap().proof.is_some());
    chain.settle(Found::Never, None, 60);
    let later = Some(Doubt {
        from: 5,
        ..doubt(None, true).unwrap()
    });
    chain.settle(Found::Open, later, 60);
    assert_eq!(
        (proven(&chain), chain.unproven_since),
        ((Some(4), true), None)
    );
    chain.settle(Found::Open, doubt(None, true), 120);
    assert_eq!(
        (proven(&chain), chain.unproven_since),
        ((None, false), Some(120))
    );
    // It is known from the packs also while root does not answer.
    chain.proof = Some(proof(None));
    chain.settle(Found::NotKnown, doubt(Some(1), false), 180);
    assert_eq!(
        (chain.proven_at(), chain.not_known_since),
        (None, Some(180))
    );
    chain.settle(Found::NotKnown, None, 240);
    assert_eq!(chain.not_known_since, Some(180));
    chain.proof = Some(proof(Some(1)));
    let decided = Found::Closed { decided_at_ms: 1 };
    chain.settle(decided, doubt(Some(1), false), 300);
    assert_eq!((chain.proven_at(), chain.not_known_since), (Some(4), None));
    chain.settle(decided, doubt(Some(2), false), 360);
    assert_eq!(chain.proven_at(), None, "decided once more");
}

#[test]
fn a_row_says_how_the_last_attempt_to_prove_ended() {
    let proof = proof_of(4, digest(4));
    let of = |differs, answered, applied| proving_of(differs, answered, Some(&proof), applied);
    // The voters agreed on an entry before the last, which came meanwhile.
    assert_eq!(of(false, true, 5), Proving::Proven);
    assert_eq!(of(false, false, 5), Proving::NotYet);
    assert_eq!(of(false, false, 4), Proving::Proven);
    assert_eq!(of(true, true, 4), Proving::Differ);
    assert_eq!(proving_of(false, false, None, 0), Proving::NotYet);
}

/// The node that found a difference may be gone before root's log has it: its packs still tell.
#[test]
fn the_packs_tell_what_stands_against_a_proof() {
    let doubt = Doubt {
        from: 4,
        decided_at: None,
        open: true,
    };
    let row = |doubt| pack::Row {
        of: history("a", 5, "f0"),
        committed: None,
        complete: false,
        at: None,
        guessed: false,
        confirmed_at: None,
        proving: Proving::Differ,
        proof: None,
        doubt,
        needed_to_read: Vec::new(),
        pieces: Vec::new(),
    };
    let mut chain = Chain::default();
    chain.add(&row(Some(doubt)), 60, 0);
    chain.add(&row(None), 120, 0);
    assert_eq!(chain.doubt, Some(doubt));
}

fn proof_of(index: u64, digest: StateDigest) -> Proof {
    Proof {
        at: DigestAt { index, digest },
        digest_version: DIGEST_VERSION,
        agreed: [1].into(),
        voters: vec![[1].into()],
        decided_at: None,
    }
}

#[test]
fn a_full_copy_takes_no_proof_of_another_state() {
    let dir = tempfile::tempdir().unwrap();
    let of = history("a", 5, "f0");
    let digest = StateDigest::of_row(b"k", b"v");
    let name = copy::write_one(dir.path(), &KEY, of.clone(), id(4), (b"k", b"v"));
    let mine = place(dir.path(), 1);
    let copied = own_copy(&mine, &of).unwrap();
    assert_eq!(
        (&copied.name, copied.proof.is_some(), copied.rows),
        (&name, false, 1)
    );
    assert_eq!(own_copy(&place(dir.path(), 2), &of), None);
    assert_eq!(own_copy(&mine, &history("a", 6, "f0")), None);
    let put = |proof| put_proof(dir.path(), &KEY, &of, &copied, &proof);
    let other = StateDigest::of_row(b"k", b"w");
    let e = put(proof_of(4, other)).unwrap_err();
    assert!(e.to_string().contains("not the state"), "{e}");
    assert!(!own_copy(&mine, &of).unwrap().proof.is_some());
    put(proof_of(4, digest)).unwrap();
    assert!(own_copy(&mine, &of).unwrap().proof.is_some());
}

#[test]
fn a_log_is_read_in_steps_until_its_end_or_the_deadline() {
    let work = Cell::new(0);
    let asked = std::cell::RefCell::new(Vec::new());
    let entries = |until| Entries {
        read: Box::new(|after| {
            asked.borrow_mut().push(after);
            let next = after.map_or(0, |a| a + 1);
            Ok(LogRead::Entries {
                entries: (next..next + 2).map(|i| entry(1, i, None)).collect(),
                applied: 4,
            })
        }),
        after: None,
        last: 4,
        at_hand: Vec::new().into_iter(),
        until,
        work: &work,
    };
    let read: Result<Vec<_>, _> = entries(None).map(|e| e.map(|e| e.log_id.index)).collect();
    assert_eq!(read.unwrap(), [0, 1, 2, 3, 4]);
    assert_eq!(*asked.borrow(), [None, Some(1), Some(3)]);
    assert_eq!(work.get(), 5 * ENTRY_WORK);
    let late = entries(Some(Instant::now())).next().unwrap().unwrap_err();
    assert!(late.to_string().contains("in time"), "{late}");
}

#[test]
fn packs_reach_to_the_mark_or_to_the_first_that_is_not_uploaded() {
    let of = History {
        app: "app".to_owned(),
        group: 5,
        founding: "founding".to_owned(),
    };
    let mut state = State::default();
    let _none = state.chains.insert(of.clone(), since(1, 1));
    let safe = |state: &State| state.safe_to().next().map(|(_, last)| last);
    assert_eq!(safe(&state), Some(id(20)));
    let rows = [("b", 5, 15), ("a", 5, 12), ("c", 5, 18), ("a", 6, 3)];
    for (name, group, before) in rows {
        let of = state.not_uploaded.entry(name.to_owned()).or_default();
        of.push(Reach {
            group,
            before: Some(id(before)),
            last: id(before + 1),
        });
    }
    assert_eq!(safe(&state), Some(id(12)));
    // Before a full copy they go on from, they bring no minute back.
    state.chains.get_mut(&of).unwrap().gap = Some(id(15));
    assert_eq!(safe(&state), None);
}

#[test]
fn a_full_copy_that_ends_within_a_pack_does_not_stand_for_it() {
    let of = History {
        app: "app".to_owned(),
        group: 5,
        founding: "founding".to_owned(),
    };
    let mut state = State::default();
    // The copy ends at 10.
    let _none = state.chains.insert(of, since(1, 1));
    let copied = |last| {
        state.is_copied(&Reach {
            group: 5,
            before: Some(id(8)),
            last: id(last),
        })
    };
    assert_eq!([9, 10, 11].map(copied), [true, true, false]);
}
