//! A state built from sealed backups ([`crate::backup::build`]) is the one the app had, entry for
//! entry of a real log, and nothing is given out when it is not.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use calimero_log::machine::replay::REPLAY_MEMORY;
use calimero_log::testing::{entry, members};
use calimero_log::types::{Entry, LogId};
use calimero_log::{DigestAt, Replay, StateDigest, DIGEST_VERSION};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::backup::build::{
    Asked, Build, BuildError, Builds, Built, Room, Turn, Unread, Unreads, PIECES,
};
use crate::backup::chain::Want;
use crate::backup::copy::{self, Copy, CopyManifest};
use crate::backup::pack::{Doubt, End, History, PackWriter, PieceOf, Proof, Proving, RowOf};

const KEY: [u8; 32] = [7; 32];
const OWN: &str = "1.0.0";
const GROUP: u64 = 5;
const LAST: u64 = 40;
const UPLOAD: u64 = 26;
const PACK_1: &str = "1.1.0000000000000000.pack"; // node 1's pack of the first minute, as `Ran::pack` names it
const PACK_2: &str = "2.1.0000000000000000.pack";
const LANES: usize = 4; // cases built side by side: each mostly waits for the disk

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// An app that ran: its log, and its digest and rows after each entry.
struct Ran {
    entries: Vec<Entry>,
    digests: Vec<StateDigest>,
    rows: Vec<Rows>,
}

fn ran() -> Ran {
    let mut entries = vec![members(0, 0, vec![[1, 2, 3].into()])];
    entries.push(entry(1, 1, Some(init(0))));
    for i in 2..=LAST {
        let writes = vec![
            w(&format!("k{}", i % 7), &format!("v{i}")),
            w("last", &i.to_string()),
        ];
        // Every seventh is no command, as after an election; one adds a file.
        let cmd = (i % 7 != 3).then(|| {
            if i == UPLOAD {
                let uploaded = ComponentCmd::File {
                    mark: mark(9),
                    ts_ms: 1,
                    key: Some("upload".into()),
                    uploader: None,
                };
                return enc(&uploaded).unwrap();
            }
            call(i - 1, Some(&format!("key{i}")), writes)
        });
        entries.push(entry(1, i, cmd));
    }
    ran_through(entries)
}

/// The app after each entry of a log.
fn ran_through(entries: Vec<Entry>) -> Ran {
    let dir = tempfile::tempdir().unwrap();
    let machine = AppMachine::new("app".into());
    let mut live = Replay::new(dir.path(), &KEY, GROUP, machine, REPLAY_MEMORY).unwrap();
    let (mut digests, mut rows) = (Vec::new(), Vec::new());
    for e in &entries {
        live.apply(vec![e.clone()]).unwrap();
        digests.push(live.stands_at().unwrap().1);
        let mut here = Vec::new();
        let each = |k: &[u8], v: &[u8]| {
            here.push((k.to_vec(), v.to_vec()));
            Ok(true)
        };
        live.state().scan(&[], each).unwrap();
        rows.push(here);
    }
    Ran {
        entries,
        digests,
        rows,
    }
}

/// When entry `index` was applied, as the packs of [`backed_up`] have it.
fn applied(index: u64) -> u64 {
    match index {
        0..=4 => 10,
        5..=12 => 70,
        13..=29 => 130,
        _ => 250,
    }
}

impl Ran {
    fn id(&self, index: u64) -> LogId {
        self.entries[usize::try_from(index).unwrap()].log_id
    }

    fn at(&self, index: u64) -> DigestAt {
        DigestAt {
            index,
            digest: self.digests[usize::try_from(index).unwrap()],
        }
    }

    fn proof(&self, index: u64) -> Proof {
        Proof {
            at: self.at(index),
            digest_version: DIGEST_VERSION,
            agreed: [1, 2].into(),
            voters: vec![[1, 2, 3].into()],
            decided_at: None,
        }
    }

    /// Node 1's copy, proven at its own entry. Answers its name.
    fn copy_at(&self, dir: &Path, index: u64) -> String {
        self.copy_by(dir, 1, index, index)
    }

    /// The copy of `node` at `index`, with a proof of entry `proven_at`. Answers its name.
    fn copy_by(&self, dir: &Path, node: u64, index: u64, proven_at: u64) -> String {
        let rows = &self.rows[usize::try_from(index).unwrap()];
        let manifest = self.manifest(node, index, self.at(index).digest);
        let name = copy::write(dir, &KEY, manifest, |out| {
            rows.iter().try_for_each(|(k, v)| out.row(k, v))
        })
        .unwrap();
        let copy = Copy::find(dir, &KEY, "app", &name, OWN).unwrap();
        copy.put_proof(&KEY, &self.proof(proven_at)).unwrap();
        name
    }

    /// Node 2's copy said to be at `index`, of the state `rows`, which nothing proves.
    fn wrong_copy(&self, dir: &Path, index: u64, rows: &Rows) -> String {
        self.wrong_copy_by(dir, 2, index, rows)
    }

    fn wrong_copy_by(&self, dir: &Path, node: u64, index: u64, rows: &Rows) -> String {
        let of = |d: StateDigest, (k, v): &(Vec<u8>, Vec<u8>)| d.plus(StateDigest::of_row(k, v));
        let digest = rows.iter().fold(StateDigest::default(), of);
        copy::write(dir, &KEY, self.manifest(node, index, digest), |out| {
            rows.iter().try_for_each(|(k, v)| out.row(k, v))
        })
        .unwrap()
    }

    fn manifest(&self, node: u64, index: u64, digest: StateDigest) -> CopyManifest {
        CopyManifest {
            format: 2,
            merod: OWN.into(),
            release: "test".into(),
            node,
            of: history(),
            last: self.id(index),
            digest,
            digest_version: DIGEST_VERSION,
            state_bytes: 0,
            state_rows: 0,
            at: applied(index),
            guessed: false,
            confirmed_at: None,
            file_bytes: 0,
            sha256: String::new(),
            needed_to_read: Vec::new(),
        }
    }

    /// The pack of `minute`: entries `from` to `to`, or none, of a log committed up to `to`.
    fn pack(&self, dir: &Path, minute: u64, from: Option<u64>, to: u64) {
        self.pack_as(dir, minute, from, to, &Says::default());
    }

    fn pack_as(&self, dir: &Path, minute: u64, from: Option<u64>, to: u64, says: &Says) {
        std::fs::create_dir_all(dir.join(PIECES)).unwrap();
        let node = says.node.unwrap_or(1);
        let random = says.random;
        let name = format!("{minute}.{node}.{random:016x}.pack");
        let merod = says.merod.unwrap_or(OWN);
        let mut out = PackWriter::new(Vec::new(), &KEY, &name, minute, node, merod).unwrap();
        let range = |from: u64| usize::try_from(from).unwrap()..=usize::try_from(to).unwrap();
        let clock = minute * 60 + 10;
        let at = from.map_or(applied(to).min(clock), |_| clock);
        let piece = from.map(|from| PieceOf {
            before: Some(self.id(from - 1)),
            last: self.id(to),
            entries: Box::new(self.entries[range(from)].iter().cloned().map(Ok)),
            added: &[],
            removed: &[],
            whole_parts: false,
            digests: &says.digests,
            end: End {
                digest_before: says.before.or(Some(self.at(from - 1).digest)),
                digest: says.end.unwrap_or(self.at(to).digest),
                digest_version: DIGEST_VERSION,
                state_bytes: 1_000,
                state_rows: says.rows.unwrap_or(1),
                at,
                guessed: false,
            },
        });
        let proof = says.proof.clone().unwrap_or_else(|| self.proof(to));
        if !says.unnamed {
            out.app(RowOf {
                of: History {
                    group: says.group.unwrap_or(GROUP),
                    ..history()
                },
                committed: says.committed.or(Some(self.id(to))),
                complete: !says.open,
                at: Some(at),
                guessed: false,
                confirmed_at: (!says.open).then_some(minute * 60 + 40),
                proving: if says.doubt.is_some_and(|d| d.open) {
                    Proving::Differ
                } else {
                    Proving::Proven
                },
                proof: Some(proof),
                piece,
                doubt: says.doubt,
            })
            .unwrap();
        }
        // Another app in the same pack is none of this one's business.
        let of = History {
            app: "other".into(),
            ..history()
        };
        out.app(RowOf {
            of,
            committed: None,
            complete: false,
            at: None,
            guessed: false,
            confirmed_at: None,
            proving: Proving::NotYet,
            proof: None,
            piece: None,
            doubt: None,
        })
        .unwrap();
        std::fs::write(dir.join(PIECES).join(&name), out.finish().unwrap()).unwrap();
    }
}

/// What a pack says otherwise than the app's log would.
#[derive(Default)]
struct Says {
    node: Option<u64>,
    /// The random part of the pack's name.
    random: u64,
    merod: Option<&'static str>,
    before: Option<StateDigest>,
    end: Option<StateDigest>,
    proof: Option<Proof>,
    doubt: Option<Doubt>,
    /// Another log of the app than the one of [`history`].
    group: Option<u64>,
    /// The pack does not name the app.
    unnamed: bool,
    /// The entry it calls the last committed one.
    committed: Option<LogId>,
    /// Whether its log may go on in that minute.
    open: bool,
    rows: Option<u64>,
    /// What its writer recorded on the way.
    digests: Vec<DigestAt>,
}

fn history() -> History {
    History {
        app: "app".into(),
        group: GROUP,
        founding: "f0".into(),
    }
}

/// A backup directory: a copy at 4, and minutes 1 to 4 of 5-12, 13-29, none, 30-40.
fn backed_up(ran: &Ran) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let _name = ran.copy_at(dir.path(), 4);
    ran.pack(dir.path(), 1, Some(5), 12);
    ran.pack(dir.path(), 2, Some(13), 29);
    ran.pack(dir.path(), 3, None, 29);
    ran.pack(dir.path(), 4, Some(30), 40);
    dir
}

fn build_in(dir: &Path, to: &Path, minute: u64, room: Room) -> Result<Built, BuildError> {
    let want = Want {
        minute,
        ..Want::default()
    };
    build_as(dir, to, &want, room)
}

/// Builds `minute` for a caller who takes a state that nothing proves.
fn build_unproven(dir: &Path, to: &Path, minute: u64) -> Result<Built, BuildError> {
    let want = Want {
        minute,
        founding: None,
        unproven: true,
    };
    build_as(dir, to, &want, Room::default())
}

fn build_as(dir: &Path, to: &Path, want: &Want, room: Room) -> Result<Built, BuildError> {
    build_on(
        &Builds::default().start(asked()).unwrap(),
        dir,
        to,
        want,
        room,
    )
}

fn build_on(
    turn: &Turn<'_>,
    dir: &Path,
    to: &Path,
    want: &Want,
    room: Room,
) -> Result<Built, BuildError> {
    Build {
        dir,
        cluster_key: &KEY,
        app: "app",
        want,
        own: OWN,
        release: "test",
        node: 1,
        to,
        stopping: &CancellationToken::new(),
        until: later(),
        known: &[],
    }
    .run(turn, room)
}

/// When no build of a test ends.
fn later() -> Instant {
    Instant::now() + Duration::from_secs(3600)
}

fn asked() -> Asked {
    Asked {
        app: "app".into(),
        minute: 0,
        since: 0,
        searching: false,
    }
}

/// Builds `minute`, which must fail and leave nothing behind.
fn refused(dir: &Path, minute: u64) -> BuildError {
    let to = tempfile::tempdir().unwrap();
    let e = build_in(dir, to.path(), minute, Room::default()).unwrap_err();
    assert_eq!(files(to.path()), Vec::<String>::new(), "{e}");
    e
}

