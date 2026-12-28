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
    let (minute, node) = parse_pack_name(name).unwrap();
    let own = crate::RELEASE_VERSION;
    let mut w = PackWriter::new(Vec::new(), &KEY, name, minute, node, own).unwrap();
    for (of, piece, committed, complete) in rows {
        let piece = piece.map(|(first, last)| PieceOf {
            before: first.checked_sub(1).map(id),
            last: id(last),
            entries: Box::new((first..=last).map(|i| Ok(entry(1, i, None)))),
            added: &[],
            removed: &[],
            digests: &[],
            end: End {
                digest_before: None,
                digest: digest(last),
                digest_version: DIGEST_VERSION,
                state_bytes: 1,
                state_rows: 1,
                at: 1,
            },
        });
        let row = RowOf {
            of: of.clone(),
            committed: Some(id(*committed)),
            complete: *complete,
            proof: None,
            piece,
        };
        w.app(row).unwrap();
    }
    std::fs::write(dir.join(name), w.finish().unwrap()).unwrap();
}

#[test]
fn a_mark_is_the_last_entry_the_nodes_own_packs_hold() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let (a, b) = (history("a", 5, "f0"), history("b", 6, "f0"));
    let (moved, refounded) = (history("a", 7, "f0"), history("a", 5, "f1"));
    // By name, minute 10 comes before minute 9.
    pack(at, "9.1.aa.pack", &[(a.clone(), Some((1, 4)), 4, true)]);
    pack(
        at,
        "10.1.aa.pack",
        &[
            (a.clone(), Some((5, 9)), 9, true),
            (b.clone(), Some((0, 3)), 3, true),
            (refounded.clone(), Some((1, 50)), 50, true),
        ],
    );
    // An entry no pack of this node holds is known to be committed.
    pack(
        at,
        "11.1.aa.pack",
        &[(a.clone(), None, 12, false), (b.clone(), None, 3, true)],
    );
    pack(at, "12.2.aa.pack", &[(a.clone(), Some((1, 40)), 40, true)]);
    let chains = read_chains(&place(at, 1)).unwrap();
    let of = |h: &History| chains.get(h).map(|c| (c.mark, c.digest, c.told));
    let known = |i| (Some(id(i)), Some(digest(i)));
    let ((mark, d), told) = (known(9), Some((id(12), false)));
    assert_eq!(of(&a), Some((mark, d, told)));
    let (mark, d) = known(3);
    assert_eq!(of(&b), Some((mark, d, Some((id(3), true)))));
    assert_eq!(of(&refounded).unwrap().0, Some(id(50)));
    assert_eq!(of(&moved), None);
    assert!(read_chains(&place(&at.join("none"), 1)).unwrap().is_empty());
}

#[test]
fn a_pack_that_does_not_read_back_moves_no_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (at, a) = (dir.path(), history("a", 5, "f0"));
    pack(at, "9.1.aa.pack", &[(a.clone(), Some((1, 4)), 4, true)]);
    pack(at, "10.1.aa.pack", &[(a.clone(), Some((5, 9)), 9, true)]);
    let file = at.join("10.1.aa.pack");
    // In the first piece: the table, by which alone it opens, is whole.
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[60] ^= 1;
    std::fs::write(&file, bytes).unwrap();
    assert!(open(&place(at, 1), "10.1.aa.pack").is_ok());
    let chains = read_chains(&place(at, 1)).unwrap();
    assert_eq!(chains[&a].mark, Some(id(4)));
    assert!(file.exists(), "another release may read it");
}

