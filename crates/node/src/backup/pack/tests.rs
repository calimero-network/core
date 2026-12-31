use std::io::Cursor;

use calimero_log::testing::{entry, members};

use super::*;
use crate::backup::BackupError;
use crate::component::{encode_entry, InstanceSecret, SecretValue};

const KEY: [u8; 32] = [6; 32];
const NAME: &str = "29720000.1.0000000000000000.pack";
const OWN: &str = "1.0.0";
const APPLIED: u64 = 1_783_200_000;
const CONFIRMED: u64 = APPLIED + 30;

fn history(app: &str) -> History {
    History {
        app: app.into(),
        group: 5,
        founding: "f0".into(),
    }
}

fn digest(n: u8) -> StateDigest {
    StateDigest::of_row(b"k", &[n])
}

fn end(n: u8) -> End {
    End {
        digest_before: None,
        digest: digest(n),
        digest_version: 1,
        state_bytes: 10,
        state_rows: 2,
        at: APPLIED,
        guessed: false,
    }
}

/// Agreed on during a change of members: a majority of both sets.
fn proof() -> Proof {
    let at = DigestAt {
        index: 16,
        digest: digest(1),
    };
    Proof {
        at,
        digest_version: 1,
        agreed: [1, 3, 4].into(),
        voters: vec![[1, 2, 3].into(), [3, 4, 5].into()],
        decided_at: None,
    }
}

/// Every kind of entry a log holds: its first members at index 0, a change of them, commands and
/// blanks.
fn entries(from: u64, to: u64, bytes: usize) -> Vec<Entry> {
    let one = |i: u64| match i {
        0 => members(0, 0, vec![[1, 2, 3].into()]),
        7 => members(1, 7, vec![[1, 2, 3].into(), [3, 4, 5].into()]),
        i if i % 10 == 1 => entry(1, i, None),
        i => entry(1, i, Some(vec![u8::try_from(i % 251).unwrap(); bytes])),
    };
    (from..=to).map(one).collect()
}

fn id(index: u64) -> LogId {
    entries(index, index, 1)[0].log_id
}

/// An app whose log ends where `piece` does, or at `committed` without one.
fn app<'a>(name: &str, committed: u64, piece: Option<PieceOf<'a>>) -> RowOf<'a> {
    RowOf {
        of: history(name),
        committed: Some(id(committed)),
        complete: true,
        at: Some(APPLIED),
        guessed: false,
        confirmed_at: Some(CONFIRMED),
        proving: Proving::NotYet,
        proof: None,
        piece,
        doubt: None,
    }
}

fn piece<'a>(before: Option<LogId>, of: &'a [Entry], parts: &'a [PartHash]) -> PieceOf<'a> {
    PieceOf {
        before,
        last: of.last().map_or_else(|| id(0), |e| e.log_id),
        entries: Box::new(of.iter().cloned().map(Ok)),
        added: parts,
        removed: &[],
        whole_parts: false,
        digests: &[],
        end: end(1),
    }
}

/// Two apps with a piece and one without.
fn pack() -> Vec<u8> {
    let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    let (one, two) = (entries(0, 40, 9), entries(17, 20, 9));
    let digests = [DigestAt {
        index: 32,
        digest: digest(2),
    }];
    let first = PieceOf {
        removed: &[[8; 32]],
        digests: &digests,
        ..piece(None, &one, &[[7; 32], [9; 32]])
    };
    w.app(app("a", 40, Some(first))).unwrap();
    let idle = RowOf {
        proving: Proving::Proven,
        proof: Some(proof()),
        ..app("idle", 20, None)
    };
    w.app(idle).unwrap();
    let mut of_b = piece(Some(id(16)), &two, &[]);
    of_b.end.digest_before = Some(digest(3));
    of_b.end.guessed = true;
    of_b.whole_parts = true;
    let behind = RowOf {
        complete: false,
        guessed: true,
        confirmed_at: None,
        proving: Proving::Differ,
        ..app("b", 25, Some(of_b))
    };
    w.app(behind).unwrap();
    w.finish().unwrap()
}

/// What [`pack`] holds of app `a`.
fn of_a() -> [Content; 4] {
    let digests = vec![DigestAt {
        index: 32,
        digest: digest(2),
    }];
    [
        Content::Entries(entries(0, 40, 9)),
        Content::Added(vec![[7; 32], [9; 32]]),
        Content::Removed(vec![[8; 32]]),
        Content::Digests(digests),
    ]
}

fn open(bytes: &[u8]) -> eyre::Result<Pack<Cursor<&[u8]>>> {
    Pack::open(Cursor::new(bytes), &KEY, NAME, OWN)
}

fn contents(p: &mut Pack<Cursor<&[u8]>>, row: usize) -> eyre::Result<Vec<Content>> {
    let mut out = Vec::new();
    p.piece(row, 0, |c| {
        out.push(c);
        Ok(())
    })?;
    Ok(out)
}

fn all(bytes: &[u8]) -> eyre::Result<usize> {
    let mut p = open(bytes)?;
    let mut n = 0;
    for row in 0..p.apps() {
        if !p.row(row)?.pieces.is_empty() {
            n += contents(&mut p, row)?.len();
        }
    }
    Ok(n)
}

fn refused(bytes: &[u8], why: &str) {
    let e = all(bytes).unwrap_err().to_string();
    assert!(e.contains(why), "{e}");
}