/// Every file below `dir`.
fn files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for f in std::fs::read_dir(dir).unwrap() {
        let path = f.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            out.push(path.to_string_lossy().into_owned());
        }
    }
    out
}

/// A directory with the same files as `dir`.
fn cloned(dir: &Path) -> tempfile::TempDir {
    let to = tempfile::tempdir().unwrap();
    for file in files(dir) {
        let path = to.path().join(Path::new(&file).strip_prefix(dir).unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _bytes = std::fs::copy(&file, path).unwrap();
    }
    to
}

/// The rows of a built backup, read as a restore reads them.
fn rows_of_built(to: &Path, built: &Built) -> Rows {
    let found = crate::backup::find(to, &KEY, "app", &built.name).unwrap();
    assert_eq!(found.sha256, built.sha256);
    assert_eq!(found.format(), 1, "every release's restore takes it");
    let mut rows = Vec::new();
    calimero_log::read_snapshot_file(&KEY, GROUP, &found.snapshot_id, &found.path, |k, v| {
        rows.push((k.to_vec(), v.to_vec()));
        Ok(())
    })
    .unwrap();
    rows
}

#[test]
fn each_minute_gives_the_rows_the_app_had() {
    let ran = ran();
    let dir = backed_up(&ran);
    for (minute, end) in [(1, 12), (2, 29), (3, 29), (4, 40)] {
        let to = tempfile::tempdir().unwrap();
        let built = build_in(dir.path(), to.path(), minute, Room::default()).unwrap();
        assert_eq!((built.plan.minute, built.plan.end), (minute, ran.id(end)));
        assert!(built.plan.proven && built.unread.files.is_empty());
        assert_eq!(
            (
                built.plan.copy.manifest.of.clone(),
                built.plan.end_at,
                built.newest
            ),
            (history(), applied(end), 4)
        );
        let found = crate::backup::find(to.path(), &KEY, "app", &built.name).unwrap();
        assert!(!found.is_unproven());
        let m = found.manifest.unwrap();
        assert_eq!((m.merod.as_str(), m.release.as_str()), (OWN, "test"));
        assert_eq!((m.written_at, m.node, m.group), (minute * 60, 1, GROUP));
        let had = &ran.rows[usize::try_from(end).unwrap()];
        assert!(rows_of_built(to.path(), &built) == *had, "minute {minute}");
        assert_eq!(files(to.path()).len(), 2, "the backup and its manifest");
    }
}

/// Timers, an upgrade, secret changes, jobs, egress, exports and every other kind of entry come out
/// of a pack as the app applied them: at the end of the log, and with the last entry left out.
#[test]
fn a_state_is_built_over_every_kind_of_entry() {
    for (n, w) in super::replays::every_kind().iter().enumerate() {
        let ran = ran_through(w.r.log.whole());
        let live = super::state_rows(&w.r);
        assert!(ran.rows.last() == Some(&live), "log {n} is the app's");
        let last = u64::try_from(ran.entries.len()).unwrap() - 1;
        // An app of no rows yet has no copy to start from.
        let first = ran.rows.iter().position(|rows| !rows.is_empty()).unwrap();
        let first = u64::try_from(first).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let _name = ran.copy_at(dir.path(), first);
        ran.pack(dir.path(), 1, Some(first + 1), last - 1);
        ran.pack(dir.path(), 2, Some(last), last);
        for (minute, end) in [(1, last - 1), (2, last)] {
            let to = tempfile::tempdir().unwrap();
            let built = build_in(dir.path(), to.path(), minute, Room::default()).unwrap();
            assert_eq!((built.plan.end, built.plan.proven), (ran.id(end), true));
            let had = &ran.rows[usize::try_from(end).unwrap()];
            assert!(rows_of_built(to.path(), &built) == *had, "log {n}, {end}");
        }
    }
}

/// The proof stands after the end: the replay goes on to it, and the state given is the end's.
#[test]
fn a_state_proven_later_is_still_the_one_of_its_minute() {
    let ran = ran();
    let dir = backed_up(&ran);
    let says = Says {
        proof: Some(ran.proof(8)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 1, Some(5), 12, &says);
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 1, Room::default()).unwrap();
    assert!(built.plan.proven);
    assert!(rows_of_built(to.path(), &built) == ran.rows[12]);

    // And that later proof is of another state.
    let mut other = ran.proof(29);
    other.at.digest = ran.at(28).digest;
    let says = Says {
        proof: Some(other),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(13), 29, &says);
    ran.pack_as(dir.path(), 3, None, 29, &says);
    let e = refused(dir.path(), 1);
    assert!(
        matches!(e, BuildError::NotTheState { index: 29, .. }),
        "{e}"
    );
    assert!(e.to_string().contains("replicas agreed on another"), "{e}");

    // That proof is good, and what the writer recorded on the way to it is not.
    let says = Says {
        end: Some(ran.at(28).digest),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(13), 29, &says);
    ran.pack(dir.path(), 3, None, 29);
    let e = refused(dir.path(), 1);
    assert!(e.to_string().contains("the node that wrote it"), "{e}");
}

/// Two nodes wrote packs: the minute one of them names ends in the middle of the other's piece.
#[test]
fn a_minute_that_ends_inside_a_piece_gives_the_state_there() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let _name = ran.copy_at(dir.path(), 4);
    let early = Says {
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 1, None, 12, &early);
    ran.pack(dir.path(), 2, Some(5), 29);
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 1, Room::default()).unwrap();
    assert_eq!((built.plan.end, built.plan.proven), (ran.id(12), true));
    assert!(rows_of_built(to.path(), &built) == ran.rows[12]);

    // What it calls the end is another entry than the one that stands there.
    let other = Says {
        committed: Some(entry(2, 12, None).log_id),
        ..early
    };
    ran.pack_as(dir.path(), 1, None, 12, &other);
    // By a term that began later the second minute would end before the first.
    let open = Says {
        open: true,
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(5), 29, &open);
    let e = refused(dir.path(), 1);
    assert!(
        matches!(e, BuildError::NotTheState { index: 12, .. }),
        "{e}"
    );
    assert!(e.to_string().contains("another entry stands there"), "{e}");
}

/// Nothing proves the end, and the caller accepts that: what the writer recorded is still found.
#[test]
fn an_unproven_state_is_compared_with_what_its_writer_recorded() {
    let ran = ran();
    let want = Want {
        minute: 4,
        founding: None,
        unproven: true,
    };
    for (end, good) in [(None, true), (Some(ran.at(7).digest), false)] {
        let dir = backed_up(&ran);
        let says = Says {
            proof: Some(ran.proof(29)),
            end,
            ..Says::default()
        };
        ran.pack_as(dir.path(), 4, Some(30), 40, &says);
        let to = tempfile::tempdir().unwrap();
        let build = Build {
            dir: dir.path(),
            cluster_key: &KEY,
            app: "app",
            want: &want,
            own: OWN,
            release: "test",
            node: 1,
            to: to.path(),
            stopping: &CancellationToken::new(),
            until: later(),
            known: &[],
        };
        let built = build.run(&Builds::default().start(asked()).unwrap(), Room::default());
        assert_eq!(
            built.as_ref().is_ok_and(|b| !b.plan.proven),
            good,
            "{built:?}"
        );
        if let Ok(b) = &built {
            // Its name says so to whoever signs the restore.
            assert!(b.name.ends_with("-unproven.snap"), "{}", b.name);
            let found = crate::backup::find(to.path(), &KEY, "app", &b.name).unwrap();
            assert!(found.is_unproven());
            assert!(rows_of_built(to.path(), b) == ran.rows[40]);
        }
        if let Err(e) = built {
            assert_eq!(e.code(), "BAD_BACKUP");
            assert!(e.to_string().contains("at entry 40, the node"), "{e}");
        }
    }
}

#[test]
fn a_digest_that_differs_anywhere_on_the_way_gives_nothing() {
    let ran = ran();
    let wrong = Some(ran.at(7).digest);
    for (says, index, what) in [
        (
            Says {
                end: wrong,
                ..Says::default()
            },
            12,
            "that wrote it had another state",
        ),
        (
            Says {
                before: wrong,
                ..Says::default()
            },
            4,
            "began from another state",
        ),
        (
            Says {
                proof: Some(Proof {
                    at: DigestAt {
                        index: 9,
                        digest: ran.at(7).digest,
                    },
                    ..ran.proof(9)
                }),
                ..Says::default()
            },
            9,
            "replicas agreed on another state",
        ),
    ] {
        let dir = backed_up(&ran);
        ran.pack_as(dir.path(), 1, Some(5), 12, &says);
        // The minute asked is a later one: what is wrong lies on the way.
        let e = refused(dir.path(), 4);
        assert_eq!(e.code(), "BAD_BACKUP");
        assert!(e.to_string().contains(&format!("at entry {index}")), "{e}");
        assert!(e.to_string().contains(what), "{e}");
        // What the replicas agreed on is never set aside.
        let by_replicas = matches!(e, BuildError::NotTheState { .. });
        assert_eq!(by_replicas, what.contains("replicas"), "{e}");
        assert_eq!(
            e.to_string().contains("pieces/1.1.0000000000000000.pack"),
            !by_replicas
        );
    }
}

#[test]
fn a_file_that_does_not_read_is_named_and_never_passed_over_in_silence() {
    let ran = ran();
    let dir = backed_up(&ran);
    let pack = |n: u64| {
        dir.path()
            .join(PIECES)
            .join(format!("{n}.1.0000000000000000.pack"))
    };
    let whole = std::fs::read(pack(2)).unwrap();
    std::fs::write(pack(2), &whole[..whole.len() - 1]).unwrap();
    let e = refused(dir.path(), 4);
    assert_eq!(e.code(), "BACKUP_GAP", "{e}");
    assert!(
        e.to_string().contains("pieces/2.1.0000000000000000.pack: "),
        "{e}"
    );
    // A minute that does without it is had, and it is named all the same.
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 1, Room::default()).unwrap();
    assert_eq!(built.unread.files.len(), 1);
    assert_eq!(
        built.unread.files[0].file,
        "pieces/2.1.0000000000000000.pack"
    );

    // Changed past its table, it is found while it is replayed.
    let mut changed = whole.clone();
    changed[48 + 40] ^= 1;
    std::fs::write(pack(2), &changed).unwrap();
    let e = refused(dir.path(), 4);
    assert!(matches!(e, BuildError::NoOther { .. }), "{e}");
    assert_eq!(e.code(), "BAD_BACKUP");
    std::fs::write(pack(2), &whole).unwrap();
    // One still being written is no pack yet.
    std::fs::write(
        dir.path().join(PIECES).join(".5.1.0000000000000000.pack"),
        b"x",
    )
    .unwrap();
    std::fs::write(
        dir.path()
            .join(PIECES)
            .join("5.1.0000000000000000.pack.tmp"),
        b"x",
    )
    .unwrap();
    let to = tempfile::tempdir().unwrap();
    assert!(build_in(dir.path(), to.path(), 4, Room::default())
        .unwrap()
        .unread
        .files
        .is_empty());
}

/// A pipe with no writer would keep the build waiting for as long as the node runs.
#[test]
fn a_pipe_where_a_backup_should_be_is_named_and_not_waited_for() {
    let ran = ran();
    let dir = backed_up(&ran);
    let file = format!("{PIECES}/2.1.0000000000000000.pack");
    let path = dir.path().join(&file);
    std::fs::remove_file(&path).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&path).status();
    assert!(made.unwrap().success());
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 1, Room::default()).unwrap();
    assert_eq!(built.unread.files.len(), 1);
    let unread = &built.unread.files[0];
    assert_eq!(
        (&*unread.file, &*unread.why),
        (&*file, "it is not a plain file")
    );
}