#[test]
fn what_the_node_left_unfinished_goes() {
    let dir = tempfile::tempdir().unwrap();
    let left = |name: &str| dir.path().join(name);
    for name in [".9.1.aa.pack.tmp", ".9.2.aa.pack.tmp", ".x.tmp"] {
        std::fs::write(left(name), b"half").unwrap();
    }
    assert!(read_chains(&place(dir.path(), 1)).unwrap().is_empty());
    assert!(!left(".9.1.aa.pack.tmp").exists());
    assert!(left(".9.2.aa.pack.tmp").exists() && left(".x.tmp").exists());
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
            proven: true,
            last: id(10),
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
    let day = 24 * 60 * 60;
    let small = since(1, 1);
    assert!(!small.copy_due(1, 1_000 + day - 1));
    assert!(small.copy_due(1, 1_000 + day));
    // Nothing written since: never.
    let mut idle = small.clone();
    (idle.since, idle.gap) = (Vec::new(), true);
    assert!(!idle.copy_due(1, u64::MAX));

    let due = |bytes, work, state| since(bytes, work).copy_due(state, 1_000);
    // At least 256 MiB, then ten times the state up to 10 GiB, then the state.
    assert!(!due(256 * MIB, 1, 1) && due(256 * MIB + 1, 1, 1));
    assert!(!due(1_000 * MIB, 1, 100 * MIB) && due(1_000 * MIB + 1, 1, 100 * MIB));
    assert!(!due(10_240 * MIB, 1, 2_000 * MIB) && due(10_240 * MIB + 1, 1, 2_000 * MIB));
    assert!(!due(20_000 * MIB, 1, 20_000 * MIB) && due(20_000 * MIB + 1, 1, 20_000 * MIB));
    let units = |millions: u64| millions * 1_000_000 * 4;
    assert!(due(5, units(10), 5) && !due(5, units(10) - 1, 5) && !due(4, units(10), 5));
    assert!(due(0, units(40), 5) && !due(0, units(40) - 1, 5));

    let mut chain = small.clone();
    chain.gap = true;
    assert!(chain.copy_due(1, 1_000), "after a gap, and for a new group");
    chain.gap = false;
    chain.copy.as_mut().unwrap().digest_version += 1;
    assert!(chain.copy_due(1, 1_000), "nothing compares with it");
    // The first of a node that began to write for the app.
    chain.copy = None;
    assert!(!chain.copy_due(1, 1_000 + 599) && chain.copy_due(1, 1_000 + 600));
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
    after.copied(some);
    let left = Since {
        at,
        last: 40,
        bytes: 8,
        work: 8,
    };
    assert_eq!(after.since, [left]);
    chain.copied(all);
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
    pack(at, "9.1.aa.pack", &of_both(1, 1, 4));
    // Entries 5 and 6 of `b` were cut from its log.
    pack(at, "10.1.aa.pack", &of_both(5, 7, 9));
    let chains = read_chains(&place(at, 1)).unwrap();
    let (a, b) = (&chains[&a], &chains[&b]);
    assert!(b.gap && !a.gap);
    let [hour] = &a.since[..] else {
        panic!("{:?}", a.since);
    };
    assert_eq!((hour.at, hour.last, hour.work), (9 * 60, 9, 9 * 5));
    let sizes = [9, 10].map(|m| std::fs::metadata(at.join(format!("{m}.1.aa.pack"))).unwrap());
    let files = sizes.iter().map(std::fs::Metadata::len).sum::<u64>();
    assert!(hour.bytes > 0 && hour.bytes + b.since[0].bytes < files);
}

/// Digests recorded at `indexes`, of a state that `other` tells from the true one.
fn digests(indexes: &[u64], other: bool) -> Digests {
    let at = |index: &u64| DigestAt {
        index: *index,
        digest: digest(index + u64::from(other) * 1_000),
    };
    let (applied, recorded) = indexes.split_last().unwrap();
    Digests {
        version: DIGEST_VERSION,
        applied: at(applied),
        recorded: recorded.iter().map(at).collect(),
    }
}