#[test]
fn a_pack_gives_back_what_each_app_wrote_and_names_the_idle_ones() {
    let bytes = pack();
    let mut p = open(&bytes).unwrap();
    assert_eq!((p.head.minute, p.head.node), (29_720_000, 1));
    let named: Vec<_> = p
        .rows
        .iter()
        .map(|r| (r.of.app.as_str(), r.complete))
        .collect();
    assert_eq!(named, [("a", true), ("idle", true), ("b", false)]);
    assert!(p.rows[1].pieces.is_empty());
    let times: Vec<_> = (p.rows.iter()).map(|r| (r.at, r.confirmed_at)).collect();
    let (at, whole) = (Some(APPLIED), Some(CONFIRMED));
    assert_eq!(times, [(at, whole), (at, whole), (at, None)]);
    let proving = [Proving::NotYet, Proving::Proven, Proving::Differ];
    assert!(p.rows.iter().map(|r| r.proving).eq(proving));
    let proofs = [None, Some(proof()), None];
    assert!(p.rows.iter().map(|r| &r.proof).eq(proofs.iter()));
    let first = &p.rows[0].pieces[0];
    assert_eq!(
        (first.first.index, first.last.index, first.entries),
        (0, 40, 41)
    );
    assert_eq!((first.before, &first.end), (None, &end(1)));
    assert_eq!(p.rows[2].pieces[0].before.unwrap().index, 16);

    // Either piece alone, and in any order.
    assert_eq!(
        contents(&mut p, 2).unwrap(),
        [Content::Entries(entries(17, 20, 9))]
    );
    assert_eq!(contents(&mut p, 0).unwrap(), of_a());
    assert!(p.piece(1, 0, |_| Ok(())).is_err(), "it has none");
}

/// Every frame of a pack, opened: its kind and its bytes.
fn opened(bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let pack = open(bytes).unwrap();
    let from = Cursor::new(bytes);
    let mut from = FrameSource::open(from, &KEY, PACK_FORMAT, MAX_FRAME_BYTES).unwrap();
    let mut contexts = Vec::new();
    for row in &pack.rows {
        for p in &row.pieces {
            let context = of_piece(&row.of, contexts.len() as u64, p.first).unwrap();
            contexts.push((p.position + p.frames, context));
        }
    }
    contexts.push((u64::MAX, of_table(NAME)));
    let mut out = Vec::new();
    loop {
        let at = from.at().position;
        let (_, context) = contexts.iter().find(|(end, _)| at < *end).unwrap();
        match from.next(context).unwrap() {
            Frame::Of(kind, plain) => out.push((kind, plain)),
            Frame::Last => return out,
        }
    }
}

#[test]
fn a_frame_with_an_entry_that_sets_a_secret_is_not_compressed_nor_cut_for_it() {
    let value = SecretValue("v".repeat(40_000));
    let secret = InstanceSecret {
        fingerprint: value.fingerprint(),
        value,
        set_by: "account:a".into(),
        set_at: 9,
    };
    let set = ComponentCmd::SecretSet {
        name: "KEY".into(),
        secret,
    };
    let clear = ComponentCmd::SecretClear { name: "KEY".into() };
    let of = |i, cmd: &ComponentCmd| entry(1, i, Some(encode_entry(cmd)));
    let other = |i, bytes| entry(1, i, Some(vec![7; bytes]));
    // A frame ends after each entry of 1 MiB.
    let all = [
        other(2, 1 << 20),
        other(3, 10),
        of(4, &set),
        other(5, 10),
        other(6, 1 << 20),
        of(7, &clear),
        other(8, 40_000),
    ];
    let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    let of_a = piece(Some(id(1)), &all, &[]);
    w.app(app("a", 8, Some(of_a))).unwrap();
    let bytes = w.finish().unwrap();

    let mut pack = open(&bytes).unwrap();
    let entries = |of: &[Entry]| Content::Entries(of.to_vec());
    let frames = [entries(&all[..1]), entries(&all[1..5]), entries(&all[5..])];
    assert_eq!(contents(&mut pack, 0).unwrap(), frames);
    let piece = pack.rows[0].pieces[0].clone();
    let context = of_piece(&history("a"), 0, piece.first).unwrap();
    let from = Cursor::new(&bytes);
    let mut from = FrameSource::open(from, &KEY, PACK_FORMAT, MAX_FRAME_BYTES).unwrap();
    let mut steps = || {
        let at = from.at().offset;
        from.next(&context).unwrap();
        (from.at().offset - at) / 1_024
    };
    let [before, with, after] = [steps(), steps(), steps()];
    assert!(
        before <= 4 && with > 1_024 && after <= 3,
        "{before} {with} {after}"
    );
}

#[test]
fn only_the_pieces_of_an_app_that_is_to_stay_uncompressed_do() {
    let all: Vec<_> = (2..102)
        .map(|i| entry(1, i, Some(vec![7; 1_000])))
        .collect();
    let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    for (name, uncompressed) in [("a", false), ("b", true), ("c", false)] {
        let of = piece(Some(id(1)), &all, &[]);
        w.app_with(app(name, 101, Some(of)), uncompressed).unwrap();
    }
    let bytes = w.finish().unwrap();
    let mut pack = open(&bytes).unwrap();
    let sizes = [0, 1, 2].map(|n| pack.piece_bytes(n) / 1_000);
    assert!(
        sizes[0] < 20 && sizes[1] >= 100 && sizes[2] < 20,
        "{sizes:?}"
    );
    for n in 0..3 {
        assert_eq!(
            contents(&mut pack, n).unwrap(),
            [Content::Entries(all.clone())]
        );
    }
}