/// A copy whose proof is damaged is still a copy: only who accepts an unproven state gets one.
#[test]
fn a_damaged_proof_costs_the_proof_and_not_the_copy() {
    let ran = ran();
    let dir = backed_up(&ran);
    let is_proof = |f: &String| f.ends_with(".proof");
    let proof = files(dir.path()).into_iter().find(is_proof).unwrap();
    std::fs::write(&proof, b"x").unwrap();
    let e = refused(dir.path(), 4);
    assert_eq!(e.code(), "NOT_PROVEN", "{e}");
    assert!(e.to_string().contains(".proof: "), "{e}");
    let to = tempfile::tempdir().unwrap();
    let want = Want {
        minute: 4,
        founding: None,
        unproven: true,
    };
    let build = Build {
        dir: dir.path(),
        cluster_key: &KEY,
        app: "app",
        want: &want,
        own: OWN,
        release: "test",
        node: 1,
        to: to.path(),
        stopping: &CancellationToken::new(),
        until: later(),
        known: &[],
    };
    let built = build
        .run(&Builds::default().start(asked()).unwrap(), Room::default())
        .unwrap();
    assert!(!built.plan.proven && built.unread.files.len() == 1);
    assert!(rows_of_built(to.path(), &built) == ran.rows[40]);
}

#[test]
fn a_pack_of_a_newer_release_is_said_to_be_one() {
    let ran = ran();
    let dir = backed_up(&ran);
    let says = Says {
        merod: Some("1.0.1"),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(13), 29, &says);
    let e = refused(dir.path(), 4);
    assert_eq!(e.code(), "BACKUP_FROM_NEWER_RELEASE", "{e}");
    assert!(e.to_string().contains("written by merod 1.0.1"), "{e}");
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 1, Room::default()).unwrap();
    assert!(built.unread.files[0].why.contains("written by merod 1.0.1"));
}

/// Before anything is written: the need and the room are said.
#[test]
fn a_state_that_does_not_fit_is_refused_first() {
    const MIB: u64 = 1 << 20;
    let ran = ran();
    let dir = backed_up(&ran);
    let to = tempfile::tempdir().unwrap();
    let with = |memory, disk| {
        let room = Room { memory, disk };
        build_in(dir.path(), to.path(), 4, room)
    };
    let e = with(Some(391 * MIB), None).unwrap_err();
    assert!(
        matches!(
            e,
            BuildError::TooLarge {
                what: "memory",
                need: 392,
                room: 391,
                ..
            }
        ),
        "{e}"
    );
    assert_eq!(e.code(), "BUILD_TOO_LARGE");
    let e = with(None, Some(1)).unwrap_err();
    assert!(
        matches!(e, BuildError::TooLarge { what: "disk", .. }),
        "{e}"
    );
    assert_eq!(files(to.path()), Vec::<String>::new());
    // With a smaller cache it does.
    let _built = with(Some(393 * MIB), Some(356 * MIB)).unwrap();

    // Many small rows take far more than their bytes, also when only a piece on the way has them.
    let says = Says {
        rows: Some(10_000_000),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(13), 29, &says);
    let e = with(Some(5_200 * MIB), None).unwrap_err();
    assert!(e.to_string().contains("of memory"), "{e}");
    let e = with(None, Some(2_050 * MIB)).unwrap_err();
    assert!(e.to_string().contains("of disk"), "{e}");
    let _built = with(Some(5_300 * MIB), Some(2_160 * MIB)).unwrap();

    let inside = dir.path().join("built");
    let e = build_in(dir.path(), &inside, 4, Room::default()).unwrap_err();
    assert!(e.to_string().contains("into the backup directory"), "{e}");
    assert!(!inside.exists());
}

#[test]
fn one_state_is_built_at_a_time_and_what_a_crash_left_is_cleared() {
    let ran = ran();
    let dir = backed_up(&ran);
    let to = tempfile::tempdir().unwrap();
    let left = to.path().join(".app.build");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("CURRENT"), b"of a store cut short").unwrap();
    let want = Want {
        minute: 4,
        ..Want::default()
    };
    let build = Build {
        dir: dir.path(),
        cluster_key: &KEY,
        app: "app",
        want: &want,
        own: OWN,
        release: "test",
        node: 1,
        to: to.path(),
        stopping: &CancellationToken::new(),
        until: later(),
        known: &[],
    };
    let builds = Builds::default();
    let results: Vec<_> = std::thread::scope(|s| {
        let run = || {
            let one = builds.start(asked()).map_err(|e| e.code())?;
            build.run(&one, Room::default()).map_err(|e| e.code())
        };
        let all: Vec<_> = (0..8).map(|_| s.spawn(run)).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let mut by_code = BTreeMap::<&str, usize>::new();
    for r in &results {
        *by_code
            .entry(r.as_ref().map_or_else(|c| *c, |_| "built"))
            .or_default() += 1;
    }
    assert!(by_code["built"] >= 1, "{by_code:?}");
    assert!(by_code
        .keys()
        .all(|c| ["built", "BUILD_IN_PROGRESS"].contains(c)));
    assert!(by_code.contains_key("BUILD_IN_PROGRESS"), "{by_code:?}");
    assert!(!left.exists());
}

/// A stop or an error while the backup is written leaves nothing that no later build clears.
#[test]
fn a_result_cut_short_lies_among_what_the_build_clears() {
    let ran = ran();
    let dir = backed_up(&ran);
    let to = tempfile::tempdir().unwrap();
    let written_in = [to.path().join(".app.build/built"), to.path().to_owned()];
    for at in &written_in {
        crate::testing::slow_backup_files(at, std::time::Duration::from_secs(60));
    }
    let e = std::thread::scope(|s| {
        let build = s.spawn(|| build_in(dir.path(), to.path(), 4, Room::default()));
        let began = std::time::Instant::now();
        let waits = || (written_in.iter()).any(|at| crate::testing::backup_file_waiting(at));
        while !waits() && began.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let beside: Vec<_> = (std::fs::read_dir(to.path()).unwrap())
            .map(|e| e.unwrap().file_name())
            .collect();
        // The write goes on without its file, and so fails.
        let _gone = std::fs::remove_dir_all(written_in[0].join("app"));
        for at in &written_in {
            crate::testing::heal_backup_files(at);
        }
        let built = build.join().unwrap();
        assert_eq!(
            beside,
            [".app.build"],
            "all of it is in the scratch directory"
        );
        built.unwrap_err()
    });
    assert_eq!(e.code(), "INTERNAL", "{e}");
    assert_eq!(std::fs::read_dir(to.path()).unwrap().count(), 0);
}

#[test]
fn a_build_ends_with_the_node() {
    let ran = ran();
    let dir = backed_up(&ran);
    let to = tempfile::tempdir().unwrap();
    let stopping = CancellationToken::new();
    stopping.cancel();
    let want = Want {
        minute: 4,
        ..Want::default()
    };
    let build = Build {
        dir: dir.path(),
        cluster_key: &KEY,
        app: "app",
        want: &want,
        own: OWN,
        release: "test",
        node: 1,
        to: to.path(),
        stopping: &stopping,
        until: later(),
        known: &[],
    };
    let e = build.run(&Builds::default().start(asked()).unwrap(), Room::default());
    assert_eq!(e.unwrap_err().code(), "NODE_STOPPING");
    assert_eq!(files(to.path()), Vec::<String>::new());
}

/// The copies at 4 and 12 are proven: a later minute starts from the second.
#[test]
fn a_full_copy_that_does_not_read_is_named_and_an_older_one_taken() {
    let ran = ran();
    let dir = backed_up(&ran);
    let app_dir = dir.path().join("app");
    let first = copy::names(&app_dir).unwrap().remove(0);
    let name = ran.copy_at(dir.path(), 12);
    let file = app_dir.join(&name);
    let whole = std::fs::read(&file).unwrap();
    let mut changed = whole.clone();
    changed[60] ^= 1;
    let built_without = |why: &str| {
        let to = tempfile::tempdir().unwrap();
        let built = build_in(dir.path(), to.path(), 4, Room::default()).unwrap();
        assert_eq!(built.unread.files.len(), 1, "{:?}", built.unread);
        assert_eq!(built.unread.files[0].file, format!("app/{name}"));
        assert!(
            built.unread.files[0].why.contains(why),
            "{:?}",
            built.unread
        );
        assert!(built.plan.proven && rows_of_built(to.path(), &built) == ran.rows[40]);
        assert_eq!(files(to.path()).len(), 2);
    };
    std::fs::remove_file(&file).unwrap();
    built_without("no backup");
    std::fs::write(&file, &changed).unwrap();
    built_without("not the one its manifest names");
    // Its manifest is of the changed file: only loading it shows what it is.
    copy::reseal(dir.path(), &KEY, &name, |_| ());
    built_without("");
    copy::reseal(dir.path(), &KEY, &name, |m| m.merod = "1.0.1".into());
    built_without("written by merod 1.0.1");

    // Nothing else gives the minute: it is a bad backup, and no fault of the node.
    copy::reseal(dir.path(), &KEY, &name, |m| m.merod = OWN.into());
    std::fs::remove_file(app_dir.join(&first)).unwrap();
    let e = refused(dir.path(), 4);
    assert!(matches!(e, BuildError::NoOther { .. }), "{e}");
    assert_eq!(e.code(), "BAD_BACKUP");
    for name in [&first, &name] {
        assert!(e.to_string().contains(name.as_str()), "{e}");
    }
}

/// Whoever wrote it, a digest at the end is compared, and so are those its writer recorded.
#[test]
fn every_digest_at_hand_of_the_way_is_compared() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let _name = ran.copy_at(dir.path(), 4);
    let wrong = |index| DigestAt {
        digest: ran.at(7).digest,
        ..ran.at(index)
    };
    // The minute ends at 20, inside the piece that is replayed.
    let long = |digests| {
        let says = Says {
            digests,
            ..Says::default()
        };
        ran.pack_as(dir.path(), 2, Some(5), 40, &says);
    };
    long(vec![ran.at(16), ran.at(32)]);
    ran.pack(dir.path(), 1, Some(5), 20);
    let without = |pack: Option<&str>| {
        let to = tempfile::tempdir().unwrap();
        let built = build_in(dir.path(), to.path(), 1, Room::default()).unwrap();
        assert!(built.plan.proven && built.plan.end == ran.id(20));
        assert!(rows_of_built(to.path(), &built) == ran.rows[20]);
        let named: Vec<_> = built.unread.files.iter().map(|u| u.file.clone()).collect();
        assert_eq!(
            named,
            pack.map(|p| format!("pieces/{p}"))
                .into_iter()
                .collect::<Vec<_>>()
        );
        built
            .unread
            .files
            .first()
            .map(|u| u.why.clone())
            .unwrap_or_default()
    };
    let _none = without(None);
    // The writer of the piece replayed first is wrong: the other's gives the minute.
    long(vec![wrong(16), ran.at(32)]);
    let why = without(Some("2.1.0000000000000000.pack"));
    assert!(why.contains("at entry 16, the node that wrote it"), "{why}");
    // Of an entry past the end, which was not replayed.
    long(vec![ran.at(16), wrong(32)]);
    let _none = without(None);

    // The other node's piece that ends there, which is not the one replayed.
    long(vec![]);
    let says = Says {
        end: Some(ran.at(7).digest),
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 1, Some(5), 20, &says);
    let why = without(Some("1.1.0000000000000000.pack"));
    assert!(why.contains("at entry 20, the node that wrote it"), "{why}");
    // Both writers are wrong, each elsewhere: both are named, and nothing is given.
    long(vec![wrong(16)]);
    let e = refused(dir.path(), 1);
    assert_eq!(e.code(), "BAD_BACKUP");
    for said in [
        "pieces/1.1.0000000000000000.pack: at entry 20",
        "pieces/2.1.0000000000000000.pack: at entry 16",
    ] {
        assert!(e.to_string().contains(said), "{e}");
    }
}