#[test]
fn a_state_is_proven_by_more_than_half_of_each_set_of_voters() {
    let own = digests(&[16, 32, 48, 50], false);
    let ask = |theirs: &[(NodeId, &Digests)], voters: &[&[NodeId]], from| {
        let voters = voters.iter().map(|v| v.iter().copied().collect()).collect();
        judge(1, &own, &theirs.iter().copied().collect(), voters, from)
    };
    let at = |o: Outcome| match o {
        Outcome::Proven(p) => (p.at.index, p.agreed.into_iter().collect::<Vec<_>>()),
        o => panic!("{o:?}"),
    };
    let (behind, wrong) = (digests(&[16, 32, 40], false), digests(&[32, 48], true));
    let one = [(2, &behind)];
    assert_eq!(at(ask(&one, &[&[1, 2, 3]], None)), (32, vec![1, 2]));
    assert_eq!(at(ask(&one, &[&[1, 2, 3]], Some(10))), (16, vec![1, 2]));
    // A copy at 33 is proven by none before it, and one at 15 by none more than 16 after it.
    assert_eq!(ask(&one, &[&[1, 2, 3]], Some(33)), Outcome::NotYet);
    let far = [(2, &digests(&[32, 40], false))];
    assert_eq!(ask(&far, &[&[1, 2, 3]], Some(15)), Outcome::NotYet);
    assert_eq!(ask(&one, &[&[1, 2, 3, 4]], None), Outcome::NotYet);
    assert_eq!(ask(&one, &[&[1, 2, 3], &[3, 4, 5]], None), Outcome::NotYet);
    assert_eq!(ask(&[], &[&[1, 2, 3]], None), Outcome::NotYet);
    assert_eq!(at(ask(&[], &[&[1]], None)).0, 50);
    // One replica alone does not speak against the two others.
    let two = [(2, &behind), (3, &wrong)];
    assert_eq!(at(ask(&two, &[&[1, 2, 3]], None)), (32, vec![1, 2]));
    let both = [(2, &wrong), (3, &wrong)];
    let differ = Outcome::Differ { index: 32 };
    assert_eq!(ask(&both, &[&[1, 2, 3]], None), differ);
    let mut other_version = behind.clone();
    other_version.version += 1;
    assert_eq!(
        ask(&[(2, &other_version)], &[&[1, 2, 3]], None),
        Outcome::NotYet
    );
}

#[test]
fn a_state_is_unproven_from_its_piece_to_its_proof() {
    let dir = tempfile::tempdir().unwrap();
    let a = history("a", 5, "f0");
    pack(
        dir.path(),
        "9.1.aa.pack",
        &[(a.clone(), Some((1, 4)), 4, true)],
    );
    pack(
        dir.path(),
        "11.1.aa.pack",
        &[(a.clone(), Some((5, 9)), 9, true)],
    );
    let mut chain = read_chains(&place(dir.path(), 1)).unwrap()[&a].clone();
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

fn proof_of(index: u64, digest: StateDigest) -> Proof {
    Proof {
        at: DigestAt { index, digest },
        digest_version: DIGEST_VERSION,
        agreed: [1].into(),
        voters: vec![[1].into()],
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
        (&copied.name, copied.proven, copied.rows),
        (&name, false, 1)
    );
    assert_eq!(own_copy(&place(dir.path(), 2), &of), None);
    assert_eq!(own_copy(&mine, &history("a", 6, "f0")), None);
    let put = |proof| put_proof(dir.path(), &KEY, &of, &copied, &proof);
    let other = StateDigest::of_row(b"k", b"w");
    let e = put(proof_of(4, other)).unwrap_err();
    assert!(e.to_string().contains("not the state"), "{e}");
    assert!(!own_copy(&mine, &of).unwrap().proven);
    put(proof_of(4, digest)).unwrap();
    assert!(own_copy(&mine, &of).unwrap().proven);
}

#[test]
fn a_log_is_read_in_steps_until_its_end_or_the_deadline() {
    let work = Cell::new(0);
    let asked = std::cell::RefCell::new(Vec::new());
    let entries = |until| Entries {
        read: Box::new(|after| {
            asked.borrow_mut().push(after);
            let next = after.map_or(0, |a| a + 1);
            Ok(LogRead::Entries(
                (next..next + 2).map(|i| entry(1, i, None)).collect(),
            ))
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