/// The names the fields have in the file, in words of the test's own: one renamed in the code
/// alone would still read what the code writes.
#[test]
fn the_names_in_the_table_are_these() {
    #[derive(Serialize)]
    #[allow(non_snake_case, reason = "the names are the file's")]
    struct TheHead {
        minute: u64,
        node: u64,
        merod: &'static str,
        neededToRead: [&'static str; 1],
        apps: u64,
    }
    #[derive(Serialize)]
    struct TheHistory {
        app: &'static str,
        group: u64,
        founding: &'static str,
    }
    #[derive(Serialize)]
    #[allow(non_snake_case, reason = "the names are the file's")]
    struct TheProof {
        at: DigestAt,
        digestVersion: u32,
        agreed: [u64; 3],
        voters: [[u64; 3]; 2],
        decidedAt: u64,
    }
    #[derive(Serialize)]
    #[allow(non_snake_case, reason = "the names are the file's")]
    struct TheDoubt {
        from: u64,
        decidedAt: u64,
        open: bool,
    }
    #[derive(Serialize)]
    #[allow(non_snake_case, reason = "the names are the file's")]
    struct TheEnd {
        digestBefore: StateDigest,
        digest: StateDigest,
        digestVersion: u32,
        stateBytes: u64,
        stateRows: u64,
        at: u64,
        guessed: bool,
    }
    #[derive(Serialize)]
    #[allow(non_snake_case, reason = "the names are the file's")]
    struct ThePiece {
        offset: u64,
        position: u64,
        frames: u64,
        entries: u64,
        before: LogId,
        first: LogId,
        last: LogId,
        wholeParts: bool,
        end: TheEnd,
    }
    #[derive(Serialize)]
    #[allow(non_snake_case, reason = "the names are the file's")]
    struct TheRow {
        of: TheHistory,
        committed: LogId,
        complete: bool,
        at: u64,
        guessed: bool,
        confirmedAt: u64,
        proving: &'static str,
        proof: TheProof,
        doubt: TheDoubt,
        neededToRead: [&'static str; 1],
        pieces: [ThePiece; 1],
    }
    let of = Row {
        of: history("a"),
        committed: Some(id(20)),
        complete: true,
        at: Some(APPLIED),
        guessed: true,
        confirmed_at: Some(CONFIRMED),
        proving: Proving::Proven,
        proof: Some(Proof {
            decided_at: Some(7),
            ..proof()
        }),
        needed_to_read: vec!["x".into()],
        pieces: vec![Piece {
            offset: 48,
            position: 2,
            frames: 3,
            entries: 4,
            before: Some(id(16)),
            first: id(17),
            last: id(20),
            whole_parts: true,
            end: End {
                digest_before: Some(digest(3)),
                guessed: true,
                ..end(1)
            },
        }],
        doubt: Some(Doubt {
            from: 12,
            decided_at: Some(7),
            open: false,
        }),
    };
    let the = TheRow {
        of: TheHistory {
            app: "a",
            group: 5,
            founding: "f0",
        },
        committed: id(20),
        complete: true,
        at: 1_783_200_000,
        guessed: true,
        confirmedAt: 1_783_200_030,
        proving: "proven",
        proof: TheProof {
            at: proof().at,
            digestVersion: 1,
            agreed: [1, 3, 4],
            voters: [[1, 2, 3], [3, 4, 5]],
            decidedAt: 7,
        },
        doubt: TheDoubt {
            from: 12,
            decidedAt: 7,
            open: false,
        },
        neededToRead: ["x"],
        pieces: [ThePiece {
            offset: 48,
            position: 2,
            frames: 3,
            entries: 4,
            before: id(16),
            first: id(17),
            last: id(20),
            wholeParts: true,
            end: TheEnd {
                digestBefore: digest(3),
                digest: digest(1),
                digestVersion: 1,
                stateBytes: 10,
                stateRows: 2,
                at: 1_783_200_000,
                guessed: true,
            },
        }],
    };
    let the = calimero_cbor::to_vec(&the).unwrap();
    assert_eq!(calimero_cbor::to_vec(&of).unwrap(), the);
    assert_eq!(read::<Row>(&the).unwrap(), of);
    let the = calimero_cbor::to_vec(&TheHead {
        minute: 29_720_000,
        node: 1,
        merod: "1.0.0",
        neededToRead: ["x"],
        apps: 7,
    });
    assert_eq!(head(&["x"], 7), the.unwrap());
}

/// The layout, and every kind of entry in it: a change an older reader cannot pass over raises
/// [`PACK_FORMAT`], and keeps a reader for this one.
#[test]
fn a_pack_written_by_this_release_is_read_by_every_later_one() {
    let kept_bytes = hex::decode(include_str!("v1.hex").trim()).unwrap();
    let mut kept = open(&kept_bytes).unwrap();
    let new_bytes = pack();
    let new = open(&new_bytes).unwrap();
    // Where a piece starts depends on the length of the frames before it, which is random.
    let placed = |mut rows: Vec<Row>| {
        for piece in rows.iter_mut().flat_map(|row| &mut row.pieces) {
            piece.offset = 0;
        }
        rows
    };
    assert_eq!(kept.head, new.head);
    assert_eq!(placed(kept.rows.clone()), placed(new.rows));
    // And this release writes what the kept one holds, byte for byte before it is sealed.
    let frames = |bytes| {
        let mut frames = opened(bytes);
        let table = frames.pop().unwrap();
        (frames, table.0)
    };
    assert_eq!(frames(&kept_bytes), frames(&new_bytes));
    assert_eq!(contents(&mut kept, 0).unwrap(), of_a());
    assert_eq!(
        contents(&mut kept, 2).unwrap(),
        [Content::Entries(entries(17, 20, 9))]
    );
}

#[test]
fn a_changed_or_cut_pack_is_refused() {
    let whole = pack();
    for at in 0..whole.len() {
        let mut changed = whole.clone();
        changed[at] ^= 1;
        assert!(all(&changed).is_err(), "byte {at}");
        assert!(all(&whole[..at]).is_err(), "cut at {at}");
    }
    // Zeros, and the footer once more.
    let footer = &whole[whole.len() - 16..];
    for more in [&[0; 16][..], footer] {
        let longer = [whole.as_slice(), more].concat();
        assert!(open(&longer).is_err());
    }
}

#[test]
fn a_pack_opens_only_under_its_own_name_and_key() {
    let whole = pack();
    let cursor = || Cursor::new(whole.as_slice());
    assert!(Pack::open(cursor(), &KEY, "29720001.1.k3.pack", OWN).is_err());
    assert!(Pack::open(cursor(), &[7; 32], NAME, OWN).is_err());
}

#[test]
fn many_large_entries_are_read_a_frame_at_a_time() {
    let of = entries(0, 30, 300_000);
    let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    let largest = entries(32, 32, calimero_log::MAX_ENTRY_BYTES);
    let of = [of, entries(31, 31, 1)].concat();
    let of = [of, largest].concat();
    w.app(app("a", 32, Some(piece(None, &of, &[])))).unwrap();
    let bytes = w.finish().unwrap();
    let got = contents(&mut open(&bytes).unwrap(), 0).unwrap();
    // 26 of 300,000 bytes, four to a frame, and the largest with the last two.
    assert_eq!(got.len(), 7);
    let mut read = Vec::new();
    for c in got {
        let Content::Entries(e) = c else {
            panic!("{c:?}")
        };
        read.extend(e);
    }
    assert_eq!(read, of);
}

#[test]
fn a_piece_with_a_hole_or_no_entry_is_not_written() {
    let write = |before, of: &[Entry]| {
        let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
        w.app(app("a", 99, Some(piece(before, of, &[]))))
    };
    let at = |term, index| entry(term, index, None);
    let hole = |r: eyre::Result<()>| assert!(r.unwrap_err().to_string().contains("hole"));
    hole(write(None, &[at(1, 0), at(1, 2)]));
    hole(write(None, &[at(1, 1)])); // The log's first entry is missing.
    hole(write(Some(at(1, 4).log_id), &[at(1, 4)]));
    hole(write(Some(at(2, 4).log_id), &[at(1, 5)]));
    hole(write(Some(at(1, u64::MAX).log_id), &[at(1, 0)]));
    // The read of the log ended an entry too soon.
    let of = entries(0, 4, 1);
    let short = PieceOf {
        last: id(5),
        ..piece(None, &of, &[])
    };
    let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    let e = w.app(app("a", 9, Some(short))).unwrap_err().to_string();
    assert!(e.contains("ends elsewhere"), "{e}");
    let whole = PieceOf {
        removed: &[[8; 32]],
        whole_parts: true,
        ..piece(None, &of, &[])
    };
    let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    let e = w.app(app("a", 9, Some(whole))).unwrap_err().to_string();
    assert!(e.contains("takes none away"), "{e}");
    let none = write(None, &[]).unwrap_err().to_string();
    assert!(none.contains("has entries"), "{none}");
    write(Some(at(0, 4).log_id), &[at(1, 5)]).unwrap();
}

/// What a pack says of a log's end: never complete without one, nor a piece past it.
#[test]
fn an_end_that_does_not_fit_is_not_written() {
    let of = entries(0, 5, 1);
    let write = |committed: Option<u64>, complete, with: bool| {
        let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
        w.app(RowOf {
            committed: committed.map(id),
            complete,
            confirmed_at: complete.then_some(CONFIRMED),
            ..app("a", 0, with.then(|| piece(None, &of, &[])))
        })
        .is_ok()
    };
    assert!(write(None, false, false) && write(Some(5), true, true) && write(Some(9), true, true));
    assert!(!write(None, true, false), "complete without an end");
    assert!(
        !write(None, false, true),
        "of entries not known to be committed"
    );
    assert!(!write(Some(4), false, true));

    // An old leader's log up to index 60 of term 1, and index 50 of term 2 is committed.
    let at = |term, index| entry(term, index, None).log_id;
    let committed = Some(at(2, 50));
    assert!(ends_well(committed, true, committed));
    assert!(ends_well(committed, true, Some(at(1, 49))));
    for never in [at(1, 60), at(1, 50), at(2, 51), at(3, 49)] {
        assert!(!ends_well(committed, false, Some(never)), "{never}");
    }
}

/// A proof names one set of voters, or the two of a change, and none of them empty.
#[test]
fn a_proof_without_voters_is_neither_written_nor_read() {
    let some: BTreeSet<NodeId> = [1, 2, 3].into();
    let none = BTreeSet::new();
    let three = vec![some.clone(), some.clone(), some.clone()];
    for voters in [vec![], vec![none.clone()], vec![some.clone(), none], three] {
        let proof = Proof { voters, ..proof() };
        let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
        let idle = RowOf {
            proof: Some(proof.clone()),
            ..app("a", 5, None)
        };
        let e = w.app(idle).unwrap_err().to_string();
        assert!(e.contains("missing or names no voters"), "{e}");
        let bytes = by_hand(&[three_entries()], |from, n| {
            vec![head(&[], 1), row(from, n, |r| r.proof = Some(proof))]
        });
        refused(&bytes, "missing or without voters");
    }
}

/// What a row says of its times and of its proof.
type Said = (bool, Option<u64>, Option<u64>, Proving);

/// The times of a row and its word on the proof fit the rest of it.
#[test]
fn times_or_a_proof_that_do_not_fit_are_neither_written_nor_read() {
    let of = entries(0, 2, 9);
    let written = |(complete, at, confirmed_at, proving): Said| {
        let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
        w.app(RowOf {
            complete,
            at,
            guessed: false,
            confirmed_at,
            proving,
            ..app("a", 9, Some(piece(None, &of, &[])))
        })
    };
    let read = |(complete, at, confirmed_at, proving): Said| {
        all(&by_hand(&[three_entries()], |from, n| {
            let said = |r: &mut Row| {
                (r.complete, r.at, r.confirmed_at, r.proving) =
                    (complete, at, confirmed_at, proving);
            };
            vec![head(&[], 1), row(from, n, said)]
        }))
    };
    let (at, whole, not_yet) = (Some(APPLIED), Some(CONFIRMED), Proving::NotYet);
    // An entry may come between the time taken and the answer of where the log ends.
    let before = Some(APPLIED - 1);
    for fits in [
        (true, at, whole, not_yet),
        (true, at, before, Proving::Differ),
        (false, at, None, not_yet),
    ] {
        written(fits).unwrap();
        let _frames = read(fits).unwrap();
    }
    for (said, not_written, not_read) in [
        ((true, at, None, not_yet), "times do not fit", "the times"),
        ((false, at, whole, not_yet), "times do not fit", "the times"),
        (
            (true, before, whole, not_yet),
            "times do not fit",
            "the times",
        ),
        (
            (false, None, None, not_yet),
            "times do not fit",
            "the times",
        ),
        (
            (true, at, whole, Proving::Proven),
            "a proof is missing",
            "a proof that is missing",
        ),
    ] {
        let e = written(said).unwrap_err().to_string();
        assert!(e.contains(not_written), "{said:?}: {e}");
        let e = read(said).unwrap_err().to_string();
        assert!(e.contains(not_read), "{said:?}: {e}");
    }
    // Without a piece too, a log whose end is known has the time of its last entry.
    let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    let idle = RowOf {
        at: None,
        ..app("idle", 9, None)
    };
    assert!(w.app(idle).is_err());
    // A guess is one of a time, and of the same one as its piece's.
    let guess = |at, complete, confirmed_at, piece| {
        let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
        w.app(RowOf {
            at,
            complete,
            confirmed_at,
            guessed: true,
            ..app("a", 9, piece)
        })
    };
    guess(at, true, whole, None).unwrap();
    assert!(guess(None, false, None, None).is_err());
    assert!(guess(at, true, whole, Some(piece(None, &of, &[]))).is_err());
    let e = all(&by_hand(&[three_entries()], |from, n| {
        vec![head(&[], 1), row(from, n, |r| r.guessed = true)]
    }));
    assert!(e.unwrap_err().to_string().contains("the times"));
}

#[test]
fn a_proof_counts_before_a_difference_and_after_its_decision() {
    let doubt = |decided_at, open| Doubt {
        from: 16,
        decided_at,
        open,
    };
    let of = |index, decided_at| Proof {
        at: DigestAt {
            index,
            ..proof().at
        },
        decided_at,
        ..proof()
    };
    for (index, decided_at, open, voids) in [
        (15, None, true, false),
        (16, None, true, true),
        (16, Some(4), true, true),
        (15, None, false, false),
        (16, None, false, true),
        (16, Some(3), false, true),
        (16, Some(4), false, false),
        (99, Some(5), false, false),
    ] {
        let doubt = doubt(Some(4), open);
        assert_eq!(
            doubt.voids(&of(index, decided_at)),
            voids,
            "{index} {decided_at:?} {open}"
        );
    }
    // The later decision holds, an open one beside the same, and the lowest index of both.
    for (a, b, both) in [
        (
            doubt(None, true),
            doubt(Some(4), false),
            doubt(Some(4), false),
        ),
        (
            doubt(Some(4), false),
            doubt(Some(4), true),
            doubt(Some(4), true),
        ),
        (
            doubt(Some(4), true),
            doubt(Some(5), false),
            doubt(Some(5), false),
        ),
        (
            doubt(Some(5), false),
            Doubt {
                from: 9,
                ..doubt(Some(4), true)
            },
            Doubt {
                from: 9,
                ..doubt(Some(5), false)
            },
        ),
    ] {
        assert_eq!((a.and(b), b.and(a)), (both, both));
    }
}

#[test]
fn an_open_difference_is_neither_written_nor_read_of_replicas_that_do_not_differ() {
    let doubt = |open| {
        Some(Doubt {
            from: 2,
            decided_at: None,
            open,
        })
    };
    for (proving, open, fits) in [
        (Proving::NotYet, true, false),
        (Proving::NotYet, false, true),
        (Proving::Differ, true, true),
    ] {
        let mut w = PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
        let wrote = w.app(RowOf {
            proving,
            doubt: doubt(open),
            ..app("a", 9, None)
        });
        assert_eq!(wrote.is_ok(), fits, "{proving:?} {open}");
        let bytes = by_hand(&[three_entries()], |from, n| {
            let said = |r: &mut Row| (r.proving, r.doubt) = (proving, doubt(open));
            vec![head(&[], 1), row(from, n, said)]
        });
        if fits {
            let _frames = all(&bytes).unwrap();
        } else {
            refused(&bytes, "do not differ");
        }
    }
}

/// The log of an app fails after its first frame is written. The pack cannot be finished, as no
/// row would name that frame; one begun again without the app holds the others.
#[test]
fn an_app_that_fails_does_not_spoil_the_pack_of_the_others() {
    let healthy = entries(0, 5, 9);
    let long = entries(0, 6, 300_000);
    let failing = || {
        let rest = std::iter::once(Err(eyre::eyre!("the log does not read")));
        PieceOf {
            last: id(9),
            entries: Box::new(long.iter().cloned().map(Ok).chain(rest)),
            ..piece(None, &[], &[])
        }
    };
    let begin = || PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    let mut w = begin();
    w.app(app("a", 5, Some(piece(None, &healthy, &[]))))
        .unwrap();
    let e = w.app(app("b", 9, Some(failing()))).unwrap_err();
    assert!(e.to_string().contains("the log does not read"), "{e}");
    let e = w.app(app("c", 5, None)).unwrap_err();
    assert!(e.to_string().contains("after an app that failed"), "{e}");
    let e = w.finish().err().unwrap();
    assert!(e.to_string().contains("after an app that failed"), "{e}");

    let mut w = begin();
    w.app(app("a", 5, Some(piece(None, &healthy, &[]))))
        .unwrap();
    let bytes = w.finish().unwrap();
    let mut p = open(&bytes).unwrap();
    assert_eq!(contents(&mut p, 0).unwrap(), [Content::Entries(healthy)]);
}

/// The apps that fit are known before the pack is written, not when its table is.
#[test]
fn a_full_pack_says_so_and_can_still_be_finished_and_read() {
    let of = entries(0, 0, 1);
    let begin = || PackWriter::new(Vec::new(), &KEY, NAME, 29_720_000, 1, OWN).unwrap();
    let mut w = begin();
    let mut n = 0;
    while !w.full() {
        let name = format!("{n:064}");
        w.app(app(&name, 0, Some(piece(None, &of, &[])))).unwrap();
        n += 1;
    }
    assert!((20_000..MAX_APPS).contains(&n), "{n}: by the table's size");
    let bytes = w.finish().unwrap();
    let mut p = open(&bytes).unwrap();
    assert_eq!(p.rows.len(), n);
    assert_eq!(contents(&mut p, n - 1).unwrap(), [Content::Entries(of)]);

    let refused = |name: &str| {
        let mut w = begin();
        w.app(app("a", 0, None)).unwrap();
        w.app(app(name, 0, None)).unwrap_err().to_string()
    };
    assert!(refused("a").contains("once"));
    assert!(refused(&"a".repeat(TABLE_SPARE)).contains("too long"));
}

/// A pack by hand, sealed by who holds the key: `frames` as one piece's, then `table`.
fn by_hand(frames: &[(u8, Vec<u8>)], table: impl FnOnce(FrameAt, u64) -> Vec<Vec<u8>>) -> Vec<u8> {
    let mut out = FrameSink::new(Vec::new(), &KEY, (PACK_FORMAT, PACK), MAX_FRAME_BYTES).unwrap();
    let from = out.at();
    let context = of_piece(&history("a"), 0, id(0)).unwrap();
    for (kind, plain) in frames {
        out.frame(*kind, &context, plain).unwrap();
    }
    let (at, context) = (out.at(), of_table(NAME));
    let mut list = ListFrames::default();
    for item in table(from, frames.len() as u64) {
        assert!(list.push(&item).unwrap().is_none());
    }
    if let Some(frame) = list.end() {
        out.frame(TABLE, &context, &frame).unwrap();
    }
    out.finish(&context, Some(at)).unwrap()
}

/// The pack `name` whose one row, of the idle app `of`, needs a later release to read it.
pub(crate) fn with_a_later_row(key: &[u8; 32], name: &str, of: History) -> Vec<u8> {
    let mut out = FrameSink::new(Vec::new(), key, (PACK_FORMAT, PACK), MAX_FRAME_BYTES).unwrap();
    let (at, context) = (out.at(), of_table(name));
    let row = Row {
        of,
        committed: None,
        complete: false,
        at: None,
        guessed: false,
        confirmed_at: None,
        proving: Proving::NotYet,
        proof: None,
        needed_to_read: vec!["x".into()],
        pieces: Vec::new(),
        doubt: None,
    };
    let items = [head_of(name, &[], 1), calimero_cbor::to_vec(&row).unwrap()];
    out.frame(TABLE, &context, &list(&items)).unwrap();
    out.finish(&context, Some(at)).unwrap()
}

fn list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut list = ListFrames::default();
    for item in items {
        assert!(list.push(item).unwrap().is_none());
    }
    list.end().unwrap()
}

fn head(needed: &[&str], apps: u64) -> Vec<u8> {
    head_of(NAME, needed, apps)
}

fn head_of(name: &str, needed: &[&str], apps: u64) -> Vec<u8> {
    let (minute, node) = parse_name(name).unwrap();
    let head = Head {
        minute,
        node,
        merod: OWN.into(),
        needed_to_read: needed.iter().map(|n| (*n).to_owned()).collect(),
        apps,
    };
    calimero_cbor::to_vec(&head).unwrap()
}

fn row(from: FrameAt, frames: u64, edit: impl FnOnce(&mut Row)) -> Vec<u8> {
    let mut row = Row {
        of: history("a"),
        committed: Some(id(9)),
        complete: true,
        at: Some(APPLIED),
        guessed: false,
        confirmed_at: Some(CONFIRMED),
        proving: Proving::NotYet,
        proof: None,
        needed_to_read: Vec::new(),
        pieces: vec![Piece {
            offset: from.offset,
            position: from.position,
            frames,
            entries: 3,
            before: None,
            first: id(0),
            last: id(2),
            whole_parts: false,
            end: end(1),
        }],
        doubt: None,
    };
    edit(&mut row);
    calimero_cbor::to_vec(&row).unwrap()
}

fn three_entries() -> (u8, Vec<u8>) {
    let items: Vec<_> = (entries(0, 2, 9).iter())
        .map(|e| calimero_cbor::to_vec(e).unwrap())
        .collect();
    (ENTRIES, list(&items))
}

#[test]
fn what_a_later_release_adds_is_passed_over_unless_the_pack_needs_it() {
    let later = (99, b"unheard of".to_vec());
    let bytes = by_hand(
        &[later.clone(), three_entries(), later.clone()],
        |from, n| vec![head(&[], 1), row(from, n, |_| {})],
    );
    assert_eq!(all(&bytes).unwrap(), 1, "the entries alone");
    // It counts as a frame all the same.
    let bytes = by_hand(&[later, three_entries()], |from, _| {
        vec![head(&[], 1), row(from, 1, |_| {})]
    });
    refused(&bytes, "contradicts itself");
    let bytes = by_hand(&[three_entries()], |from, n| {
        vec![head(&["pieces of pieces"], 1), row(from, n, |_| {})]
    });
    let e = open(&bytes).err().unwrap();
    let needs = e.downcast_ref::<FileError>().unwrap();
    assert!(matches!(needs, FileError::NeedsLater(n) if n == "pieces of pieces"));

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Later {
        minute: u64,
        node: u64,
        merod: &'static str,
        apps: u64,
        unheard_of: u64,
    }
    let later = Later {
        minute: 29_720_000,
        node: 1,
        merod: OWN,
        apps: 0,
        unheard_of: 7,
    };
    let bytes = by_hand(&[], |_, _| vec![calimero_cbor::to_vec(&later).unwrap()]);
    assert_eq!(open(&bytes).unwrap().head.minute, 29_720_000);
}

#[test]
fn a_table_that_contradicts_itself_or_its_pieces_is_refused() {
    let with = |apps, edit: fn(&mut Row)| {
        by_hand(&[three_entries()], |from, n| {
            vec![head(&[], apps), row(from, n, edit)]
        })
    };
    assert_eq!(all(&with(1, |_| {})).unwrap(), 1);
    refused(&with(2, |_| {}), "not whole");
    let table = "contradicts itself";
    refused(&with(1, |r| r.pieces.clear()), table);
    refused(&with(1, |r| r.pieces.push(r.pieces[0].clone())), table);
    refused(&with(1, |r| r.pieces[0].offset += 1), table);
    refused(&with(1, |r| r.pieces[0].offset = u64::MAX), table);
    refused(&with(1, |r| r.pieces[0].position = 1), table);
    refused(&with(1, |r| r.pieces[0].frames = 0), table);
    refused(&with(1, |r| r.pieces[0].frames = u64::MAX), table);
    refused(&with(1, |r| r.pieces[0].entries = 0), table);
    refused(&with(1, |r| r.pieces[0].entries = u64::MAX), table);
    refused(&with(1, |r| r.pieces[0].last.index = 3), table);
    refused(
        &with(1, |r| r.pieces[0].before = Some(r.pieces[0].first)),
        table,
    );
    let shorter = |r: &mut Row| (r.pieces[0].entries, r.pieces[0].last) = (2, id(1));
    refused(&with(1, shorter), "not the one its table names");
    refused(&with(1, |r| r.of.app = "b".into()), "does not open");
    refused(&with(1, |r| r.of.founding = "f1".into()), "does not open");

    // Two pieces, the second one elsewhere, or with the frames of both in the first.
    let two = |edit: fn(&mut Piece, &mut Piece)| {
        by_hand(
            &[three_entries(), (DIGESTS, list(&[vec![1; 40]]))],
            |from, _| {
                let both = row(from, 1, |r| {
                    let mut second = r.pieces[0].clone();
                    second.position += 1;
                    (second.before, second.first, second.last) = (Some(id(2)), id(3), id(5));
                    edit(&mut r.pieces[0], &mut second);
                    r.pieces.push(second);
                });
                vec![head(&[], 1), both]
            },
        )
    };
    let second = |bytes: &[u8]| {
        let e = open(bytes).and_then(|mut p| p.piece(0, 1, |_| Ok(())));
        e.unwrap_err().to_string()
    };
    assert!(second(&two(|_, _| {})).contains("does not open"));
    refused(&two(|_, b| b.position = 0), table);
    refused(&two(|_, b| b.before = Some(id(1))), table);
    let overlaps = |_: &mut Piece, b: &mut Piece| {
        (b.before, b.first, b.entries) = (Some(id(1)), id(2), 4);
    };
    refused(&two(overlaps), table);
    let hole = |_: &mut Piece, b: &mut Piece| {
        (b.before, b.first, b.entries) = (Some(id(3)), id(4), 2);
    };
    refused(&two(hole), table);
    let far = two(|_, b| b.offset = u64::MAX);
    assert!(second(&far).contains("outside it"), "{}", second(&far));
    let none = two(|a, b| (a.frames, b.position, b.frames) = (2, a.position + 2, 0));
    assert!(second(&none).contains("not the one its table names"));

    refused(&with(1, |r| r.committed = None), table);
    refused(&with(1, |r| r.committed = Some(id(1))), table);
    let end = |r: &mut Row| (r.committed, r.complete) = (None, true);
    let idle = by_hand(&[], |_, _| {
        let one = row(FrameAt::default(), 0, |r| {
            r.pieces.clear();
            end(r);
        });
        vec![head(&[], 1), one]
    });
    refused(&idle, table);

    let twice = by_hand(&[], |_, _| {
        let idle = || row(FrameAt::default(), 0, |r| r.pieces.clear());
        vec![head(&[], 2), idle(), idle()]
    });
    refused(&twice, "an app twice");
    refused(&by_hand(&[], |_, _| Vec::new()), "no table");
    refused(&by_hand(&[], |_, _| vec![b"x".to_vec()]), "does not read");
}

#[test]
fn frames_that_are_not_what_their_kind_says_are_refused() {
    let read = |frames: &[(u8, Vec<u8>)]| {
        by_hand(frames, |from, n| vec![head(&[], 1), row(from, n, |_| {})])
    };
    let items = |from, to| {
        (entries(from, to, 9).iter())
            .map(|e| calimero_cbor::to_vec(e).unwrap())
            .collect::<Vec<_>>()
    };
    let hole = [items(0, 0), items(2, 2)].concat();
    refused(&read(&[(ENTRIES, list(&hole))]), "hole");
    refused(&read(&[(ENTRIES, list(&[vec![1]]))]), "does not read");
    refused(&read(&[(ENTRIES, vec![9])]), "is not one");
    refused(
        &read(&[three_entries(), (PARTS_ADDED, list(&[vec![1; 31]]))]),
        "part's name",
    );
    refused(
        &read(&[three_entries(), (DIGESTS, list(&[vec![1; 39]]))]),
        "digest in a pack",
    );
}

/// Also where this release could not even read its rows: that is not damage.
#[test]
fn a_pack_of_a_newer_release_is_named_so() {
    let by = |merod: &str| {
        by_hand(&[], |_, _| {
            let head = Head {
                minute: 1,
                node: 1,
                merod: merod.into(),
                needed_to_read: vec!["pieces of pieces".into()],
                apps: 1,
            };
            let row = b"what a row may be by then".to_vec();
            vec![calimero_cbor::to_vec(&head).unwrap(), row]
        })
    };
    for newer in ["1.0.1", "1.1.0-rc.1", "2.0.0"] {
        let e = open(&by(newer)).err().unwrap();
        let of = e.downcast_ref::<BackupError>().unwrap();
        assert!(
            matches!(of, BackupError::NewerRelease { backup, own, .. } if backup == newer && own == OWN),
            "{e}"
        );
    }
    for not_newer in [OWN, "0.9.0", "1.0.0-rc.50"] {
        let e = open(&by(not_newer)).err().unwrap();
        assert!(e.downcast_ref::<FileError>().is_some(), "{e}");
    }
}

#[test]
fn a_file_of_another_kind_or_format_is_named_so() {
    let file = |format, kind| {
        let kind = (format, kind);
        let out = FrameSink::new(Vec::new(), &KEY, kind, MAX_FRAME_BYTES).unwrap();
        let at = out.at();
        out.finish(&of_table(NAME), Some(at)).unwrap()
    };
    refused(&file(PACK_FORMAT, 1), "not a pack");
    let e = open(&file(PACK_FORMAT + 1, PACK)).err().unwrap();
    let format = e.downcast_ref::<FileError>().unwrap();
    assert!(
        matches!(format, FileError::Format { found: 2, reads: 1 }),
        "{e}"
    );
    refused(&file(PACK_FORMAT, PACK), "no table");
}

/// How a later release seals one organization's pieces under a key of its own: that app's row says
/// so. A release that does not know it reads the other apps, whatever that row's fields mean by
/// then, and names what it lacks for this one, idle or not.
#[test]
fn an_app_that_needs_a_later_release_is_refused_alone() {
    let sealed_otherwise = (ENTRIES, b"not to be read".to_vec());
    let bytes = by_hand(&[three_entries(), sealed_otherwise], |from, _| {
        let of = |name: &str, edit: fn(&mut Row)| {
            row(from, 1, |r| {
                r.of = history(name);
                r.needed_to_read = vec!["customer key".to_owned()];
                r.pieces[0].position += 1;
                edit(r);
            })
        };
        // By today's rules nothing in it fits but the place of its frames.
        let own_key = of("b", |r| {
            (r.committed, r.complete) = (None, true);
            r.proof = Some(Proof {
                voters: vec![],
                ..proof()
            });
            r.pieces[0].entries = 0;
            r.pieces[0].before = Some(id(9));
        });
        let idle = of("c", |r| r.pieces.clear());
        vec![head(&[], 3), row(from, 1, |_| {}), own_key, idle]
    });
    let mut p = open(&bytes).unwrap();
    assert_eq!(p.apps(), 3);
    assert_eq!(p.row(0).unwrap().of, history("a"));
    assert_eq!(contents(&mut p, 0).unwrap().len(), 1);
    for (n, name) in [(1, "b"), (2, "c")] {
        assert_eq!(p.named(n), Some(&history(name)));
        for e in [p.row(n).err().unwrap(), contents(&mut p, n).unwrap_err()] {
            let needs = e.downcast_ref::<FileError>().unwrap();
            assert!(matches!(needs, FileError::NeedsLater(n) if n == "customer key"));
        }
    }
    assert!(p.named(3).is_none() && p.row(3).is_err());

    // Its app has no other row, and its frames must fill their place, all the same.
    let twice = by_hand(&[three_entries()], |from, _| {
        let later = row(from, 1, |r| {
            r.pieces.clear();
            r.needed_to_read = vec!["x".into()];
        });
        vec![head(&[], 2), row(from, 1, |_| {}), later]
    });
    refused(&twice, "an app twice");
    let bytes = by_hand(&[three_entries()], |from, n| {
        let more = row(from, n + 1, |r| r.needed_to_read = vec!["x".into()]);
        vec![head(&[], 1), more]
    });
    let e = open(&bytes).err().unwrap().to_string();
    assert!(e.contains("contradicts itself"), "{e}");
}

#[test]
fn a_pack_has_a_name_of_its_own_that_says_its_minute_and_node() {
    let (one, other) = (new_name(9, 2).unwrap(), new_name(9, 2).unwrap());
    assert_ne!(one, other, "no name is used twice");
    assert_eq!(parse_name(&one), Some((9, 2)));
    let random = one.split('.').nth(2).unwrap();
    for no_pack in [
        "9.2.pack".to_owned(),
        format!("9.2.{}.pack", &random[1..]),
        format!("9.2.{}G.pack", &random[1..]),
        format!("09.2.{random}.pack"),
        format!("9.+2.{random}.pack"),
        format!("9.2.{random}.x.pack"),
        format!("9.2.{random}"),
    ] {
        assert_eq!(parse_name(&no_pack), None, "{no_pack}");
    }
    let begin = |name: &str| PackWriter::new(Vec::new(), &KEY, name, 9, 2, OWN);
    assert!(begin(&one).is_ok());
    for not_its_own in [
        "9.2.pack".to_owned(),
        new_name(8, 2).unwrap(),
        new_name(9, 1).unwrap(),
    ] {
        assert!(begin(&not_its_own).is_err(), "{not_its_own}");
    }
}

/// Whoever wrote it: the reader takes a pack only under such a name.
#[test]
fn a_pack_under_another_kind_of_name_is_refused() {
    let head = |minute| Head {
        minute,
        node: 1,
        merod: OWN.into(),
        needed_to_read: Vec::new(),
        apps: 0,
    };
    let opened = |name: &str, minute| {
        let mut out =
            FrameSink::new(Vec::new(), &KEY, (PACK_FORMAT, PACK), MAX_FRAME_BYTES).unwrap();
        let (at, context) = (out.at(), of_table(name));
        let mut list = ListFrames::default();
        assert!(list
            .push(&calimero_cbor::to_vec(&head(minute)).unwrap())
            .unwrap()
            .is_none());
        out.frame(TABLE, &context, &list.end().unwrap()).unwrap();
        let bytes = out.finish(&context, Some(at)).unwrap();
        Pack::open(Cursor::new(bytes), &KEY, name, OWN).map(|_| ())
    };
    opened(NAME, 29_720_000).unwrap();
    for (name, minute) in [("29720000.1.pack", 29_720_000), (NAME, 1)] {
        let e = opened(name, minute).unwrap_err().to_string();
        assert!(e.contains("not a pack's"), "{e}");
    }
}