/// Nothing proves the newer copy, and what the replicas or the writers after it say differs: it is
/// the copy that is wrong.
#[test]
fn an_unproven_copy_that_nothing_agrees_with_gives_way_to_an_older_one() {
    let ran = ran();
    let dir = backed_up(&ran);
    let first = copy::names(&dir.path().join("app")).unwrap().remove(0);
    // A copy at 12 with the rows of 11, as its writer had them.
    let rows = &ran.rows[11];
    let looked = Copy::find(dir.path(), &KEY, "app", &first, OWN).unwrap();
    let manifest = CopyManifest {
        last: ran.id(12),
        digest: ran.at(11).digest,
        ..looked.manifest
    };
    let wrong = copy::write(dir.path(), &KEY, manifest, |out| {
        rows.iter().try_for_each(|(k, v)| out.row(k, v))
    })
    .unwrap();
    let proof = dir.path().join("app").join(format!("{first}.proof"));
    std::fs::remove_file(proof).unwrap();
    let want = Want {
        minute: 4,
        founding: None,
        unproven: true,
    };
    let run = |to: &Path| {
        let build = Build {
            dir: dir.path(),
            cluster_key: &KEY,
            app: "app",
            want: &want,
            own: OWN,
            release: "test",
            node: 1,
            to,
            stopping: &CancellationToken::new(),
            until: later(),
            known: &[],
        };
        build.run(&Builds::default().start(asked()).unwrap(), Room::default())
    };
    let without_it = |why: &str| {
        let to = tempfile::tempdir().unwrap();
        let built = run(to.path()).unwrap();
        assert!(rows_of_built(to.path(), &built) == ran.rows[40]);
        let files = &built.unread.files;
        assert_eq!(files.len(), 2, "{files:?}");
        assert!(files[0].why.contains("the state is built from it"));
        assert_eq!(files[1].file, format!("app/{wrong}"));
        assert!(files[1].why.contains(why), "{files:?}");
    };
    without_it("at entry 12: the replicas agreed on another state");
    // They agreed on nothing there: the pack after it is set aside first, and taken again.
    let early = Says {
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 1, Some(5), 12, &early);
    without_it("pieces/2.1.0000000000000000.pack: at entry 12");

    // With no other copy nothing is given, and what was set aside is named: both ways.
    std::fs::remove_file(dir.path().join("app").join(&first)).unwrap();
    let nothing = |why: &str| {
        let to = tempfile::tempdir().unwrap();
        let e = run(to.path()).unwrap_err();
        assert!(matches!(e, BuildError::NoOther { .. }), "{e}");
        assert_eq!(e.code(), "BAD_BACKUP");
        assert!(e.to_string().contains(&format!("app/{wrong}: ")), "{e}");
        assert!(e.to_string().contains(why), "{e}");
        assert_eq!(files(to.path()), Vec::<String>::new());
    };
    nothing("pieces/2.1.0000000000000000.pack: at entry 12");
    ran.pack(dir.path(), 1, Some(5), 12);
    nothing("at entry 12: the replicas agreed on another state");
}

/// A full disk is the node's own trouble: no backup is called bad for it, or passed over.
#[test]
fn an_error_of_the_builds_own_store_is_no_fault_of_a_backup() {
    let ran = ran();
    let dir = backed_up(&ran);
    let _second = ran.copy_at(dir.path(), 12);
    let to = tempfile::tempdir().unwrap();
    let store = to.path().join(".app.build");
    // While the copy at 12 is loaded, and at the first entry after it.
    for loading in [true, false] {
        if loading {
            calimero_log::testing::fail_replace(&store, GROUP);
        } else {
            calimero_log::testing::fail_applies(&store, GROUP, 1);
        }
        let e = build_in(dir.path(), to.path(), 4, Room::default()).unwrap_err();
        assert_eq!(e.code(), "INTERNAL", "{e}");
        assert!(e.to_string().contains("this node failed"), "{e}");
        let place = to.path().to_string_lossy().into_owned();
        assert!(!e.to_string().contains(&place), "{e}");
        assert_eq!(files(to.path()), Vec::<String>::new());
    }
    // Nor for a row it cannot read.
    calimero_log::testing::fail_state_reads(&store, GROUP);
    let e = build_in(dir.path(), to.path(), 4, Room::default()).unwrap_err();
    calimero_log::testing::heal_state_reads(&store, GROUP);
    assert_eq!(e.code(), "INTERNAL", "{e}");
    assert_eq!(files(to.path()), Vec::<String>::new());
}

#[test]
fn a_state_missed_with_files_of_another_release_names_that_release() {
    let ran = ran();
    let dir = backed_up(&ran);
    let with = |merod| {
        let says = Says {
            merod,
            end: Some(ran.at(7).digest),
            ..Says::default()
        };
        ran.pack_as(dir.path(), 2, Some(13), 29, &says);
        let e = refused(dir.path(), 2);
        assert_eq!(e.code(), "BAD_BACKUP");
        e.to_string()
    };
    assert!(!with(None).contains("merod"));
    let e = with(Some("0.9.0"));
    assert!(e.contains("merod 0.9.0 wrote some"), "{e}");
    assert!(e.contains(&format!("this node's {OWN}")), "{e}");
}

#[test]
fn a_row_that_needs_a_later_release_is_named() {
    let ran = ran();
    let dir = backed_up(&ran);
    let name = "9.1.0000000000000000.pack";
    let bytes = crate::backup::pack::tests::with_a_later_row(&KEY, name, history());
    std::fs::write(dir.path().join(PIECES).join(name), bytes).unwrap();
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 4, Room::default()).unwrap();
    assert_eq!(built.unread.files.len(), 1);
    assert_eq!(
        built.unread.files[0].file,
        "pieces/9.1.0000000000000000.pack"
    );
    assert!(built.unread.files[0].why.contains("later release"));
}

/// Stopped once the replay has its store: no file is blamed, and nothing is left.
#[test]
fn a_build_under_way_ends_with_the_node() {
    let ran = ran();
    let dir = backed_up(&ran);
    let to = tempfile::tempdir().unwrap();
    let stopping = CancellationToken::new();
    let want = Want {
        minute: 4,
        ..Want::default()
    };
    let build = Build {
        dir: dir.path(),
        cluster_key: &KEY,
        app: "app",
        want: &want,
        own: OWN,
        release: "test",
        node: 1,
        to: to.path(),
        stopping: &stopping,
        until: later(),
        known: &[],
    };
    let e = std::thread::scope(|s| {
        let _stops = s.spawn(|| {
            let began = std::time::Instant::now();
            while !to.path().join(".app.build").exists() && began.elapsed().as_secs() < 30 {
                std::hint::spin_loop();
            }
            stopping.cancel();
        });
        build.run(&Builds::default().start(asked()).unwrap(), Room::default())
    });
    assert_eq!(e.unwrap_err().code(), "NODE_STOPPING");
    assert_eq!(files(to.path()), Vec::<String>::new());
}

/// Nothing proves the end, and a wrong copy stands exactly there: it has no piece to replay, and
/// only the packs that end there speak against it.
#[test]
fn a_wrong_copy_at_the_end_does_not_beat_the_packs() {
    let ran = ran();
    for proven in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let first = ran.copy_at(dir.path(), 4);
        let wrong = ran.wrong_copy(dir.path(), 20, &ran.rows[19]);
        for node in [1, 2] {
            let says = Says {
                node: Some(node),
                proof: Some(ran.proof(4)),
                ..Says::default()
            };
            ran.pack_as(dir.path(), 2, Some(5), 20, &says);
        }
        let proof = dir.path().join("app").join(format!("{first}.proof"));
        if !proven {
            std::fs::remove_file(&proof).unwrap();
        }
        let to = tempfile::tempdir().unwrap();
        let built = build_unproven(dir.path(), to.path(), 2).unwrap();
        let named = format!("{:?}", built.unread);
        assert!(rows_of_built(to.path(), &built) == ran.rows[20], "{named}");
        let mut files = built.unread.files.iter();
        assert!(!files.any(|u| u.file.starts_with(PIECES)), "{named}");
        // Beside a proven copy it was not even needed.
        assert_eq!(named.contains(&wrong), !proven, "{named}");

        // Nothing else gives the minute: it is given, and said to be in doubt.
        for suffix in ["", ".manifest"] {
            std::fs::remove_file(dir.path().join("app").join(format!("{first}{suffix}"))).unwrap();
        }
        let to = tempfile::tempdir().unwrap();
        let built = build_unproven(dir.path(), to.path(), 2).unwrap();
        assert!(rows_of_built(to.path(), &built) == ran.rows[19]);
        let named = format!("{:?}", built.unread);
        for file in [
            wrong.as_str(),
            "pieces/2.1.0000000000000000.pack",
            "pieces/2.2.0000000000000000.pack",
        ] {
            assert!(named.contains(file), "{file}: {named}");
        }
    }
}

/// One node wrote the wrong copy and a pack that agrees with it.
#[test]
fn a_wrong_copy_and_its_writers_pack_do_not_beat_a_proven_copy() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let first = ran.copy_at(dir.path(), 4);
    let wrong = ran.wrong_copy(dir.path(), 20, &ran.rows[19]);
    for (node, end) in [(1, Some(ran.at(19).digest)), (2, None)] {
        let says = Says {
            node: Some(node),
            end,
            proof: Some(ran.proof(4)),
            ..Says::default()
        };
        ran.pack_as(dir.path(), 2, Some(5), 20, &says);
    }
    let to = tempfile::tempdir().unwrap();
    let built = build_unproven(dir.path(), to.path(), 2).unwrap();
    let named = format!("{:?}", built.unread);
    assert!(rows_of_built(to.path(), &built) == ran.rows[20], "{named}");
    assert!(
        named.contains("pieces/2.1.0000000000000000.pack")
            && !named.contains("pieces/2.2.0000000000000000.pack")
    );

    // Nothing proves the older copy either, and one pack speaks against each: both are in doubt.
    let proof = dir.path().join("app").join(format!("{first}.proof"));
    std::fs::remove_file(proof).unwrap();
    let to = tempfile::tempdir().unwrap();
    let built = build_unproven(dir.path(), to.path(), 2).unwrap();
    let named = format!("{:?}", built.unread);
    assert!(named.contains(&first) && named.contains(&wrong), "{named}");
}

/// What an operator decided is written beside the proof, and never makes one of it.
#[test]
fn a_decision_beside_a_proof_without_a_majority_proves_nothing() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let _older = ran.copy_at(dir.path(), 4);
    let name = ran.copy_at(dir.path(), 20);
    let says = Says {
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(5), 20, &says);
    let build = |build: fn(&Path, &Path, u64) -> Result<Built, BuildError>| {
        let to = tempfile::tempdir().unwrap();
        build(dir.path(), to.path(), 2)
    };
    let strict = |dir: &Path, to: &Path, minute| build_in(dir, to, minute, Room::default());
    assert!(build(strict).unwrap().plan.proven, "the copy's own proof");

    let mut proof = ran.proof(20);
    let voters = proof.voters[0].clone();
    proof.agreed = voters.iter().copied().take(1).collect();
    assert!(2 * proof.agreed.len() <= voters.len());
    let over = json!({ "by": "operator", "when": 60, "over": [2], "silent": [3] });
    for decided in [
        None,
        Some(over),
        Some(json!({ "by": 7, "later": { "a": [] } })),
    ] {
        let mut file = json!({ "format": 1, "proof": &proof });
        if let Some(decided) = decided {
            file["decided"] = decided;
        }
        copy::write_proof_file(dir.path(), &KEY, &name, &file);
        assert_eq!(build(strict).unwrap_err().code(), "NOT_PROVEN", "{file}");
        let built = build(build_unproven).unwrap();
        assert!(
            !built.plan.proven && built.unread.files.is_empty(),
            "{file}"
        );
    }
}

/// The file the answer has to name first is one nobody asked about yet.
#[test]
fn every_refusal_names_the_files_that_were_not_used() {
    let ran = ran();
    let dir = backed_up(&ran);
    std::fs::write(
        dir.path().join(PIECES).join("9.1.0000000000000000.pack"),
        b"x",
    )
    .unwrap();
    let room = Room {
        memory: Some(1),
        disk: None,
    };
    let to = tempfile::tempdir().unwrap();
    let e = build_in(dir.path(), to.path(), 4, room).unwrap_err();
    assert_eq!(e.code(), "BUILD_TOO_LARGE");
    assert!(
        e.to_string().contains("pieces/9.1.0000000000000000.pack"),
        "{e}"
    );
    // The replicas agreed on another state than the replay from a proven copy finds.
    let mut other = ran.proof(9);
    other.at.digest = ran.at(7).digest;
    let says = Says {
        proof: Some(other),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 1, Some(5), 12, &says);
    let e = refused(dir.path(), 4);
    assert!(matches!(e, BuildError::NotTheState { .. }), "{e}");
    assert!(
        e.to_string().contains("pieces/9.1.0000000000000000.pack"),
        "{e}"
    );
}

/// A newer release's file that has nothing to do with it does not hide who was wrong.
#[test]
fn a_file_of_a_newer_release_does_not_hide_a_wrong_writer() {
    let ran = ran();
    let dir = backed_up(&ran);
    let newer = Says {
        merod: Some("1.0.1"),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 9, None, 40, &newer);
    let says = Says {
        end: Some(ran.at(7).digest),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(13), 29, &says);
    let e = refused(dir.path(), 4);
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    for file in [
        "pieces/2.1.0000000000000000.pack",
        "pieces/9.1.0000000000000000.pack",
    ] {
        assert!(e.to_string().contains(file), "{e}");
    }
}

#[test]
fn a_damaged_piece_is_taken_from_another_nodes_pack() {
    let ran = ran();
    let dir = backed_up(&ran);
    let second = Says {
        node: Some(2),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(13), 29, &second);
    let file = dir.path().join(PIECES).join("2.2.0000000000000000.pack");
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[48 + 40] ^= 1;
    std::fs::write(&file, bytes).unwrap();
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 4, Room::default()).unwrap();
    assert!(built.plan.proven && rows_of_built(to.path(), &built) == ran.rows[40]);
    let named = format!("{:?}", built.unread);
    assert!(
        named.contains("pieces/2.2.0000000000000000.pack"),
        "{named}"
    );
    // With no other it refuses, and names it.
    std::fs::remove_file(dir.path().join(PIECES).join("2.1.0000000000000000.pack")).unwrap();
    let e = refused(dir.path(), 4);
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    assert!(
        e.to_string().contains("pieces/2.2.0000000000000000.pack"),
        "{e}"
    );
}

/// The row of the upload's answer, which reads but holds none.
fn no_answer() -> (Vec<u8>, Vec<u8>) {
    struct Writes;
    impl calimero_log::Machine for Writes {
        const IN_MEMORY: bool = false;

        fn apply(&mut self, _: u64, _: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
            let key = idem_key(&Caller::System, "upload");
            state.put_hidden(rows::CIDEM, key.as_bytes(), b"none");
            Vec::new()
        }

        fn restore(&mut self, _: &[u8]) -> eyre::Result<()> {
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut other = Replay::new(dir.path(), &KEY, GROUP, Writes, REPLAY_MEMORY).unwrap();
    other.apply(vec![entry(1, 0, Some(vec![1]))]).unwrap();
    let mut row = None;
    let each = |k: &[u8], v: &[u8]| {
        row = Some((k.to_vec(), v.to_vec()));
        Ok(true)
    };
    other.state().scan(&[], each).unwrap();
    row.unwrap()
}

/// It says nothing against the copy, which nothing proves.
#[test]
fn a_damaged_piece_leaves_no_doubt_about_the_copy() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let copy = ran.copy_at(dir.path(), 4);
    let proof = dir.path().join("app").join(format!("{copy}.proof"));
    std::fs::remove_file(proof).unwrap();
    for node in [1, 2] {
        let says = Says {
            node: Some(node),
            proof: Some(ran.proof(4)),
            ..Says::default()
        };
        ran.pack_as(dir.path(), 1, Some(5), 12, &says);
    }
    let mut found = 0;
    for damaged in ["1.1.0000000000000000.pack", "1.2.0000000000000000.pack"] {
        let file = dir.path().join(PIECES).join(damaged);
        let whole = std::fs::read(&file).unwrap();
        let mut bytes = whole.clone();
        bytes[48 + 40] ^= 1;
        std::fs::write(&file, bytes).unwrap();
        let to = tempfile::tempdir().unwrap();
        let built = build_unproven(dir.path(), to.path(), 1).unwrap();
        assert!(rows_of_built(to.path(), &built) == ran.rows[12]);
        let named = format!("{:?}", built.unread);
        assert!(!named.contains(&copy), "{named}");
        found += built.unread.files.len();
        std::fs::write(&file, whole).unwrap();
    }
    assert!(found > 0, "one of them was read, and its damage found");
}

/// The one copy is good but not proven. One pack's end differs from it, and only once that is left
/// out is another replayed, whose digest on the way differs too: the third gives the state.
#[test]
fn a_copy_in_doubt_may_meet_one_wrong_pack_after_the_other() {
    let ran = ran();
    let mut both = 0;
    for nodes in [
        [1, 2, 3],
        [1, 3, 2],
        [2, 1, 3],
        [2, 3, 1],
        [3, 1, 2],
        [3, 2, 1],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let copy = ran.copy_at(dir.path(), 4);
        std::fs::remove_file(dir.path().join("app").join(format!("{copy}.proof"))).unwrap();
        let [end, on_the_way, good] = nodes;
        let wrong = ran.at(7).digest;
        for (node, end, digests) in [
            (end, Some(wrong), vec![]),
            (
                on_the_way,
                None,
                vec![DigestAt {
                    index: 16,
                    digest: wrong,
                }],
            ),
            (good, None, vec![]),
        ] {
            let says = Says {
                node: Some(node),
                end,
                digests,
                proof: Some(ran.proof(4)),
                ..Says::default()
            };
            ran.pack_as(dir.path(), 1, Some(5), 20, &says);
        }
        let to = tempfile::tempdir().unwrap();
        let built = build_unproven(dir.path(), to.path(), 1).unwrap();
        assert!(rows_of_built(to.path(), &built) == ran.rows[20]);
        let named: Vec<_> = built.unread.files.iter().map(|u| u.file.clone()).collect();
        let pack = |node| format!("pieces/1.{node}.0000000000000000.pack");
        assert!(named.contains(&format!("app/{copy}")), "{named:?}");
        assert!(named.contains(&pack(end)) && !named.contains(&pack(good)));
        both += usize::from(named.contains(&pack(on_the_way)));
    }
    assert!(both > 0, "the second one was replayed");
}

/// A row that is not one, in a copy that nothing proves: it is not loaded, or an entry does not
/// apply to it, or a digest differs. The pack after it is never blamed.
#[test]
fn whatever_row_is_wrong_in_an_unproven_copy_an_older_one_is_tried() {
    let ran = ran();
    let dir = backed_up(&ran);
    let early = Says {
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 1, Some(5), 12, &early);
    // Nothing proves the first copy either.
    let app_dir = dir.path().join("app");
    let first = copy::names(&app_dir).unwrap().remove(0);
    std::fs::remove_file(app_dir.join(format!("{first}.proof"))).unwrap();
    // In the middle of a piece, where no digest says at once that it is wrong.
    let mut ways = std::collections::BTreeSet::new();
    let good = &ran.rows[20];
    let mut states = vec![good.clone()];
    states[0].push(no_answer());
    states[0].sort();
    for n in 0..good.len() {
        let mut rows = good.clone();
        rows[n].1 = vec![0xff; 3];
        states.push(rows.clone());
        let _gone = rows.remove(n);
        states.push(rows);
    }
    for rows in states {
        let wrong = ran.wrong_copy(dir.path(), 20, &rows);
        let to = tempfile::tempdir().unwrap();
        let built = build_unproven(dir.path(), to.path(), 4).unwrap();
        assert!(rows_of_built(to.path(), &built) == ran.rows[40]);
        // None: a later entry wrote that row again.
        let mut named = built.unread.files.clone();
        named.retain(|u| !u.why.contains("the state is built from it"));
        for only in &named {
            assert_eq!(only.file, format!("app/{wrong}"), "{:?}", built.unread);
            for way in ["does not start from", "do not apply", "at entry"] {
                if only.why.contains(way) {
                    let _new = ways.insert(way);
                }
            }
        }
        for suffix in ["", ".manifest"] {
            std::fs::remove_file(app_dir.join(format!("{wrong}{suffix}"))).unwrap();
        }
    }
    assert_eq!(ways.len(), 3, "{ways:?}");
}

/// Node 2 went wrong at 12 and wrote a copy at 24, which nothing proves; both nodes wrote packs to
/// the end. The proven copy before it shows which of them is right.
#[test]
fn a_replay_from_a_proven_copy_settles_which_writer_is_wrong() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let _proven = ran.copy_at(dir.path(), 10);
    // One no later entry writes, without which the app still runs.
    let there = tempfile::tempdir().unwrap();
    let (wrong, its_end) = (0..ran.rows[24].len())
        .find_map(|n| {
            let mut rows = ran.rows[24].clone();
            let _lost = rows.remove(n);
            let wrong = ran.wrong_copy(dir.path(), 24, &rows);
            let copy = Copy::find(dir.path(), &KEY, "app", &wrong, OWN).unwrap();
            let at = there.path().join(n.to_string());
            let machine = AppMachine::new("app".into());
            let mut second = Replay::new(&at, &KEY, GROUP, machine, REPLAY_MEMORY).unwrap();
            let file = std::fs::File::open(&copy.path).unwrap();
            let end = copy
                .load_into(&mut second, &KEY, file)
                .and_then(|()| second.apply(ran.entries[25..=30].to_vec()))
                .map(|_| second.stands_at().unwrap().1)
                .ok()
                .filter(|end| *end != ran.at(30).digest);
            if end.is_none() {
                for suffix in ["", ".manifest"] {
                    let file = dir.path().join("app").join(format!("{wrong}{suffix}"));
                    std::fs::remove_file(file).unwrap();
                }
            }
            end.map(|end| (wrong, end))
        })
        .unwrap();
    for (node, end) in [(1, None), (2, Some(its_end))] {
        let says = Says {
            node: Some(node),
            end,
            proof: Some(ran.proof(10)),
            ..Says::default()
        };
        ran.pack_as(dir.path(), 1, Some(11), 30, &says);
    }
    let to = tempfile::tempdir().unwrap();
    let built = build_unproven(dir.path(), to.path(), 1).unwrap();
    assert!(!built.plan.proven && rows_of_built(to.path(), &built) == ran.rows[30]);
    let named: Vec<_> = built.unread.files.iter().map(|u| u.file.as_str()).collect();
    assert_eq!(
        named,
        [&format!("app/{wrong}"), "pieces/1.2.0000000000000000.pack"]
    );
}

/// Node 2 went wrong after 4, and wrote the only pack to 20 and a copy at 20, which is then no second
/// witness of that state. One of another state at 20 is not of its making.
#[test]
fn a_copy_of_the_state_a_wrong_pack_ends_in_is_not_taken() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let _proven = ran.copy_at(dir.path(), 4);
    let mut rows = ran.rows[20].clone();
    let _lost = rows.pop();
    let wrong = ran.wrong_copy(dir.path(), 20, &rows);
    let its = Copy::find(dir.path(), &KEY, "app", &wrong, OWN).unwrap();
    let says = Says {
        node: Some(2),
        end: Some(its.manifest.digest),
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, Some(5), 20, &says);
    let to = tempfile::tempdir().unwrap();
    let e = build_unproven(dir.path(), to.path(), 2).unwrap_err();
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    let said = e.to_string();
    assert!(
        said.contains("2.2.0000000000000000.pack") && said.contains(&wrong),
        "{said}"
    );

    let good = ran.copy_at(dir.path(), 20);
    std::fs::remove_file(dir.path().join("app").join(format!("{good}.proof"))).unwrap();
    let built = build_unproven(dir.path(), to.path(), 2).unwrap();
    assert!(!built.plan.proven && rows_of_built(to.path(), &built) == ran.rows[20]);
}

/// Node 2 went wrong after 4, which its first pack shows. Its copy at the minute's end is as wrong:
/// inside that pack's piece, at its end with a proof that nothing at hand reaches, or after it.
#[test]
fn no_unproven_copy_of_a_node_that_went_wrong_is_taken() {
    let ran = ran();
    for (piece_to, copy_at, proven_at) in [(29, 18, None), (20, 20, Some(32)), (20, 24, None)] {
        let dir = tempfile::tempdir().unwrap();
        let _proven = ran.copy_at(dir.path(), 4);
        let mut rows = ran.rows[usize::try_from(copy_at).unwrap()].clone();
        let _lost = rows.pop();
        let wrong = ran.wrong_copy(dir.path(), copy_at, &rows);
        if let Some(index) = proven_at {
            let its = Copy::find(dir.path(), &KEY, "app", &wrong, OWN).unwrap();
            its.put_proof(&KEY, &ran.proof(index)).unwrap();
        }
        let proof = || Some(ran.proof(4));
        let other = ran.at(7).digest;
        let says = Says {
            node: Some(2),
            end: Some(other),
            proof: proof(),
            digests: vec![DigestAt {
                index: 16,
                digest: other,
            }],
            ..Says::default()
        };
        // A pack that goes on past the wanted minute is of a later one.
        let its_minute = if piece_to > copy_at { 3 } else { 1 };
        ran.pack_as(dir.path(), its_minute, Some(5), piece_to, &says);
        // Node 1 says where the wanted minute ended, and node 3 has what came after 20.
        let says = Says {
            proof: proof(),
            ..Says::default()
        };
        ran.pack_as(dir.path(), 2, None, copy_at, &says);
        if copy_at > piece_to {
            let says = Says {
                node: Some(3),
                proof: proof(),
                ..Says::default()
            };
            ran.pack_as(dir.path(), 3, Some(21), 29, &says);
        }
        let to = tempfile::tempdir().unwrap();
        let e = build_unproven(dir.path(), to.path(), 2).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{copy_at}: {e}");
        let said = e.to_string();
        let pack = format!("{its_minute}.2.0000000000000000.pack");
        assert!(said.contains(&pack) && said.contains(&wrong), "{said}");
    }
}

/// Node 2 went wrong after a majority agreed at 32, and its copy at 20 is from before.
#[test]
fn a_copy_proven_on_the_way_is_taken_though_its_node_went_wrong_later() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let _good = ran.copy_by(dir.path(), 2, 20, 32);
    for (node, end) in [(1, None), (2, Some(ran.at(7).digest))] {
        let says = Says {
            node: Some(node),
            end,
            ..Says::default()
        };
        ran.pack_as(dir.path(), 1, Some(21), 40, &says);
    }
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 1, Room::default()).unwrap();
    assert!(built.plan.proven && rows_of_built(to.path(), &built) == ran.rows[40]);
    let named: Vec<_> = built.unread.files.iter().map(|u| u.file.as_str()).collect();
    assert_eq!(named, ["pieces/1.2.0000000000000000.pack"]);
}

/// Takes row `lost` from node 2's copy, and answers how often the copy was named for it.
fn lose_a_row(ran: &Ran, lost: usize) -> usize {
    let mut named = 0;
    // A copy is flushed to disk as it is written, so these are written once for all cases.
    let copies = tempfile::tempdir().unwrap();
    let _proven = ran.copy_at(copies.path(), 4);
    let mut rows = ran.rows[20].clone();
    let _lost = rows.remove(lost);
    let wrong = ran.wrong_copy(copies.path(), 20, &rows);
    let its = Copy::find(copies.path(), &KEY, "app", &wrong, OWN).unwrap();
    its.put_proof(&KEY, &ran.proof(32)).unwrap();
    for ends in [&[24, 40][..], &[40]] {
        // Whether the replicas agreed where the packs end, too.
        for agreed_at in [None, Some(4)] {
            let dir = cloned(copies.path());
            let mut from = 5;
            for (minute, end) in (1..).zip(ends) {
                let says = Says {
                    proof: agreed_at.map(|at| ran.proof(at)),
                    ..Says::default()
                };
                ran.pack_as(dir.path(), minute, Some(from), *end, &says);
                from = end + 1;
            }
            let to = tempfile::tempdir().unwrap();
            let built = build_unproven(dir.path(), to.path(), ends.len() as u64);
            let built = built.unwrap_or_else(|e| panic!("{ends:?} {agreed_at:?} {lost}: {e}"));
            assert!(rows_of_built(to.path(), &built) == ran.rows[40]);
            assert_eq!(built.plan.proven, agreed_at.is_none());
            let files: Vec<_> = built.unread.files.iter().map(|u| u.file.clone()).collect();
            let copy = format!("app/{wrong}");
            assert!(files.iter().all(|f| *f == copy), "{files:?}");
            named += files.len();
        }
    }
    named
}

/// Node 2's copy at 20 lacks a row, and a majority agreed on the app's true state at 32. Whatever
/// row it is, and wherever the good packs of node 1 end, they are not to blame.
#[test]
fn a_copy_that_does_not_come_to_its_proof_gives_way_to_an_older_one() {
    let ran = &ran();
    let lane = |first| {
        let lost = (first..ran.rows[20].len()).step_by(LANES);
        lost.map(|lost| lose_a_row(ran, lost)).sum::<usize>()
    };
    let named: usize = std::thread::scope(|s| {
        let lanes: Vec<_> = (0..LANES).map(|l| s.spawn(move || lane(l))).collect();
        lanes.into_iter().map(|l| l.join().unwrap()).sum()
    });
    assert!(named > 0, "some row was still missing at the proof");
}

/// Node 2's copy is good, and proven at 32. Its own pack ends in another state before that. With
/// `older`, node 1's copy and pack lead there too.
fn wrong_before_the_proof(ran: &Ran, older: bool) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let good = ran.copy_by(dir.path(), 2, 20, 32);
    if older {
        let _proven = ran.copy_at(dir.path(), 4);
        ran.pack(dir.path(), 0, Some(5), 20);
    }
    let says = Says {
        node: Some(2),
        end: Some(ran.at(7).digest),
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 1, Some(21), 24, &says);
    ran.pack(dir.path(), 2, Some(25), 40);
    (dir, good)
}

fn named(unread: &[Unread]) -> Vec<&str> {
    unread.iter().map(|u| u.file.as_str()).collect()
}

/// Only what is not good may be named so.
#[test]
fn a_good_copy_is_not_named_for_a_wrong_pack_before_its_proof() {
    let ran = ran();
    for older in [false, true] {
        let (dir, _good) = wrong_before_the_proof(&ran, older);
        ran.pack(dir.path(), 1, Some(21), 24);
        let to = tempfile::tempdir().unwrap();
        let built = build_in(dir.path(), to.path(), 2, Room::default()).unwrap();
        assert!(built.plan.proven && rows_of_built(to.path(), &built) == ran.rows[40]);
        assert_eq!(
            named(&built.unread.files),
            ["pieces/1.2.0000000000000000.pack"],
            "{older}"
        );
    }
}

/// Nothing but the wrong pack gives the entries before the proof.
#[test]
fn a_refusal_says_that_a_copy_in_doubt_comes_to_its_proof() {
    let ran = ran();
    let refused = |older| {
        let (dir, good) = wrong_before_the_proof(&ran, older);
        let to = tempfile::tempdir().unwrap();
        let e = build_in(dir.path(), to.path(), 2, Room::default()).unwrap_err();
        let BuildError::NoOther { unread, .. } = e else {
            panic!("{e}");
        };
        (unread.files, format!("app/{good}"))
    };
    let (files, good) = refused(false);
    assert_eq!(named(&files), [&good]);
    let why = &files[0].why;
    assert!(why.contains("comes to its proof at entry 32"), "{why}");
    // The older copy shows that it is the pack.
    let (files, _good) = refused(true);
    assert_eq!(named(&files), ["pieces/1.2.0000000000000000.pack"]);
}

/// Both newer copies met a wrong pack before their proofs. The older one shows that of the newest to
/// be wrong, and nothing else gives its entries: the second copy does not take that pack again.
#[test]
fn a_pack_found_wrong_is_not_replayed_again_for_the_next_copy_in_doubt() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let _older = ran.copy_at(dir.path(), 4);
    let second = ran.copy_by(dir.path(), 2, 20, 28);
    let _first = ran.copy_by(dir.path(), 3, 26, 32);
    ran.pack(dir.path(), 0, Some(5), 20);
    ran.pack(dir.path(), 1, Some(21), 26);
    for (minute, node, from, end) in [(1, 2, 21, 26), (2, 3, 27, 30)] {
        let says = Says {
            node: Some(node),
            end: Some(ran.at(7).digest),
            proof: Some(ran.proof(4)),
            ..Says::default()
        };
        ran.pack_as(dir.path(), minute, Some(from), end, &says);
    }
    ran.pack(dir.path(), 3, Some(31), 40);
    let to = tempfile::tempdir().unwrap();
    let e = build_in(dir.path(), to.path(), 3, Room::default()).unwrap_err();
    let BuildError::NoOther { unread, .. } = e else {
        panic!("{e}");
    };
    let second = format!("app/{second}");
    assert_eq!(
        named(&unread.files),
        [&second, "pieces/2.3.0000000000000000.pack"]
    );
}

/// Node 3 took node 2's wrong state and wrote a copy of it, inside the piece of node 2's pack.
#[test]
fn an_unproven_copy_a_state_is_built_from_is_named_once_anything_was_wrong() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let _proven = ran.copy_at(dir.path(), 4);
    let mut rows = ran.rows[18].clone();
    let _lost = rows.pop();
    let copy = ran.wrong_copy_by(dir.path(), 3, 18, &rows);
    let ends = |node, end| Says {
        node: Some(node),
        end,
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 2, None, 18, &ends(1, None));
    let to = tempfile::tempdir().unwrap();
    let built = build_unproven(dir.path(), to.path(), 2).unwrap();
    assert!(!built.plan.proven && built.unread.files.is_empty());

    let says = Says {
        digests: vec![DigestAt {
            index: 16,
            digest: ran.at(7).digest,
        }],
        ..ends(2, Some(ran.at(7).digest))
    };
    ran.pack_as(dir.path(), 3, Some(5), 29, &says);
    let built = build_unproven(dir.path(), to.path(), 2).unwrap();
    let named: Vec<_> = built.unread.files.iter().map(|u| u.file.as_str()).collect();
    assert_eq!(
        named,
        [&format!("app/{copy}"), "pieces/3.2.0000000000000000.pack"]
    );
    let why = &built.unread.files[0].why;
    assert!(why.contains("nothing at hand proves it"), "{why}");
}

/// The one copy is not proven, and a pack that differs from it was replayed before one for whose
/// state there is no room.
#[test]
fn a_refusal_names_the_copy_that_is_in_doubt() {
    let ran = ran();
    let mut named = 0;
    for [wrong, large] in [[1, 2], [2, 1]] {
        let dir = tempfile::tempdir().unwrap();
        let copy = ran.copy_at(dir.path(), 4);
        std::fs::remove_file(dir.path().join("app").join(format!("{copy}.proof"))).unwrap();
        for (node, end, rows) in [
            (wrong, Some(ran.at(7).digest), None),
            (large, None, Some(10_000_000)),
        ] {
            let says = Says {
                node: Some(node),
                end,
                rows,
                proof: Some(ran.proof(4)),
                ..Says::default()
            };
            ran.pack_as(dir.path(), 1, Some(5), 12, &says);
        }
        let want = Want {
            minute: 1,
            unproven: true,
            ..Want::default()
        };
        let room = Room {
            memory: Some(400 << 20),
            disk: None,
        };
        let to = tempfile::tempdir().unwrap();
        let e = build_as(dir.path(), to.path(), &want, room).unwrap_err();
        assert_eq!(e.code(), "BUILD_TOO_LARGE", "{e}");
        named += usize::from(
            e.to_string()
                .contains(&format!("app/{copy}: nothing proves it")),
        );
    }
    assert_eq!(named, 1, "the wrong pack was replayed first in one of them");
}

/// A writer that was wrong for days leaves thousands: the first 20 are named, those to act on
/// before the rest, and the others counted.
#[test]
fn an_answer_names_twenty_files_and_counts_the_rest() {
    let ran = ran();
    let dir = backed_up(&ran);
    for n in 10..35 {
        let file = dir
            .path()
            .join(PIECES)
            .join(format!("{n}.1.0000000000000000.pack"));
        std::fs::write(file, b"x").unwrap();
    }
    let newer = Says {
        merod: Some("1.0.1"),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 9, None, 40, &newer);
    let bad = ran.copy_at(dir.path(), 39);
    std::fs::write(dir.path().join("app").join(format!("{bad}.manifest")), b"x").unwrap();
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 4, Room::default()).unwrap();
    let files = &built.unread.files;
    assert_eq!((files.len(), built.unread.more), (20, 7));
    assert_eq!(files[0].file, "pieces/9.1.0000000000000000.pack");
    assert_eq!(files[1].file, format!("app/{bad}"));

    // What shows only as the state is built comes first: a pack of another state.
    let says = Says {
        node: Some(2),
        end: Some(ran.at(7).digest),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 4, Some(30), 40, &says);
    let built = build_unproven(dir.path(), to.path(), 4).unwrap();
    assert_eq!(
        built.unread.files[0].file,
        "pieces/4.2.0000000000000000.pack"
    );
    let e = refused(dir.path(), 8).to_string();
    assert!(
        e.contains("9.1.0000000000000000.pack") && e.ends_with("and 7 more files"),
        "{e}"
    );
}

/// Every copy is good and proven by nothing, and one pack differs from them all.
#[test]
fn the_copy_a_state_is_built_from_all_the_same_is_named_first() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let mut last = String::new();
    for index in 4..=26 {
        last = ran.copy_at(dir.path(), index);
        std::fs::remove_file(dir.path().join("app").join(format!("{last}.proof"))).unwrap();
    }
    for (node, end) in [(1, None), (2, Some(ran.at(7).digest))] {
        let says = Says {
            node: Some(node),
            end,
            proof: Some(ran.proof(4)),
            ..Says::default()
        };
        ran.pack_as(dir.path(), 1, Some(5), 30, &says);
    }
    let to = tempfile::tempdir().unwrap();
    let built = build_unproven(dir.path(), to.path(), 1).unwrap();
    assert!(rows_of_built(to.path(), &built) == ran.rows[30]);
    let first = &built.unread.files[0];
    assert_eq!(first.file, format!("app/{last}"));
    assert!(first.why.contains("all the same"), "{}", first.why);
    assert!(built.unread.more > 0);
}

/// The pack is another one once the build has begun: its entries are not this app's.
#[test]
fn a_pack_exchanged_while_a_state_is_built_is_not_used() {
    let ran = ran();
    let dir = backed_up(&ran);
    let file = dir.path().join(PIECES).join(PACK_2);
    let to = tempfile::tempdir().unwrap();
    let want = Want {
        minute: 2,
        founding: None,
        unproven: true,
    };
    let build = Build {
        dir: dir.path(),
        cluster_key: &KEY,
        app: "app",
        want: &want,
        own: OWN,
        release: "test",
        node: 1,
        to: to.path(),
        stopping: &CancellationToken::new(),
        until: later(),
        known: &[],
    };
    let other = |of: History, first: usize| {
        let mut out = PackWriter::new(Vec::new(), &KEY, PACK_2, 2, 1, OWN).unwrap();
        out.app(RowOf {
            of,
            committed: Some(ran.id(29)),
            complete: true,
            at: Some(130),
            guessed: false,
            confirmed_at: Some(160),
            proving: Proving::Proven,
            proof: Some(ran.proof(29)),
            piece: Some(PieceOf {
                before: Some(ran.entries[first - 1].log_id),
                last: ran.id(29),
                entries: Box::new(ran.entries[first..=29].iter().cloned().map(Ok)),
                added: &[],
                removed: &[],
                whole_parts: false,
                digests: &[],
                end: End {
                    digest_before: Some(ran.digests[first - 1]),
                    digest: ran.at(29).digest,
                    digest_version: DIGEST_VERSION,
                    state_bytes: 1_000,
                    state_rows: 1,
                    at: 130,
                    guessed: false,
                },
            }),
            doubt: None,
        })
        .unwrap();
        out.finish().unwrap()
    };
    let with = |edit: fn(&mut History)| {
        let mut of = history();
        edit(&mut of);
        other(of, 13)
    };
    let whole = std::fs::read(&file).unwrap();
    for (n, exchanged) in [
        with(|of| of.app = "other".into()),
        with(|of| of.group = 6),
        with(|of| of.founding = "f1".into()),
        other(history(), 12),
    ]
    .into_iter()
    .enumerate()
    {
        let at_hand = build.at_hand().unwrap();
        std::fs::write(&file, exchanged).unwrap();
        let e = build.build(at_hand, Room::default()).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{n}: {e}");
        assert!(e.to_string().contains("not the file it was"), "{n}: {e}");
        assert_eq!(files(to.path()), Vec::<String>::new());
        std::fs::write(&file, &whole).unwrap();
    }
    let at_hand = build.at_hand().unwrap();
    let _built = build.build(at_hand, Room::default()).unwrap();
}

/// Both packs are found damaged before the copy, which is damaged too, is read for a replay.
#[test]
fn every_piece_is_read_before_anything_is_replayed() {
    let ran = ran();
    let dir = tempfile::tempdir().unwrap();
    let copy = ran.copy_at(dir.path(), 4);
    ran.pack(dir.path(), 1, Some(5), 12);
    ran.pack(dir.path(), 2, Some(13), 29);
    let damage = |file: &Path| {
        let mut bytes = std::fs::read(file).unwrap();
        bytes[48 + 40] ^= 1;
        std::fs::write(file, bytes).unwrap();
    };
    damage(&dir.path().join("app").join(copy));
    for pack in [PACK_1, PACK_2] {
        damage(&dir.path().join(PIECES).join(pack));
    }
    let BuildError::NoOther { unread, .. } = refused(dir.path(), 2) else {
        panic!("a damaged pack is no good backup");
    };
    let packs = [PACK_1, PACK_2].map(|pack| format!("{PIECES}/{pack}"));
    assert_eq!(named(&unread.files), packs);
}

#[test]
fn a_build_ends_once_its_time_is_over() {
    let ran = ran();
    let dir = backed_up(&ran);
    let to = tempfile::tempdir().unwrap();
    let want = Want {
        minute: 4,
        ..Want::default()
    };
    let build = Build {
        dir: dir.path(),
        cluster_key: &KEY,
        app: "app",
        want: &want,
        own: OWN,
        release: "test",
        node: 1,
        to: to.path(),
        stopping: &CancellationToken::new(),
        until: Instant::now(),
        known: &[],
    };
    let e = build.run(&Builds::default().start(asked()).unwrap(), Room::default());
    let e = e.unwrap_err();
    assert_eq!(e.code(), "BUILD_TOO_LONG", "{e}");
    assert_eq!(files(to.path()), Vec::<String>::new());
}

#[test]
fn a_file_without_a_packs_name_is_counted_and_not_repeated() {
    let ran = ran();
    let dir = backed_up(&ran);
    for name in ["9.1.pack", "secret\n\u{1b}[31m.pack"] {
        std::fs::write(dir.path().join(PIECES).join(name), b"x").unwrap();
    }
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 4, Room::default()).unwrap();
    let [only] = built.unread.files.as_slice() else {
        panic!("{:?}", built.unread);
    };
    assert_eq!(only.file, PIECES);
    assert_eq!(only.why, "2 files in it have no pack's name");
}

#[test]
fn a_file_where_a_directory_belongs_is_a_bad_backup() {
    let ran = ran();
    for (instead, minute) in [(PIECES, 1), ("app", 1)] {
        let dir = backed_up(&ran);
        std::fs::remove_dir_all(dir.path().join(instead)).unwrap();
        std::fs::write(dir.path().join(instead), b"x").unwrap();
        let e = refused(dir.path(), minute);
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        let why = format!("; {instead}: its files cannot be listed: not a directory");
        assert!(e.to_string().ends_with(&why), "{e}");
    }
}

/// A link is taken for the file it leads to, which is judged as one that lies there.
#[test]
fn a_link_in_the_backup_directory_is_as_good_as_its_file() {
    let ran = ran();
    let dir = backed_up(&ran);
    let away = tempfile::tempdir().unwrap();
    let pack = dir.path().join(PIECES).join(PACK_2);
    let moved = away.path().join("moved");
    std::fs::rename(&pack, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &pack).unwrap();
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 4, Room::default()).unwrap();
    assert!(built.unread.files.is_empty() && rows_of_built(to.path(), &built) == ran.rows[40]);

    // To a directory, and to nothing.
    for gone in [false, true] {
        std::fs::remove_file(&pack).unwrap();
        let leads_to = if gone {
            moved.join("none")
        } else {
            away.path().to_owned()
        };
        std::os::unix::fs::symlink(leads_to, &pack).unwrap();
        let e = refused(dir.path(), 4).to_string();
        assert!(e.contains(&format!("{PIECES}/{PACK_2}: ")), "{e}");
        assert!(!e.contains(&*away.path().to_string_lossy()), "{e}");
    }
}

/// A node that ran again writes a second pack for the minute, which begins before the first ended.
#[test]
fn a_node_may_have_several_packs_of_one_minute() {
    let ran = ran();
    let first = |dir: &Path| ran.pack(dir, 1, Some(5), 12);
    let again = Says {
        random: 1,
        ..Says::default()
    };
    let second = |of: &Ran, dir: &Path| of.pack_as(dir, 1, Some(10), 20, &again);
    let begun = || {
        let dir = tempfile::tempdir().unwrap();
        let _name = ran.copy_at(dir.path(), 4);
        ran.pack(dir.path(), 2, Some(21), 29);
        dir
    };
    let to = tempfile::tempdir().unwrap();
    let build = |dir: &Path, minute| build_in(dir, to.path(), minute, Room::default());

    let both = begun();
    first(both.path());
    second(&ran, both.path());
    for (minute, end) in [(1, 20), (2, 29)] {
        let built = build(both.path(), minute).unwrap();
        assert!(built.unread.files.is_empty() && !built.plan.hole_after);
        assert!(
            rows_of_built(to.path(), &built) == ran.rows[end],
            "{minute}"
        );
    }

    // Without the second the minute seems to end sooner, and the answer says that entries follow.
    let only_first = begun();
    first(only_first.path());
    let built = build(only_first.path(), 1).unwrap();
    assert_eq!((built.plan.end, built.plan.hole_after), (ran.id(12), true));
    assert_eq!(refused(only_first.path(), 2).code(), "BACKUP_GAP");
    let only_second = begun();
    second(&ran, only_second.path());
    assert_eq!(refused(only_second.path(), 1).code(), "BACKUP_GAP");

    // The entries both hold are to be the same ones.
    let entries = ran.entries.iter().enumerate().map(|(i, e)| match i {
        10.. => Entry {
            log_id: entry(2, i as u64, None).log_id,
            ..e.clone()
        },
        _ => e.clone(),
    });
    let other = Ran {
        entries: entries.collect(),
        digests: ran.digests.clone(),
        rows: ran.rows.clone(),
    };
    let differ = tempfile::tempdir().unwrap();
    let _name = ran.copy_at(differ.path(), 4);
    first(differ.path());
    second(&other, differ.path());
    let e = refused(differ.path(), 1);
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    assert!(
        e.to_string().contains("entry 12 is of another history"),
        "{e}"
    );
}

/// A pack long after the minute is not opened, unless the ones near it do not give a proven state.
#[test]
fn only_the_packs_near_the_minute_are_opened() {
    let ran = ran();
    let dir = backed_up(&ran);
    ran.pack(dir.path(), 1000, None, 40);
    let far = "900.1.0000000000000000.pack";
    std::fs::write(dir.path().join(PIECES).join(far), b"x").unwrap();
    let to = tempfile::tempdir().unwrap();
    let built = build_in(dir.path(), to.path(), 4, Room::default()).unwrap();
    assert!(built.unread.files.is_empty(), "{:?}", built.unread);
    assert_eq!(built.newest, 1000);
    // Only the one long after shows that nothing came by then, so every one is opened.
    let built = build_in(dir.path(), to.path(), 500, Room::default()).unwrap();
    assert_eq!((built.plan.end, built.plan.as_of), (ran.id(40), 501 * 60));
    assert_eq!(built.unread.files[0].file, format!("{PIECES}/{far}"));

    // The end is proven only by a pack hours later.
    let dir = tempfile::tempdir().unwrap();
    let _name = ran.copy_at(dir.path(), 4);
    let not_yet = Says {
        proof: Some(ran.proof(4)),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 1, Some(5), 12, &not_yet);
    assert_eq!(refused(dir.path(), 1).code(), "NOT_PROVEN");
    ran.pack(dir.path(), 400, None, 12);
    let built = build_in(dir.path(), to.path(), 1, Room::default()).unwrap();
    assert!(built.plan.proven && built.plan.end == ran.id(12));
}

/// The latest word on a difference is in the last packs that name the app's log, however far they
/// are from the minute. One that does not read or does not name it, as after a change of leader or
/// where the second pack of a minute is missing, is no word: older ones are looked at.
#[test]
fn a_doubt_in_the_newest_packs_is_found() {
    #[derive(Clone, Copy, Debug)]
    enum Newer {
        None,
        Unreadable(u64),
        Unnamed(u64),
        OtherLog,
    }
    let ran = ran();
    let built = |newer: Newer, from: u64, minute: u64| {
        let dir = backed_up(&ran);
        let says = Says {
            doubt: Some(Doubt {
                from,
                decided_at: None,
                open: true,
            }),
            ..Says::default()
        };
        ran.pack_as(dir.path(), 1000, None, 40, &says);
        // Another node has led since, and does not know of it.
        let leader = Says {
            node: Some(2),
            ..Says::default()
        };
        ran.pack_as(dir.path(), 1100, None, 40, &leader);
        let none = Says::default();
        match newer {
            Newer::None => {}
            Newer::Unreadable(at) => {
                let name = format!("{at}.1.0000000000000000.pack");
                std::fs::write(dir.path().join(PIECES).join(name), b"x").unwrap();
            }
            Newer::Unnamed(at) => {
                let says = Says {
                    unnamed: true,
                    ..none
                };
                ran.pack_as(dir.path(), at, None, 40, &says);
            }
            Newer::OtherLog => {
                let says = Says {
                    group: Some(GROUP + 1),
                    ..none
                };
                ran.pack_as(dir.path(), 1010, None, 40, &says);
            }
        }
        let to = tempfile::tempdir().unwrap();
        let built = build_in(dir.path(), to.path(), minute, Room::default());
        built
            .map_err(|e| e.code().to_owned())
            .map(|b| b.plan.proven)
    };
    let not_proven = || Err("NOT_PROVEN".to_owned());
    for newer in [
        Newer::None,
        Newer::Unreadable(1010),
        Newer::Unnamed(1010),
        Newer::OtherLog,
        // However long nobody has named it.
        Newer::Unnamed(1_000_000),
    ] {
        assert_eq!(built(newer, 12, 1), not_proven(), "{newer:?}");
        assert_eq!(built(newer, 13, 1), Ok(true), "{newer:?}");
        assert_eq!(built(newer, 13, 2), not_proven(), "{newer:?}");
    }
}

/// The answer says up to when the packs tell of the app, by node, and which is the newest that reads.
#[test]
fn a_state_says_up_to_when_the_packs_tell_of_the_app() {
    let ran = ran();
    let dir = backed_up(&ran);
    let of_2 = Says {
        node: Some(2),
        ..Says::default()
    };
    ran.pack_as(dir.path(), 300, None, 40, &of_2);
    let unnamed = Says {
        unnamed: true,
        ..Says::default()
    };
    ran.pack_as(dir.path(), 900, None, 40, &unnamed);
    let unreadable = dir.path().join(PIECES).join("901.1.0000000000000000.pack");
    std::fs::write(&unreadable, b"x").unwrap();
    let told = |minute| {
        let to = tempfile::tempdir().unwrap();
        let b = build_in(dir.path(), to.path(), minute, Room::default()).unwrap();
        (b.newest, b.named.into_iter().collect::<Vec<_>>())
    };
    assert_eq!(told(2), (900, vec![(1, 4), (2, 300)]));
    // Without a proven copy near it, every pack is opened.
    for file in files(&dir.path().join("app")) {
        if file.ends_with(".proof") {
            std::fs::remove_file(file).unwrap();
        }
    }
    let to = tempfile::tempdir().unwrap();
    let b = build_unproven(dir.path(), to.path(), 2).unwrap();
    assert_eq!((b.newest, b.named), (900, [(1, 4), (2, 300)].into()));
}

/// A build that is to end looks at no further file, in each of its three searches.
#[test]
fn a_search_ends_with_the_build() {
    let ran = ran();
    let whole = backed_up(&ran);
    let (copies, packs) = (cloned(whole.path()), cloned(whole.path()));
    std::fs::remove_dir_all(copies.path().join(PIECES)).unwrap();
    std::fs::remove_dir_all(packs.path().join("app")).unwrap();
    let (to, want) = (tempfile::tempdir().unwrap(), Want::default());
    let stopping = CancellationToken::new();
    let build = |dir| Build {
        dir,
        cluster_key: &KEY,
        app: "app",
        want: &want,
        own: OWN,
        release: "test",
        node: 1,
        to: to.path(),
        stopping: &stopping,
        until: Instant::now(),
        known: &[],
    };
    for dir in [copies.path(), packs.path()] {
        let e = build(dir).at_hand().err().unwrap();
        assert_eq!(e.code(), "BUILD_TOO_LONG");
    }
    let e = build(packs.path()).latest_doubts(&history(), &mut Unreads::default(), |_| true);
    assert_eq!(e.err().unwrap().code(), "BUILD_TOO_LONG");
}

/// Who asks how a build goes hears that it looks through its files, and no longer once it replays.
#[test]
fn a_build_says_that_it_searches() {
    let ran = ran();
    let dir = backed_up(&ran);
    for minute in 1000..3000 {
        let name = format!("{minute}.1.0000000000000000.pack");
        std::fs::write(dir.path().join(PIECES).join(name), b"x").unwrap();
    }
    let to = tempfile::tempdir().unwrap();
    let want = Want {
        minute: 1,
        ..Want::default()
    };
    let builds = Builds::default();
    let turn = builds.start(asked()).unwrap();
    let searching = || builds.now().as_ref().unwrap().searching;
    std::thread::scope(|s| {
        let built = s.spawn(|| build_on(&turn, dir.path(), to.path(), &want, Room::default()));
        let mut said = false;
        while !built.is_finished() {
            said |= searching();
        }
        assert!(built.join().unwrap().is_ok_and(|b| b.plan.proven));
        assert!(said && !searching());
    });
}

/// Nothing proves entry 12, and the one piece that holds it goes on: its writer's next digest, or
/// that of its end, is compared all the same.
#[test]
fn a_minute_that_ends_inside_a_piece_is_checked_at_its_next_digest() {
    let ran = ran();
    let wrong = ran.at(7).digest;
    let built = |to: u64, end, digests: Vec<DigestAt>| {
        let dir = tempfile::tempdir().unwrap();
        let _name = ran.copy_at(dir.path(), 4);
        let says = |end, digests| Says {
            proof: Some(ran.proof(4)),
            end,
            digests,
            ..Says::default()
        };
        ran.pack_as(dir.path(), 1, None, 12, &says(None, Vec::new()));
        ran.pack_as(dir.path(), 2, Some(5), to, &says(end, digests));
        let out = tempfile::tempdir().unwrap();
        build_unproven(dir.path(), out.path(), 1).map(|b| rows_of_built(out.path(), &b))
    };
    let at_16 = |digest| vec![DigestAt { index: 16, digest }];
    assert!(built(29, None, at_16(ran.at(16).digest)).unwrap() == ran.rows[12]);
    let e = built(29, None, at_16(wrong)).unwrap_err().to_string();
    assert!(e.contains("at entry 16, the node that wrote it"), "{e}");
    assert!(built(14, None, Vec::new()).unwrap() == ran.rows[12]);
    let e = built(14, Some(wrong), Vec::new()).unwrap_err().to_string();
    assert!(e.contains("at entry 14, the node that wrote it"), "{e}");
}
