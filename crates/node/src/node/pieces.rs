//! The writer of packs: once a minute, the log entries of every app this node backs up go into one
//! file for all of them ([`crate::backup::pack`]), which a build replays to a minute
//! ([operator](https://calimero-network.github.io/core/protocol/operator/#pieces)).
//!
//! An app's mark is the last of its entries that this node's packs hold. It moves only once the pack
//! was read back under its name, and is read from the directory after a start.
//!
//! Beside the packs each app gets a full copy ([`crate::backup::copy`]) that a build starts from,
//! written as a task of its own whenever `Chain::copy_due` says so.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use calimero_log::digest::DIGEST_EVERY;
use calimero_log::state_copy::{CopyWriter, COPY_FORMAT};
use calimero_log::types::{Entry, EntryPayload, LogId};
use calimero_log::{
    DigestAt, Digests, Group, GroupId, LogRead, NodeId, StateDigest, SteadyFile, DIGEST_VERSION,
};
use tracing::{error, warn};

use super::backup_files::{disk_is_low, NoRoom};
use super::difference::Found;
use super::digests::Packed;
use super::proof::{Outcome, Proof};
use super::{off_workers, Listed, Node};
use crate::app::AppMachine;
use crate::backup::build::PIECES;
use crate::backup::copy::{self, Copy, CopyManifest};
use crate::backup::pack::{
    self, Doubt, End, History, Pack, PackWriter, PartHash, PieceOf, Proving, RowOf,
};
use crate::backup::uploads::{uploader, Uploader, Uploads};
use crate::backup::{
    reason, CheckedGroup, GroupBackup, PiecesBackup, SegmentHash, MANIFEST_SUFFIX,
};
use crate::component::{decode_entry, ComponentCmd};
use crate::system::cluster_version::Feature;
use crate::system::OrgQuotas;

/// How often every app has a row in a pack, in minutes: until its next row nothing says that a
/// quiet app's minutes were quiet.
pub const ALL_APPS_EVERY: u64 = 10;
/// How much of a log is read at once.
const READ_BYTES: usize = 4 << 20;
/// How many packs in a row may fail before that is an error.
const FAILED_IN_A_ROW: u32 = 3;
/// What a row of a state takes where nothing has counted them.
const ROW_BYTES: u64 = 100;
/// A full copy is due this long after the first piece since the last one, in seconds.
const COPY_EVERY: u64 = 7 * DAY;
/// The least time between a copy that was never proven and the next, in seconds.
const COPY_AGAIN_AFTER: u64 = DAY;
/// How long after an app's full copy went from the directory another is due, in seconds.
const COPY_GONE_FOR: u64 = 10 * 60;
/// How long an app has no new entry before its copy is of its last one, whatever that is.
const COPY_QUIET: Duration = Duration::from_secs(10);
/// A copy is due once the pieces since the last are larger than ten times the state, or than the first
/// of these where that is more, or than the second where it is less.
const COPY_FROM_BYTES: u64 = 256 << 20;
const COPY_AT_MOST_BYTES: u64 = 10 << 30;
/// How much work of a replay makes one due.
const COPY_WORK: u64 = 10_000_000 * ENTRY_WORK;
/// What an entry counts, where a row it writes counts one.
const ENTRY_WORK: u64 = 4;
const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
/// How long an app's newest states may stay unproven before its backup is not good, in seconds.
const PROVEN_WITHIN: u64 = 10 * 60;
/// How long the groups that go at once wait for their last pieces, all together.
const LAST_PIECE_WITHIN: Duration = Duration::from_secs(30);

/// How long a log is kept that its leader told of once: some of its minutes may not get here.
const TOLD_FOR: u64 = 10 * 60;

type AppGroup = Group<AppMachine>;

/// What this node knows of the packs it wrote.
#[derive(Default)]
pub(crate) struct Pieces {
    state: Mutex<State>,
    /// The groups whose log is kept, each from the entry after this index on.
    held: Mutex<BTreeMap<GroupId, u64>>,
    /// The groups led elsewhere whose log is kept: from the entry after which index on, and when
    /// that was last said, Unix seconds.
    told: Mutex<BTreeMap<GroupId, (u64, u64)>>,
    /// Told after each pass: a full copy may be due.
    copies_due: Arc<tokio::sync::Notify>,
    /// Held while the node writes full copies.
    pub(super) copying: tokio::sync::Mutex<()>,
}

/// The packs that may not be uploaded yet, by name, with what each holds.
type NotUploaded = BTreeMap<String, Vec<Reach>>;

/// The entries of one group in a pack: those after `before`, up to `last`.
#[derive(Clone, Copy, Debug)]
struct Reach {
    group: GroupId,
    before: Option<LogId>,
    last: LogId,
}

#[derive(Default)]
struct State {
    /// Whether what a crash left unfinished was looked for since the start.
    tidied: bool,
    /// Whether the marks were read from the directory since the start.
    read: bool,
    chains: BTreeMap<History, Chain>,
    not_uploaded: NotUploaded,
    /// The minute of the last pack with a row of every app.
    all_named: u64,
    failed_in_a_row: u32,
    /// `None` before the first pass.
    mode: Option<Mode>,
    fault: Option<Fault>,
    /// Whether the bucket answered the uploader within the last hour.
    uploads: bool,
    /// The apps the last pass failed for.
    failed: BTreeSet<String>,
    /// Whether the last pass kept the logs of all apps this node wrote for, none for want of room.
    kept_all: bool,
    /// Why the next pack of a group would not go on from the one before, where that is known.
    gap_causes: BTreeMap<GroupId, GapCause>,
    /// How often a pack did not go on from the one before, by [`GapCause`].
    gaps: [u64; GapCause::ALL.len()],
}

/// Why the log did not reach back to an app's last pack here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GapCause {
    /// This node has just begun to write for the app: it kept no log for it before.
    Began,
    /// The log kept for the packs reached a limit.
    Limit,
    Other,
}

impl GapCause {
    pub(crate) const ALL: [Self; 3] = [Self::Began, Self::Limit, Self::Other];

    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Began => "began",
            Self::Limit => "limit",
            Self::Other => "other",
        }
    }
}

/// Why the node begins no pieces, or does not know the ones it writes to be taken away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// The cluster version does not bring pieces yet.
    ClusterVersion,
    /// The node is not told of a program that copies the backups away, or not where to.
    NoUploader,
    /// Its state file names another address than the node is told.
    OtherUrl,
    /// Its state file does not read, or tells no answer in the last 7 days.
    UploaderSilent,
}

impl Fault {
    const fn code(self) -> &'static str {
        match self {
            Self::ClusterVersion => "clusterVersion",
            Self::NoUploader => "noUploader",
            Self::OtherUrl => "otherUrl",
            Self::UploaderSilent => "uploaderSilent",
        }
    }
}

/// What the backups of this node's apps are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Whole states.
    States,
    Pieces,
    /// Pieces, and none is written: the disk is nearly full.
    Stopped,
}

/// The pieces of one history of an app that this node wrote.
#[derive(Clone, Debug, Default, PartialEq)]
struct Chain {
    mark: Option<LogId>,
    /// The state's digest at the mark.
    digest: Option<StateDigest>,
    /// What its last row says: where the log ended, and whether nothing was after it.
    told: Option<(LogId, bool)>,
    /// Since when no majority says where the log ends, Unix seconds.
    open_since: Option<u64>,
    /// The parts of files the app listed at the mark; `None`: not known since the start.
    parts: Option<BTreeSet<SegmentHash>>,
    /// This node's newest full copy.
    copy: Option<Copied>,
    /// The pieces since, by the hour.
    since: Vec<Since>,
    /// The last entry after that copy that pieces do not go on to: only a copy that holds it is one
    /// to build from.
    gap: Option<LogId>,
    /// Whether the copy there was went from the directory.
    copy_went: bool,
    /// When the newest piece was written, Unix seconds.
    at: Option<u64>,
    /// When the entry at the mark was applied.
    applied_at: Option<Applied>,
    /// Since when there is a state after the newest proven one, Unix seconds.
    unproven_since: Option<u64>,
    /// The segments of the files the state lists.
    segments: Option<Arc<[SegmentHash]>>,
    /// The newest state of it that is proven.
    proof: Option<Proof>,
    /// What the packs say of differences between its replicas.
    doubt: Option<Doubt>,
    /// Since when root does not tell of them, Unix seconds.
    not_known_since: Option<u64>,
    /// Why the last full copy that was due was not written, one of [`reason`]'s.
    copy_fault: Option<&'static str>,
}

/// When an entry was applied, Unix seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Applied {
    pub(super) at: u64,
    /// Not known: by `at` at the latest.
    pub(super) guessed: bool,
}

impl Applied {
    /// When `last` was, by `now`: known only of the `newest` entry, which came so long ago.
    fn of(last: LogId, newest: Option<(LogId, Duration)>, now: u64) -> Self {
        let ago = newest.filter(|(newest, _)| *newest == last);
        Self {
            at: now.saturating_sub(ago.map_or(0, |(_, ago)| ago.as_secs())),
            guessed: ago.is_none(),
        }
    }
}

/// What is done with each row of a state, its key and its value.
type EachRow<'a> = dyn FnMut(&[u8], &[u8]) -> eyre::Result<()> + 'a;

/// What a full copy says of itself.
#[derive(Clone, Debug, PartialEq)]
struct Copied {
    name: String,
    /// How large its file is.
    file_bytes: u64,
    /// The proof beside it, while nothing stands against it.
    proof: Option<Proof>,
    /// Whether its rows were seen to sum to the digest the node kept: only then does a proof on both
    /// sides of it, which is of kept digests, hold for it. Not known since the start.
    as_kept: bool,
    last: LogId,
    /// When its last entry was applied.
    applied_at: Applied,
    /// When it was written, Unix seconds.
    at: u64,
    digest_version: u32,
    bytes: u64,
    rows: u64,
}

/// Pieces written in one hour.
#[derive(Clone, Debug, Default, PartialEq)]
struct Since {
    /// When the first was, Unix seconds, and the index the last ends at.
    at: u64,
    last: u64,
    bytes: u64,
    work: u64,
}

/// An app's row, ready to be written.
struct Ready {
    group: Arc<AppGroup>,
    of: History,
    committed: LogId,
    complete: bool,
    applied_at: Applied,
    confirmed_at: Option<u64>,
    proof: Option<Proof>,
    proving: Proving,
    doubt: Option<Doubt>,
    new: Option<New>,
    /// Where the next piece goes on from, when the log did not reach the mark.
    base: Option<LogId>,
    gap: Option<GapCause>,
}

/// What the voters and root say of some groups.
struct Judged {
    found: BTreeMap<GroupId, Found>,
    proofs: BTreeMap<GroupId, Proof>,
    /// Those whose voters differ now.
    differ: BTreeSet<GroupId>,
}

/// The entries after the mark, or where to go on instead.
enum Next {
    New(Box<New>),
    /// The last applied entry, where the state here did not come from the entries before it, or the
    /// log reached a limit.
    Base(LogId, GapCause),
}

/// The entries after an app's mark.
struct New {
    /// The last entry the log no longer has, where it does not go on from the mark.
    gap: Option<LogId>,
    gap_cause: Option<GapCause>,
    segments: Arc<[SegmentHash]>,
    /// The work its entries are, once they were read.
    work: Cell<u64>,
    before: Option<LogId>,
    last: LogId,
    digests: Vec<DigestAt>,
    added: Vec<PartHash>,
    removed: Vec<PartHash>,
    /// Whether `added` lists every part the state has.
    whole_parts: bool,
    parts: BTreeSet<SegmentHash>,
    end: End,
}

/// Why no pack was written.
enum Void {
    /// The app that is this many rows down failed; the others can be written without it.
    App(usize, eyre::Report),
    Pack(eyre::Report),
}

impl<E: Into<eyre::Report>> From<E> for Void {
    fn from(e: E) -> Self {
        Self::Pack(e.into())
    }
}

/// Where a pack goes and whose it is.
struct Place<'a> {
    /// The backup directory, and that of the packs in it.
    root: &'a Path,
    dir: PathBuf,
    key: &'a [u8; 32],
    node: NodeId,
    minute: u64,
    /// When writing is given up.
    until: Option<Instant>,
}

/// A pack's file, which remembers that a write to it failed: no app's fault.
struct Out {
    file: BufWriter<SteadyFile>,
    failed: Rc<Cell<bool>>,
}

impl Out {
    fn note<T>(&self, done: std::io::Result<T>) -> std::io::Result<T> {
        self.failed.set(self.failed.get() || done.is_err());
        done
    }
}

impl Write for Out {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let done = self.file.write(bytes);
        self.note(done)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let done = self.file.flush();
        self.note(done)
    }
}

/// Gives the synced file `tmp` the name `name` in `dir`, never over a file that is there.
fn publish(dir: &Path, tmp: &Path, name: &str) -> eyre::Result<()> {
    let path = dir.join(name);
    eyre::ensure!(!path.try_exists()?, "a pack of that name is there");
    std::fs::rename(tmp, path)?;
    step(dir, Step::Renamed)?;
    crate::backup::sync_dir(dir)?;
    #[cfg(feature = "testing")]
    crate::testing::damage_pack(dir, name)?;
    step(dir, Step::Synced)
}

/// Reads every piece of the pack `name` in `dir` to its end. Answers the bytes of each app's.
fn read_back(place: &Place<'_>, name: &str) -> eyre::Result<Vec<u64>> {
    let mut pack = open(place, name)?;
    for row in 0..pack.apps() {
        for piece in 0..pack.row(row)?.pieces.len() {
            pack.piece(row, piece, |_| Ok(()))?;
        }
    }
    step(&place.dir, Step::ReadBack)?;
    Ok((0..pack.apps()).map(|n| pack.piece_bytes(n)).collect())
}

/// The newest full copy of that history that `place`'s node wrote.
fn own_copy(place: &Place<'_>, of: &History) -> Option<Copied> {
    let names = copy::names(&place.root.join(&of.app)).ok()?;
    names.iter().rev().find_map(|name| {
        let looked = Copy::look(place.root, place.key, &of.app, name, crate::RELEASE_VERSION);
        let manifest = looked.ok().flatten()?;
        let own = manifest.of == *of && manifest.node == place.node;
        (own.then(|| Copied::of(place.root, place.key, name.clone(), manifest)))?.ok()
    })
}

/// Puts `proof` beside a full copy, unless it says the state there was another.
fn put_proof(
    dir: &Path,
    key: &[u8; 32],
    of: &History,
    copied: &Copied,
    proof: &Proof,
) -> eyre::Result<()> {
    let manifest = Copy::look(dir, key, &of.app, &copied.name, crate::RELEASE_VERSION)?;
    let manifest = manifest.ok_or_else(|| eyre::eyre!("a full copy is another file"))?;
    eyre::ensure!(
        proof.at.index > copied.last.index || proof.at.digest == manifest.digest,
        "a full copy is not the state the replicas had"
    );
    let copy = Copy {
        path: dir.join(&of.app).join(&copied.name),
        name: copied.name.clone(),
        manifest,
    };
    copy.put_proof(key, proof)
}

/// How much work of a replay `entry` is.
fn work_of(entry: &Entry) -> u64 {
    let EntryPayload::Normal(command) = &entry.payload else {
        return ENTRY_WORK;
    };
    let rows = match decode_entry(&command.0) {
        Ok(ComponentCmd::Init { outcome, .. }) => outcome.diff.len(),
        Ok(ComponentCmd::Call(call)) => call.outcome.diff.len(),
        Ok(ComponentCmd::Tick(tick)) => tick.outcome.diff.len(),
        _ => 0,
    };
    ENTRY_WORK + rows as u64
}

/// The segments of the files `g`'s state lists now.
fn segments_of(g: &AppGroup) -> eyre::Result<Arc<[SegmentHash]>> {
    let listed = |m: &AppMachine| {
        m.listed_segments()
            .cloned()
            .map(SegmentHash::try_from)
            .collect()
    };
    g.read_local(|m, _| listed(m))
}

fn open(place: &Place<'_>, name: &str) -> eyre::Result<Pack<BufReader<std::fs::File>>> {
    let file = BufReader::new(crate::backup::open_file(&place.dir.join(name))?);
    Pack::open(file, place.key, name, crate::RELEASE_VERSION)
}

/// Deletes the full copies a crash kept `place`'s node from finishing: the uploader would wait for
/// their manifests for ever.
fn drop_unfinished(place: &Place<'_>) {
    let apps = crate::backup::app_names(place.root).unwrap_or_default();
    for app in apps {
        let own = crate::RELEASE_VERSION;
        match copy::drop_unfinished(place.root, place.key, &app, place.node, own) {
            Ok(0) => {}
            Ok(copies) => warn!(app = %app, copies, "deleted full copies that were never finished"),
            Err(e) => {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(app = %app, %error_kind, "a full copy that was never finished stays");
            }
        }
    }
}

/// What the packs `place`'s node wrote say of each app's mark. What it left unfinished is removed.
fn read_chains(place: &Place<'_>) -> eyre::Result<(BTreeMap<History, Chain>, NotUploaded)> {
    let mut chains = BTreeMap::<History, Chain>::new();
    let mut not_uploaded = NotUploaded::new();
    let files = match std::fs::read_dir(&place.dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((chains, not_uploaded)),
        files => files?,
    };
    let mut own = Vec::new();
    for file in files {
        let name = file?.file_name().to_string_lossy().into_owned();
        let whole = name.strip_prefix('.').and_then(|n| n.strip_suffix(".tmp"));
        let is_own = |n: &str| pack::parse_name(n).filter(|(_, node)| *node == place.node);
        if whole.is_some_and(|n| is_own(n).is_some()) {
            std::fs::remove_file(place.dir.join(&name))?;
        } else if let Some((minute, _)) = is_own(&name) {
            own.push((minute, name));
        }
    }
    own.sort();
    let newest = own.last().map(|(minute, _)| *minute);
    for of_minute in own.chunk_by(|a, b| a.0 == b.0) {
        let mut rows = Vec::new();
        for (minute, name) in of_minute {
            // Only a pack of the last minute may be one that was not read back yet.
            let read = (Some(*minute) == newest).then(|| read_back(place, name).map(drop));
            let pack = read.unwrap_or(Ok(())).and_then(|()| open(place, name));
            let pack = match pack {
                Ok(pack) => pack,
                Err(e) => {
                    let error_kind = crate::log_safe::kind(e.as_ref());
                    warn!(pack = %name, %error_kind, "a pack of this node does not read: its entries are written again");
                    continue;
                }
            };
            let all = 0..pack.apps();
            let row = |n| Some((pack.row(n).ok()?.clone(), pack.piece_bytes(n), name));
            rows.extend(all.filter_map(row));
        }
        // Their names do not tell which of one minute was written first.
        rows.sort_by_key(|(row, ..)| reach(row));
        for (row, bytes, name) in rows {
            let chain = chains.entry(row.of.clone()).or_insert_with(|| Chain {
                copy: own_copy(place, &row.of),
                ..Chain::default()
            });
            chain.add(&row, of_minute[0].0 * 60, bytes);
            if let (Some(first), Some(last)) = (row.pieces.first(), row.pieces.last()) {
                let of = not_uploaded.entry(name.clone()).or_default();
                of.push(Reach {
                    group: row.of.group,
                    before: first.before,
                    last: last.last,
                });
            }
        }
    }
    Ok((chains, not_uploaded))
}

/// How far the log had come when its node wrote `row`: of two rows the later one has the greater.
fn reach(row: &pack::Row) -> impl Ord {
    let held = row.pieces.last().map(|p| p.last);
    let held = held.or(row.committed.filter(|_| row.complete));
    let proof = row.proof.as_ref().map(|p| (p.at.index, p.decided_at));
    (held, row.committed, proof)
}

impl Copied {
    /// The copy `name` in `root`, as its manifest and its proof say.
    fn of(root: &Path, key: &[u8; 32], name: String, m: CopyManifest) -> eyre::Result<Self> {
        let path = root.join(&m.of.app).join(&name);
        let file_bytes = m.file_bytes;
        eyre::ensure!(
            std::fs::metadata(&path)?.len() == file_bytes,
            "a full copy is cut short"
        );
        let copy = Copy {
            path,
            name,
            manifest: m,
        };
        let proof = copy.proof(key).ok().flatten();
        let Copy {
            name, manifest: m, ..
        } = copy;
        Ok(Self {
            name,
            file_bytes,
            proof,
            as_kept: false,
            last: m.last,
            applied_at: Applied {
                at: m.at,
                guessed: m.guessed,
            },
            at: m.known_at(),
            digest_version: m.digest_version,
            bytes: m.state_bytes,
            rows: m.state_rows,
        })
    }

    /// Whether its file or its manifest is gone from `app_dir`, or the file is cut. Damage that keeps
    /// the size shows only when the copy is read.
    fn is_gone(&self, app_dir: &Path) -> bool {
        let len = |name: &str| match std::fs::metadata(app_dir.join(name)) {
            Ok(m) => Some(m.len()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_unknown) => Some(self.file_bytes),
        };
        let manifest = format!("{}{MANIFEST_SUFFIX}", self.name);
        len(&self.name) != Some(self.file_bytes) || len(&manifest).is_none()
    }
}

impl Chain {
    /// Takes in what a later pack, written `at`, says. A row without a piece whose log is not
    /// complete names an entry no pack may hold.
    fn add(&mut self, row: &crate::backup::pack::Row, at: u64, bytes: u64) {
        if let Some(committed) = row.committed {
            self.tell(committed, row.complete, at);
        }
        let proven = self.proven_at();
        if row.proof.is_some() {
            self.proof.clone_from(&row.proof);
        }
        self.doubt = both(self.doubt, row.doubt);
        if let Some(piece) = row.pieces.last().filter(|p| Some(p.last) > self.mark) {
            let copied = self.copy.as_ref().map(|c| c.last);
            if Some(piece.last) > copied {
                // What its entries wrote is not in the table: a row each.
                let entries = row.pieces.iter().map(|p| p.entries).sum::<u64>();
                self.count(at, piece.last, bytes, entries * (ENTRY_WORK + 1));
            }
            let before = row.pieces.first().and_then(|p| p.before);
            self.note_gap(before.filter(|b| Some(*b) > self.mark));
            self.mark = Some(piece.last);
            self.digest = Some(piece.end.digest);
            self.at = Some(at);
            self.applied_at = Some(Applied {
                at: piece.end.at,
                guessed: piece.end.guessed,
            });
        }
        if let Some(end) = row
            .committed
            .filter(|c| row.complete && Some(*c) > self.mark)
        {
            self.go_on_from(end, at);
            self.applied_at = row.at.map(|at| Applied {
                at,
                guessed: row.guessed,
            });
        }
        self.judge_proof(proven, at);
    }

    /// `ready` is in a pack that was read back, with a piece of so many `bytes`.
    fn wrote(&mut self, ready: Ready, at: u64, bytes: u64) {
        let proven = self.proven_at();
        self.tell(ready.committed, ready.complete, at);
        self.applied_at = Some(ready.applied_at);
        self.doubt = ready.doubt;
        if ready.proof.is_some() {
            self.proof = ready.proof;
        }
        if let Some(new) = ready.new {
            self.count(at, new.last, bytes, new.work.get());
            self.note_gap(new.gap);
            self.mark = Some(new.last);
            self.digest = Some(new.end.digest);
            self.at = Some(at);
            self.parts = Some(new.parts);
            self.segments = Some(new.segments);
        }
        if let Some(base) = ready.base {
            self.go_on_from(base, at);
        }
        self.judge_proof(proven, at);
    }

    fn tell(&mut self, committed: LogId, complete: bool, at: u64) {
        self.told = Some((committed, complete));
        self.open_since = (!complete).then(|| self.open_since.unwrap_or(at));
    }

    /// Whether the newest minute at `now` cannot be built, for no majority said where the log ended
    /// in it or in the one before.
    fn ends_unknown(&self, now: u64) -> bool {
        self.open_since.is_some_and(|since| now / 60 > since / 60)
    }

    /// The next piece goes on from `mark`, up to which the pieces do not go. Only a full copy after
    /// it holds the state there.
    fn go_on_from(&mut self, mark: LogId, at: u64) {
        if Some(mark) > self.copy.as_ref().map(|c| c.last) {
            self.count(at, mark, 0, 0);
        }
        self.note_gap(Some(mark));
        (self.mark, self.at) = (Some(mark), Some(at));
        (self.digest, self.parts, self.segments) = (None, None, None);
    }

    /// Notes that no piece ends at `before`, which the next goes on from, unless the copy holds it.
    fn note_gap(&mut self, before: Option<LogId>) {
        if before > self.copy.as_ref().map(|c| c.last) {
            self.gap = self.gap.max(before);
        }
    }

    /// Notes at `at` whether the mark is proven, where the newest proof was of `before`.
    fn judge_proof(&mut self, before: Option<u64>, at: u64) {
        let proven = self.proven_at();
        if proven >= self.mark.map(|m| m.index) {
            self.unproven_since = None;
        } else if proven > before {
            self.unproven_since = Some(at);
        } else {
            let _since = self.unproven_since.get_or_insert(at);
        }
    }

    /// Takes in at `now` what is recorded of a difference between the replicas, and drops the proofs
    /// that `doubt` voids.
    fn settle(&mut self, found: Found, doubt: Option<Doubt>, now: u64) {
        if found == Found::NotKnown {
            let _since = self.not_known_since.get_or_insert(now);
        } else {
            self.not_known_since = None;
        }
        let Some(doubt) = doubt else {
            return;
        };
        let voided = |proof: &mut Proof| doubt.voids(proof);
        if self.proof.take_if(voided).is_some() {
            let _since = self.unproven_since.get_or_insert(now);
        }
        if let Some(copy) = &mut self.copy {
            let _voided = copy.proof.take_if(voided);
        }
    }

    fn count(&mut self, at: u64, last: LogId, bytes: u64, work: u64) {
        let begun = self.since.last().is_some_and(|s| s.at / HOUR == at / HOUR);
        if !begun {
            self.since.push(Since {
                at,
                ..Since::default()
            });
        }
        if let Some(hour) = self.since.last_mut() {
            hour.last = last.index;
            hour.bytes += bytes;
            hour.work += work;
        }
    }

    /// A full copy was written, by `now`: what it holds needs no other.
    fn copied(&mut self, copy: Copied, now: u64) {
        self.since.retain(|s| s.last > copy.last.index);
        for hour in &mut self.since {
            // A clock that was ahead dated some later than now.
            hour.at = hour.at.max(copy.at).min(now);
        }
        self.gap.take_if(|gap| *gap <= copy.last);
        (self.copy, self.copy_went) = (Some(copy), false);
        self.copy_fault = None;
    }

    /// Its full copy is gone: another is due in a while, though the app stays quiet.
    fn copy_gone(&mut self, now: u64) {
        (self.copy, self.copy_went) = (None, true);
        if let (Some(mark), true) = (self.mark, self.since.is_empty()) {
            self.count(now, mark, 0, 0);
        }
    }

    /// Whether no full copy is one its newest pieces go on from: its newest minute cannot be built.
    const fn lacks_copy(&self) -> bool {
        self.copy.is_none() || self.gap.is_some()
    }

    /// Whether a full copy is due at `now`, for a state of `state` bytes. Of an app that wrote nothing
    /// since the last, only where no digest of this release compares with it.
    fn copy_due(&self, state: u64, now: u64) -> bool {
        let other_digest = |c: &Copied| c.digest_version != DIGEST_VERSION;
        if self.copy.as_ref().is_some_and(other_digest) {
            return true;
        }
        let Some(first) = self.since.first() else {
            return false;
        };
        if self.lacks_copy() && !self.copy_went {
            return true;
        }
        if self.never_proven(now) {
            return true;
        }
        let bytes: u64 = self.since.iter().map(|s| s.bytes).sum();
        let work: u64 = self.since.iter().map(|s| s.work).sum();
        let large = state.saturating_mul(10);
        let after = match self.copy {
            Some(_) => COPY_EVERY,
            None => COPY_GONE_FOR,
        };
        is_old(first.at, after, now)
            || bytes > large.clamp(COPY_FROM_BYTES, COPY_AT_MOST_BYTES)
            || work >= COPY_WORK
    }

    /// Whether a state after the last copy is proven and that copy no longer can be: digests reach
    /// back a few minutes.
    fn never_proven(&self, now: u64) -> bool {
        self.copy.as_ref().is_some_and(|c| {
            c.proof.is_none()
                && self.proven_at() > Some(c.last.index + DIGEST_EVERY)
                && is_old(c.at, COPY_AGAIN_AFTER, now)
        })
    }

    /// When `last` was applied, where the last pack or the full copy ends at it.
    fn when_applied(&self, last: LogId) -> Option<Applied> {
        let of_copy = self.copy.as_ref().filter(|c| c.last == last);
        self.applied_at
            .filter(|_| self.mark == Some(last))
            .or(of_copy.map(|c| c.applied_at))
    }

    /// The index its newest proof is of.
    fn proven_at(&self) -> Option<u64> {
        self.proof.as_ref().map(|p| p.at.index)
    }

    /// How many rows a state of `bytes` may have, by those of the last copy.
    fn rows_in(&self, bytes: u64) -> u64 {
        match &self.copy {
            Some(c) if c.bytes > 0 => {
                let rows = u128::from(bytes) * u128::from(c.rows) / u128::from(c.bytes);
                u64::try_from(rows).unwrap_or(u64::MAX)
            }
            _ => bytes.div_ceil(ROW_BYTES),
        }
    }
}

/// What two packs say of differences between an app's replicas.
fn both(a: Option<Doubt>, b: Option<Doubt>) -> Option<Doubt> {
    a.into_iter().chain(b).reduce(Doubt::and)
}

/// How the attempt ended to prove a state whose last entry is `applied`: `answered` with `proof`, or
/// not made as `proof` is of that entry.
fn proving_of(differs: bool, answered: bool, proof: Option<&Proof>, applied: u64) -> Proving {
    if differs {
        Proving::Differ
    } else if proof.is_some_and(|p| answered || p.at.index >= applied) {
        Proving::Proven
    } else {
        Proving::NotYet
    }
}

/// Whether a state may be proven while that is recorded of a difference between the replicas.
const fn is_settled(found: Found) -> bool {
    matches!(found, Found::Never | Found::Closed { .. })
}

/// Whether what is dated `at` is `age` old at `now`. One of a later date is: the clock was ahead, and
/// it would be too young until then.
fn is_old(at: u64, age: u64, now: u64) -> bool {
    now.checked_sub(at).is_none_or(|since| since >= age)
}

/// Where a test stops the writer, as a crash there would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Written,
    FileSynced,
    Renamed,
    Synced,
    ReadBack,
}

#[cfg(feature = "testing")]
pub(crate) fn step(dir: &Path, step: Step) -> eyre::Result<()> {
    eyre::ensure!(!crate::testing::pieces_stop(dir, step), Crashed);
    Ok(())
}

#[cfg(not(feature = "testing"))]
#[allow(clippy::unnecessary_wraps, reason = "a test has it fail")]
pub(crate) const fn step(_dir: &Path, _step: Step) -> eyre::Result<()> {
    Ok(())
}

/// A test stopped the writer: what it left stays.
#[derive(Debug, thiserror::Error)]
#[error("a test stopped the writer here")]
pub(crate) struct Crashed;

/// The entries after `after` up to `last`, a bounded step at a time.
struct Entries<'a> {
    read: Box<dyn Fn(Option<u64>) -> eyre::Result<LogRead> + 'a>,
    after: Option<u64>,
    last: u64,
    at_hand: std::vec::IntoIter<Entry>,
    until: Option<Instant>,
    /// The work of those given out.
    work: &'a Cell<u64>,
}

impl Iterator for Entries<'_> {
    type Item = eyre::Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.after == Some(self.last) {
            return None;
        }
        if self.until.is_some_and(|until| Instant::now() >= until) {
            return Some(Err(eyre::eyre!("it was not read in time")));
        }
        if self.at_hand.as_slice().is_empty() {
            match (self.read)(self.after) {
                Ok(LogRead::Entries { entries, .. }) => self.at_hand = entries.into_iter(),
                Ok(LogRead::Cut | LogRead::Behind) => {
                    return Some(Err(eyre::eyre!("the log was cut while it was read")))
                }
                Err(e) => return Some(Err(e)),
            }
        }
        let entry = self.at_hand.next();
        self.after = entry.as_ref().map(|e| e.log_id.index).or(self.after);
        self.work
            .set(self.work.get() + entry.as_ref().map_or(0, work_of));
        Some(entry.ok_or_else(|| eyre::eyre!("the log ends before its last applied entry")))
    }
}

/// Whether a pack is away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Safe {
    Yes,
    NotYet,
    /// It is gone from the directory, and the uploader does not say that it had it.
    Lost,
}

impl Safe {
    fn of(root: &Path, path: &str, uploads: &Uploads) -> Self {
        match uploads.uploaded_at(root, path) {
            Ok(Some(_)) => Self::Yes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if uploads.names(path) {
                    Self::Yes
                } else {
                    Self::Lost
                }
            }
            _ => Self::NotYet,
        }
    }
}

impl State {
    /// The entry up to which the packs of each chain need no log any more: of none before a full
    /// copy it goes on from.
    fn safe_to(&self) -> impl Iterator<Item = (&History, LogId)> {
        let mut first = BTreeMap::<GroupId, Option<LogId>>::new();
        for row in self.not_uploaded.values().flatten() {
            let before = first.entry(row.group).or_insert(row.before);
            *before = row.before.min(*before);
        }
        let chains = self.chains.iter().filter(|(_, c)| !c.lacks_copy());
        chains.filter_map(move |(of, chain)| {
            let last = first.get(&of.group).copied().unwrap_or(chain.mark)?;
            Some((of, last))
        })
    }

    /// Whether a full copy holds all that `row` does.
    fn is_copied(&self, row: &Reach) -> bool {
        let mut chains = self.chains.iter().filter(|(of, _)| of.group == row.group);
        chains.any(|(_, c)| c.copy.as_ref().is_some_and(|c| c.last >= row.last))
    }
}

impl Pieces {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn told(&self) -> MutexGuard<'_, BTreeMap<GroupId, (u64, u64)>> {
        self.told.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn held(&self) -> MutexGuard<'_, BTreeMap<GroupId, u64>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Lets go of every log kept for the packs when the writer ends without having done with a pass.
struct Holds<'a> {
    node: &'a Node,
    done: bool,
}

impl Holds<'_> {
    /// Keeps the logs until the next pass. Anew: one the engine let go is kept again only then.
    fn renew(mut self) {
        self.done = true;
        let held = self.node.pieces.held().clone();
        for (group, after) in held {
            self.node.note_limit(group);
            self.node.engine.hold_log_anew(group, after);
        }
    }
}

impl Drop for Holds<'_> {
    fn drop(&mut self) {
        if !self.done {
            for (group, _) in std::mem::take(&mut *self.node.pieces.held()) {
                self.node.engine.release_log(group);
            }
            let mut state = self.node.pieces.state();
            state.gap_causes.clear();
            state.kept_all = false;
        }
    }
}

impl Node {
    /// Keeps the log of `group` from the entry after index `after` on.
    fn hold_log(&self, group: GroupId, after: u64) {
        let _before = self.pieces.held().insert(group, after);
        self.engine.hold_log(group, after);
    }

    /// [`Self::hold_log`], also of a log the engine let go of.
    fn hold_log_anew(&self, group: GroupId, after: u64) {
        let _before = self.pieces.held().insert(group, after);
        self.engine.hold_log_anew(group, after);
    }

    fn release_log(&self, group: GroupId) {
        let _held = self.pieces.held().remove(&group);
        self.engine.release_log(group);
    }

    /// Notes if the log of `group` reached a limit: the engine forgets it once the hold moves.
    fn note_limit(&self, group: GroupId) {
        if self.engine.hold_was_broken(group) {
            let causes = &mut self.pieces.state().gap_causes;
            let _before = causes.insert(group, GapCause::Limit);
        }
    }

    /// How often a pack of this node did not go on from its last one, by why.
    pub(crate) fn pack_gaps(&self) -> [(&'static str, u64); 3] {
        let gaps = self.pieces.state().gaps;
        GapCause::ALL.map(|cause| (cause.code(), gaps[cause as usize]))
    }

    /// The id of the applied entry of `g` at `index`.
    fn id_at<M: calimero_log::Machine>(&self, g: &Group<M>, index: u64) -> Option<LogId> {
        let m = g.metrics();
        let known = [m.last_applied, m.snapshot, m.purged];
        let known = known.into_iter().flatten().find(|l| l.index == index);
        known.or_else(|| {
            let read = off_workers(|| self.engine.applied_entries(g.id(), index.checked_sub(1), 1));
            match read {
                Ok(LogRead::Entries { entries, .. }) => entries.first().map(|e| e.log_id),
                _ => None,
            }
        })
    }

    /// What the backups of apps in `dir` are now: pieces once a program takes them away, and from then
    /// on for as long as the disk has room. And what is wrong with that program, if anything.
    fn mode_in(&self, dir: &Path) -> (Mode, Option<Fault>, bool) {
        if !self.feature_logged(Feature::BackupPieces) {
            return (Mode::States, Some(Fault::ClusterVersion), false);
        }
        let state = self.config.backup_upload_state.as_deref();
        let upload = state.zip(self.config.backup_upload_url.as_deref());
        let said = upload.map(|(at, url)| uploader(at, url, self.backup_clock()));
        let fault = match said {
            None => Some(Fault::NoUploader),
            Some(Uploader::OtherUrl) => Some(Fault::OtherUrl),
            Some(Uploader::Silent) => Some(Fault::UploaderSilent),
            Some(Uploader::Works | Uploader::Late) => None,
        };
        let own = |name: &String| {
            pack::parse_name(name).is_some_and(|(_, node)| node == self.config.node_id)
        };
        // Where it does not list, that a pack is there cannot be ruled out.
        let begun = || {
            let packs = crate::backup::names(&dir.join(PIECES));
            packs.map_or(true, |names| names.iter().any(own))
        };
        let mode = if fault.is_some() && !begun() {
            Mode::States
        } else if disk_is_low(dir) {
            Mode::Stopped
        } else {
            Mode::Pieces
        };
        (mode, fault, said == Some(Uploader::Works))
    }

    /// Notes what the backups of apps are from this pass on, and logs what is wrong with that once.
    fn begin_mode(&self, dir: &Path) -> Mode {
        let (mode, fault, uploads) = off_workers(|| self.mode_in(dir));
        let before = {
            let mut state = self.pieces.state();
            let before = (state.mode, state.fault);
            (state.mode, state.fault, state.uploads) = (Some(mode), fault, uploads);
            before
        };
        if before == (Some(mode), fault) {
            return mode;
        }
        match fault {
            None | Some(Fault::ClusterVersion) => {}
            Some(why) if mode == Mode::States => warn!(
                reason = why.code(),
                "apps are backed up as whole states, which takes far more storage: set \
                 --backup-upload-state and --backup-upload-url to the uploader's, and see that it runs"
            ),
            Some(why) => warn!(
                reason = why.code(),
                "the packs of the apps' entries are not known to be taken away, and no full copy \
                 follows the first: see that the uploader runs and --backup-upload-url is its address"
            ),
        }
        if mode == Mode::Stopped && before.0 != Some(mode) {
            error!(
                "the apps' entries are backed up no more: the backup directory's disk is nearly full"
            );
        }
        mode
    }

    /// Whether pieces are the backups of this node's apps, as the last pass found it.
    pub(crate) fn backs_apps_up_in_pieces(&self) -> bool {
        matches!(self.pieces.state().mode, Some(Mode::Pieces | Mode::Stopped))
    }

    /// Whether no piece is written because the disk is nearly full.
    pub(crate) fn pieces_stopped(&self) -> bool {
        self.pieces.state().mode == Some(Mode::Stopped)
    }

    /// Why the last pass began no pieces, or did not know them to be taken away.
    pub(crate) fn pieces_fault(&self) -> Option<&'static str> {
        self.pieces.state().fault.map(Fault::code)
    }

    /// The minute's pack in `dir`: what each app of `listed` that this node backs up applied since
    /// its mark. Answers the apps, or the pack, it failed for.
    pub(super) async fn write_pieces(
        &self,
        dir: &Path,
        listed: &[Listed],
    ) -> Vec<(String, eyre::Report)> {
        let mode = self.begin_mode(dir);
        let place = self.packs_in(dir);
        // In every mode: the system group's full copies are not of the pieces.
        if !std::mem::replace(&mut self.pieces.state().tidied, true) {
            off_workers(|| drop_unfinished(&place));
        }
        let holds = Holds {
            node: self,
            done: false,
        };
        if mode != Mode::Pieces {
            // One lets older files go, and may take less room than the packs keep.
            self.pieces.copies_due.notify_one();
            // What there is of each app is still told.
            let known = (mode == Mode::Stopped).then(|| self.know_marks(&place, &[]));
            let unread = known.and_then(Result::err);
            return unread.map(|e| (PIECES.to_owned(), e)).into_iter().collect();
        }
        let apps = listed.iter().filter_map(|item| match item {
            Listed::App(app, g) if self.still_ours(item, false)() => {
                Some((self.history(app, g)?, Arc::clone(g)))
            }
            _ => None,
        });
        let apps: Vec<_> = apps.collect();
        self.hold_only(&apps);
        let mut failed = Vec::new();
        if let Err(e) = self.know_marks(&place, &apps) {
            self.count_pack(Err(e), None, &mut failed);
            holds.renew();
            return failed;
        }
        if let Err(e) = self.note_apps(apps.iter().map(|(of, _)| of)) {
            let error_kind = crate::log_safe::kind(e.as_ref());
            warn!(%error_kind, "the apps in a pack are not noted: their files stay once they are deleted");
        }
        off_workers(|| self.look_for_copies(&place, &apps));
        let all = place.minute / ALL_APPS_EVERY != self.pieces.state().all_named / ALL_APPS_EVERY;
        let ready = self.ready(apps, all, &mut failed).await;
        let wrote = off_workers(|| self.write_packs(&place, ready, &mut failed));
        self.count_pack(wrote, all.then_some(place.minute), &mut failed);
        failed.extend(self.prove_copies(dir).await);
        self.pieces.state().failed = failed.iter().map(|(app, _)| app.clone()).collect();
        self.pieces.copies_due.notify_one();
        holds.renew();
        failed
    }

    fn packs_in<'a>(&'a self, dir: &'a Path) -> Place<'a> {
        Place {
            root: dir,
            dir: dir.join(PIECES),
            key: &self.cluster_key,
            node: self.config.node_id,
            minute: self.backup_clock() / 60,
            until: None,
        }
    }

    /// Writes what `groups` applied since the last pack, those this node writes for: it is about to
    /// drop them. It gives up on all that is left after `within`.
    pub async fn write_last_pieces(&self, groups: &[Arc<AppGroup>], within: Duration) {
        let mut going = groups.to_vec();
        going.retain(|g| self.pieces.held().contains_key(&g.id()));
        let Some(dir) = (self.config.backup_dir.as_ref()).filter(|_| !going.is_empty()) else {
            return;
        };
        let place = Place {
            until: Some(Instant::now() + within),
            ..self.packs_in(dir)
        };
        let app_of = |g: &Arc<AppGroup>| g.read_local(|m, _| m.app_id.clone());
        let last = tokio::time::timeout(within, async {
            let _one = self.backing_up.lock().await;
            let of = |g: &Arc<AppGroup>| Some((self.history(&app_of(g), g)?, Arc::clone(g)));
            let apps: Option<Vec<_>> = going.iter().map(of).collect();
            let mut failed = Vec::new();
            let ready = self.ready(apps?, false, &mut failed).await;
            let wrote = off_workers(|| self.write_packs(&place, ready, &mut failed));
            wrote.ok().map(|_| failed)
        });
        let failed = last.await.ok().flatten();
        for g in &going {
            let app = app_of(g);
            if (failed.as_ref()).is_none_or(|failed| failed.iter().any(|(of, _)| *of == app)) {
                warn!(app = %app, group = g.id(), "the last entries of a group that goes are in no pack");
            }
            self.release_log(g.id());
        }
    }

    /// Writes what `g`, the group of `app`, applied since the last pack. Answers whether it wrote.
    async fn write_pack_of(
        &self,
        place: &Place<'_>,
        app: &str,
        g: &Arc<AppGroup>,
    ) -> eyre::Result<bool> {
        let mut failed = Vec::new();
        let of = self.history(app, g);
        let of = of.ok_or_else(|| eyre::eyre!("root's state is not here"))?;
        let ready = self
            .ready(vec![(of, Arc::clone(g))], false, &mut failed)
            .await;
        let wrote = off_workers(|| self.write_packs(place, ready, &mut failed))?;
        failed.pop().map_or(Ok(wrote), |(_, e)| Err(e))
    }

    /// Writes a pack of each app whose kept log fills up, before the minute is over. One that fails
    /// waits for the minute's.
    pub async fn write_early_packs(&self) {
        let Some(dir) = &self.config.backup_dir else {
            return;
        };
        let _one = self.backing_up.lock().await;
        if off_workers(|| disk_is_low(dir)) {
            return;
        }
        for group in self.engine.take_filling() {
            let writes = self.pieces.held().contains_key(&group);
            let g = self
                .app_group(group)
                .filter(|g| writes && g.status().is_leader);
            let Some(g) = g.filter(|g| self.serves_app(g)) else {
                continue;
            };
            let app = g.read_local(|m, _| m.app_id.clone());
            if let Err(e) = self.write_pack_of(&self.packs_in(dir), &app, &g).await {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(app = %app, %error_kind, "an app that writes much got no early pack; the minute's is next");
            }
        }
    }

    /// What there is of `app`'s backup in pieces. `last` is what the pass before found.
    pub(super) fn checked_pieces(
        &self,
        app: &str,
        g: &AppGroup,
        last: Option<&CheckedGroup>,
    ) -> CheckedGroup {
        let (Some(of), Ok(listed)) = (self.history(app, g), segments_of(g)) else {
            return CheckedGroup::default();
        };
        let now = self.backup_clock();
        let differs = self.doubt_of(app, g.id()).is_some_and(|d| d.open);
        let mut state = self.pieces.state();
        let failed = state.failed.contains(app) || state.failed_in_a_row >= FAILED_IN_A_ROW;
        let mode = state.mode;
        let chain = state.chains.entry(of).or_default();
        let segments = Arc::clone(chain.segments.get_or_insert(listed));
        let unproven = |since: u64| now.saturating_sub(since) >= PROVEN_WITHIN;
        let wrong = if g.stopped().is_some() {
            Some(reason::STOPPED)
        } else if mode == Some(Mode::Stopped) {
            Some(reason::LOW_DISK)
        } else if failed || chain.mark.is_none() {
            Some(reason::FAILED)
        } else if differs {
            // Before a gap, which ends by itself: the operator has to decide.
            Some(reason::DIFFERS)
        } else if chain.lacks_copy() {
            Some(chain.copy_fault.unwrap_or(reason::GAP))
        } else if let Some(fault) = chain.copy_fault {
            Some(fault)
        } else if chain.unproven_since.is_some_and(unproven)
            || chain.not_known_since.is_some_and(unproven)
            || chain.ends_unknown(now)
        {
            Some(reason::NOT_PROVEN)
        } else {
            None
        };
        let found = GroupBackup {
            index: chain.mark.map(|m| m.index),
            written_at: chain.at.or(chain.mark.map(|_| now)),
            good: wrong.is_none(),
            reason: wrong.map(str::to_owned),
            pieces: Some(PiecesBackup {
                proven: chain.proven_at(),
                copy: chain.copy.as_ref().map(|c| c.last.index),
                copy_written_at: chain.copy.as_ref().map(|c| c.at),
            }),
        };
        drop(state);
        let kept = self.segments_kept(app);
        CheckedGroup::of_pieces(g.id(), found, segments, kept, now, last)
    }

    /// Whether this node has not written a full copy yet that the app's pieces go on from.
    pub(super) fn awaits_first_copy(&self, app: &str, g: &AppGroup) -> bool {
        let of = self.history(app, g);
        let state = self.pieces.state();
        let chain = of.and_then(|of| state.chains.get(&of));
        chain.is_none_or(|c| c.copy.is_none() && !c.copy_went)
    }

    /// How long an app has no new entry before a full copy waits for none.
    #[allow(clippy::unused_self, reason = "a test's clock stands still")]
    fn quiet_after(&self) -> Duration {
        #[cfg(feature = "testing")]
        if crate::testing::backup_clock_of(&self.config.data_dir).is_some() {
            return Duration::from_millis(100);
        }
        COPY_QUIET
    }

    /// [`LAST_PIECE_WITHIN`].
    #[allow(clippy::unused_self, reason = "a test sets a node's own")]
    pub(super) fn last_pieces_within(&self) -> Duration {
        #[cfg(feature = "testing")]
        if let Some(within) = crate::testing::LAST_PIECES.get(&self.config.data_dir) {
            return within;
        }
        LAST_PIECE_WITHIN
    }

    /// The backups' clock, Unix seconds.
    #[allow(clippy::unused_self, reason = "a test sets a node's own")]
    fn backup_clock(&self) -> u64 {
        #[cfg(feature = "testing")]
        if let Some(at) = crate::testing::backup_clock_of(&self.config.data_dir) {
            return at;
        }
        crate::types::now_secs()
    }

    /// Which log `g` is of the app's; `None` until root's state is here, and nothing is written then.
    fn history(&self, app: &str, g: &AppGroup) -> Option<History> {
        Some(History {
            app: app.to_owned(),
            group: g.id(),
            founding: self.founding_id()?,
        })
    }

    /// Lets go of the logs of groups this node no longer writes for, and holds the whole log of one
    /// it begins with. One its app moved out of waits for its last piece.
    fn hold_only(&self, apps: &[(History, Arc<AppGroup>)]) {
        let ours: BTreeSet<GroupId> = apps.iter().map(|(_, g)| g.id()).collect();
        let held: BTreeSet<GroupId> = self.pieces.held().keys().copied().collect();
        let waits = |id: GroupId| {
            let g = self.app_group(id).filter(|g| g.status().is_leader);
            (g.is_some_and(|g| !self.serves_app(&g)) || self.waits_for_seed(id))
                && self.pieces.state().mode == Some(Mode::Pieces)
        };
        for group in held.difference(&ours).filter(|g| !waits(**g)) {
            // Where it only lost the lead, it keeps the log until the next leader says from where on.
            let after = self.pieces.held().remove(group);
            match after.filter(|_| self.app_group(*group).is_some()) {
                Some(after) => {
                    let told = (after, self.backup_clock());
                    let _none = self.pieces.told().insert(*group, told);
                }
                None => self.engine.release_log(*group),
            }
        }
        for (_, g) in apps {
            // Also of one that led between two passes: once its word is old, the log would be let go.
            let told = self.pieces.told().remove(&g.id()).map(|(after, _)| after);
            if !held.contains(&g.id()) {
                // Never before the log's start: such a hold keeps nothing.
                self.hold_log_anew(g.id(), told.max(g.purged()).unwrap_or(0));
            }
        }
        let mut state = self.pieces.state();
        // After a pause or a start it may have written for the app before, or led it all along.
        let cause = if state.kept_all {
            GapCause::Began
        } else {
            GapCause::Other
        };
        state.gap_causes.retain(|group, _| ours.contains(group));
        for group in ours.difference(&held) {
            // One whose gap is in no pack yet is let go too, and keeps its cause.
            let _first = state.gap_causes.entry(*group).or_insert(cause);
        }
        state.kept_all = true;
    }

    /// How far the packs of each app this node writes for reach, by group: from there on another
    /// replica has to keep the log ([`Node::keep_log_unpacked_by`]).
    pub(super) fn packed(&self) -> BTreeMap<GroupId, Packed> {
        let Some(root) = &self.config.backup_dir else {
            return BTreeMap::new();
        };
        off_workers(|| self.note_uploaded(root, self.uploads().as_ref()));
        let now = self.founding_id();
        let held = self.pieces.held().clone();
        let state = self.pieces.state();
        let ours =
            |of: &History| held.contains_key(&of.group) && now.as_ref() == Some(&of.founding);
        let reach = state.safe_to().filter(|(of, _)| ours(of));
        let packed = reach.map(|(of, last)| {
            let founding = of.founding.clone();
            (of.group, Packed { last, founding })
        });
        packed.collect()
    }

    /// Drops from the packs that may not be uploaded those `uploads` has: all where no uploader is
    /// set.
    fn note_uploaded(&self, root: &Path, uploads: Option<&Uploads>) {
        let names: Vec<String> = (self.pieces.state().not_uploaded.keys().cloned()).collect();
        // The disk is asked without the lock, which status and metrics take too.
        let safe = names.into_iter().map(|name| {
            let path = format!("{PIECES}/{name}");
            (
                name,
                uploads.map_or(Safe::Yes, |u| Safe::of(root, &path, u)),
            )
        });
        let safe: Vec<_> = safe.filter(|(_, safe)| *safe != Safe::NotYet).collect();
        let mut state = self.pieces.state();
        for (name, safe) in safe {
            let Some(mut rows) = state.not_uploaded.remove(&name) else {
                continue;
            };
            if safe == Safe::Lost {
                rows.retain(|row| !state.is_copied(row));
                if !rows.is_empty() {
                    let _again = state.not_uploaded.insert(name, rows);
                }
            }
        }
    }

    /// Keeps the logs after what the packs of `leader` hold, for this node's own first packs if it
    /// leads next. Only from an entry this log has too: an untrue word keeps no more than a leader
    /// may keep, and lets go of no more than none would.
    pub(super) fn keep_log_unpacked_by(&self, leader: NodeId, packed: &BTreeMap<GroupId, Packed>) {
        if self.config.backup_dir.is_none() || packed.is_empty() {
            return;
        }
        let founding = self.founding_id();
        for (group, to) in packed {
            let led = |g: &Arc<AppGroup>| g.status().leader == Some(leader);
            let Some(g) = self.app_group(*group).filter(led) else {
                continue;
            };
            let same = founding.as_ref() == Some(&to.founding);
            if !same || self.id_at(&g, to.last.index) != Some(to.last) {
                continue;
            }
            self.engine.hold_log_anew(*group, to.last.index);
            let told = (to.last.index, self.backup_clock());
            let _before = self.pieces.told().insert(*group, told);
        }
    }

    /// Whether the operator wants the backups of `app` uncompressed. While root does not name the
    /// app, it may be of any organization that has it so: a size once uploaded stays known.
    fn backs_up_uncompressed(&self, app: &str) -> bool {
        self.sys(|s| {
            let set = |of: &OrgQuotas| of.uncompressed_backups == Some(true);
            let orgs = &s.fleet.org_quotas;
            match s.apps.records.get(app) {
                Some(app) => orgs.get(&app.org).is_some_and(set),
                None => orgs.values().any(set),
            }
        })
    }

    /// Has the engine keep as much log for the packs as the operator allows now.
    pub(super) fn allow_held_logs(&self) {
        let limits = self.backup_limits();
        (self.engine).allow_held_logs(limits.log_bytes_per_app, limits.log_bytes_per_node);
    }

    /// Keeps what there is of the log of `group`, which is about to start here: which of it is in no
    /// pack yet is not known again. Answers from after which entry on.
    pub(super) fn keep_log_over_start(&self, group: GroupId) -> eyre::Result<Option<u64>> {
        if self.config.backup_dir.is_none() {
            return Ok(None);
        }
        // No pass came before it after a start.
        self.allow_held_logs();
        off_workers(|| self.engine.hold_whole_log(group))
    }

    /// `group`, whose log is `kept` since its start, runs: from now on its leader is to say more.
    pub(super) fn await_word_of_packs(&self, group: GroupId, kept: Option<u64>) {
        if let Some(after) = kept {
            let now = self.backup_clock();
            let _told = self.pieces.told().entry(group).or_insert((after, now));
        }
    }

    /// Lets go of the logs whose leader has said nothing for [`TOLD_FOR`]. While there is none, this
    /// node may be the next. A clock that went back begins the time anew.
    pub(super) fn forget_silent_leaders(&self) {
        let now = self.backup_clock();
        self.pieces.told().retain(|group, (_, at)| {
            let g = self.app_group(*group);
            let unled = g.as_ref().is_some_and(|g| g.status().leader.is_none());
            if unled || *at > now {
                *at = now;
            }
            let keeps = g.is_some() && !is_old(*at, TOLD_FOR, now);
            if !keeps {
                self.engine.release_log(*group);
            }
            keeps
        });
    }

    /// Reads the marks from the directory, once since the start.
    fn know_marks(&self, place: &Place<'_>, apps: &[(History, Arc<AppGroup>)]) -> eyre::Result<()> {
        if !self.pieces.state().read {
            let (chains, not_uploaded) = off_workers(|| read_chains(place))?;
            let mut state = self.pieces.state();
            (state.chains, state.not_uploaded, state.read) = (chains, not_uploaded, true);
        }
        for (of, g) in apps {
            let mark = self.pieces.state().chains.get(of).and_then(|c| c.mark);
            // A mark the log does not reach back to keeps nothing: what there is stays held.
            if let Some(mark) = mark.filter(|m| g.purged() <= Some(m.index)) {
                self.hold_log(g.id(), mark.index);
            }
        }
        Ok(())
    }

    /// Notes which of the apps' full copies are gone from the directory.
    fn look_for_copies(&self, place: &Place<'_>, apps: &[(History, Arc<AppGroup>)]) {
        for (of, _) in apps {
            let app = &of.app;
            let known = |state: &State| state.chains.get(of).and_then(|c| c.copy.clone());
            let Some(copy) = known(&self.pieces.state()) else {
                continue;
            };
            if !copy.is_gone(&place.root.join(app)) {
                continue;
            }
            warn!(app = %app, copy = %copy.name, "a full copy is gone from the backup directory");
            let mut state = self.pieces.state();
            let chain = state.chains.get_mut(of);
            // Unless another was written meanwhile.
            if let Some(chain) = chain.filter(|c| c.copy.as_ref() == Some(&copy)) {
                chain.copy_gone(place.minute * 60);
            }
        }
    }

    /// The rows of the minute's pack: of `all` the apps, or of those with something to say.
    async fn ready(
        &self,
        apps: Vec<(History, Arc<AppGroup>)>,
        all: bool,
        failed: &mut Vec<(String, eyre::Report)>,
    ) -> Vec<Ready> {
        let chain = |of: &History| {
            let chains = &self.pieces.state().chains;
            chains.get(of).cloned().unwrap_or_default()
        };
        // Of an app that went idle too, until its last state is proven.
        let unproven = apps
            .iter()
            .filter(|(of, g)| chain(of).proven_at() < Some(g.applied()) && g.applied() > 0);
        let asks = unproven.map(|(of, _)| (of.group, chain(of).proven_at()));
        let asks: Vec<_> = asks.collect();
        let of: Vec<&History> = apps.iter().map(|(of, _)| of).collect();
        let Judged {
            found,
            mut proofs,
            differ,
        } = self.proven(&of, self.prove_groups(&asks)).await;
        let now = self.backup_clock();
        let mut doubts = BTreeMap::new();
        for of in of {
            // After the voters answered: a proof from before it does not name its decision.
            let mut doubt = self.doubt_of(&of.app, of.group);
            if let Some(chain) = self.pieces.state().chains.get_mut(of) {
                doubt = both(doubt, chain.doubt);
                chain.settle(found[&of.group], doubt, now);
            }
            let _group = doubts.insert(of.group, doubt);
        }
        let is_new = |chain: &Chain, proof: &Option<Proof>| {
            proof.as_ref().map(|p| p.at.index) > chain.proven_at()
        };
        let mut due = Vec::new();
        for (of, g) in apps {
            let chain = chain(&of);
            // One that was given before too: whichever pack is lost, a later one has it.
            let answer = proofs.remove(&of.group);
            let answered = answer.is_some();
            let doubt = doubts[&of.group];
            let open = doubt.is_some_and(|d| d.open);
            let proof = answer
                .filter(|p| Some(p.at.index) > chain.proven_at())
                .or_else(|| chain.proof.clone())
                .filter(|_| is_settled(found[&of.group]));
            let quiet = chain.told.is_some_and(|(_, complete)| complete)
                && chain.mark.is_some_and(|m| m.index >= g.applied());
            if all || !quiet || is_new(&chain, &proof) || doubt != chain.doubt {
                let differs = open || differ.contains(&of.group);
                let proving = proving_of(differs, answered, proof.as_ref(), g.applied());
                due.push((of, g, chain, (proof, proving, doubt)));
            }
        }
        let groups: Vec<_> = due.iter().map(|(_, g, ..)| g.id()).collect();
        // Asked before the logs are read: an entry read later is then no surprise. The time is taken
        // before that, for it may only be too early.
        let asked_at = self.backup_clock();
        let ends = self.ends_of(&groups).await;
        let mut ready = Vec::new();
        for (of, g, chain, proof) in due {
            let end = ends.get(&g.id()).copied().flatten();
            let end = (end, asked_at);
            let app = of.app.clone();
            let news = is_new(&chain, &proof.0) || proof.2 != chain.doubt;
            match off_workers(|| self.row_of(of, g, &chain, end, proof)) {
                Ok(r)
                    if all
                        || news
                        || r.new.is_some()
                        || r.base.is_some()
                        || chain.told != Some((r.committed, r.complete)) =>
                {
                    ready.push(r);
                }
                Ok(_nothing_new) => {}
                Err(e) => failed.push((app, e)),
            }
        }
        ready
    }

    /// What to say of an app whose log its leader says ends at `end`, asked at a time.
    fn row_of(
        &self,
        of: History,
        group: Arc<AppGroup>,
        chain: &Chain,
        (end, asked_at): (Option<LogId>, u64),
        (proof, proving, doubt): (Option<Proof>, Proving, Option<Doubt>),
    ) -> eyre::Result<Ready> {
        // Before the state that is written: a file dropped meanwhile is one of its files.
        let listed = segments_of(&group)?;
        let digests = group
            .digests()
            .ok_or_else(|| eyre::eyre!("an app without a digest"))?;
        let applied = digests.applied.index;
        let (new, base, gap) = if chain.mark.is_some_and(|m| m.index >= applied) {
            (None, None, None)
        } else {
            match self.next_of(&of, &group, chain, digests, &listed)? {
                Next::New(new) => {
                    let gap = new.gap_cause;
                    (Some(*new), None, gap)
                }
                Next::Base(base, gap) => (None, Some(base), Some(gap)),
            }
        };
        let last = (new.as_ref().map(|n| n.last)).or(base).or(chain.mark);
        let last = last.ok_or_else(|| eyre::eyre!("an app without an entry"))?;
        let applied_at = match &new {
            Some(new) => Applied {
                at: new.end.at,
                guessed: new.end.guessed,
            },
            None => self.applied_at(&group, last, chain),
        };
        // Only a majority's word: a leader cut off from it may hold entries that never count.
        let complete = end.is_some_and(|end| end <= last);
        Ok(Ready {
            proof,
            proving,
            doubt,
            group,
            of,
            committed: end.map_or(last, |end| end.max(last)),
            complete,
            applied_at,
            confirmed_at: complete.then_some(asked_at),
            new,
            base,
            gap,
        })
    }

    /// When this node applied `last`, an entry of `g` it has.
    fn applied_at(&self, g: &AppGroup, last: LogId, chain: &Chain) -> Applied {
        chain.when_applied(last).unwrap_or_else(|| {
            let newest = g.since_applied();
            // The clock after the span and the entry: what passes between them makes it later, and
            // a reader takes a guess that is too early for the truth.
            Applied::of(last, newest, self.backup_clock())
        })
    }

    fn next_of(
        &self,
        of: &History,
        g: &AppGroup,
        chain: &Chain,
        digests: Digests,
        listed: &[SegmentHash],
    ) -> eyre::Result<Next> {
        let applied = digests.applied.index;
        let mut before = chain.mark;
        let (mut gap, mut gap_cause) = (None, None);
        let read = |from: Option<LogId>| {
            let from = from.map(|b| b.index);
            self.engine.applied_entries(g.id(), from, 1)
        };
        let some = |read: &LogRead| matches!(read, LogRead::Entries { entries, .. } if !entries.is_empty());
        let first = read(before)?;
        // No gap: the app fails this pass, and the next ones until this state has caught up.
        eyre::ensure!(
            !matches!(first, LogRead::Behind),
            "the state here is older than the last pack"
        );
        self.note_limit(g.id());
        let cause = self.pieces.state().gap_causes.get(&g.id()).copied();
        // That cut may still be to happen: what reads now may be gone before it was read.
        let limit = cause == Some(GapCause::Limit);
        if limit || !some(&first) {
            let cause = cause.unwrap_or(GapCause::Other);
            let _before = self.pieces.state().gap_causes.insert(g.id(), cause);
            gap_cause = Some(cause);
            warn!(app = %of.app, reason = cause.code(), "the log does not reach back to the last pack");
            // At a limit the next cut takes what is left.
            before = g.metrics().purged.filter(|_| !limit);
            if let Some(before) = before {
                self.hold_log_anew(g.id(), before.index);
            }
            gap = before;
            if before.is_none() || !some(&read(before)?) {
                let at = g.metrics().last_applied;
                let at = at.ok_or_else(|| eyre::eyre!("an app without an entry"))?;
                self.hold_log_anew(g.id(), at.index);
                return Ok(Next::Base(at, cause));
            }
        } else {
            let _none = self.pieces.state().gap_causes.remove(&g.id());
        }
        let after = before.map(|b| b.index);
        let last = self.id_at(g, applied);
        let last = last.ok_or_else(|| eyre::eyre!("the last applied entry is not in the log"))?;
        let read = segments_of(g)?;
        let parts: BTreeSet<SegmentHash> = read.iter().chain(listed).copied().collect();
        let segments: Arc<[SegmentHash]> = parts.iter().copied().collect();
        if let Some(dir) = &self.config.backup_dir {
            let last = self.backups_checked();
            let last = last.as_ref().and_then(|l| l.groups.get(&of.app));
            self.hold_for_backup(dir, &of.app, segments.to_vec(), last)?;
        }
        // Not known since the start, or of a mark this piece does not go on from: it lists them all.
        let known = chain.parts.clone().filter(|_| before == chain.mark);
        let whole_parts = known.is_none();
        let known = known.unwrap_or_default();
        let hashes = |of: BTreeSet<&SegmentHash>| of.into_iter().map(|h| h.to_bytes()).collect();
        let state_bytes = self.engine.state_bytes(g.id())?.unwrap_or_default();
        let applied_at = self.applied_at(g, last, chain);
        Ok(Next::New(Box::new(New {
            gap,
            gap_cause,
            work: Cell::new(0),
            segments,
            before,
            last,
            added: hashes(parts.difference(&known).collect()),
            whole_parts,
            removed: hashes(known.difference(&parts).collect()),
            parts,
            end: End {
                digest_before: chain.digest.filter(|_| before == chain.mark),
                digest: digests.applied.digest,
                digest_version: digests.version,
                state_bytes,
                state_rows: chain.rows_in(state_bytes),
                at: applied_at.at,
                guessed: applied_at.guessed,
            },
            digests: (digests.recorded.into_iter())
                .filter(|d| Some(d.index) > after && d.index <= applied)
                .collect(),
        })))
    }

    /// Writes `ready` into as many packs as it takes, and moves the marks of each once it was read
    /// back. Answers whether it wrote any.
    fn write_packs(
        &self,
        place: &Place<'_>,
        mut ready: Vec<Ready>,
        failed: &mut Vec<(String, eyre::Report)>,
    ) -> eyre::Result<bool> {
        let mut wrote = false;
        while !ready.is_empty() {
            let mut order: Vec<_> = (ready.drain(..))
                .map(|r| (calimero_identity::random::<16>(), r))
                .collect();
            order.sort_by_key(|(at, _)| *at);
            ready.extend(order.into_iter().map(|(_, r)| r));
            match self.write_pack(place, &ready) {
                Ok((name, bytes)) => {
                    for (r, bytes) in ready.drain(..bytes.len()).zip(bytes) {
                        let mut state = self.pieces.state();
                        let group = r.group.id();
                        let _cause = state.gap_causes.remove(&group);
                        if let Some(cause) = r.gap {
                            state.gaps[cause as usize] += 1;
                        }
                        if let Some(new) = &r.new {
                            let of = state.not_uploaded.entry(name.clone()).or_default();
                            of.push(Reach {
                                group,
                                before: new.before,
                                last: new.last,
                            });
                        }
                        let chain = state.chains.entry(r.of.clone()).or_default();
                        chain.wrote(r, place.minute * 60, bytes);
                        let mark = chain.mark;
                        drop(state);
                        self.hold_log(group, mark.map_or(0, |m| m.index));
                    }
                    wrote = true;
                }
                Err(Void::App(n, e)) => failed.push((ready.swap_remove(n).of.app, e)),
                Err(Void::Pack(e)) => return Err(e),
            }
        }
        Ok(wrote)
    }

    /// Writes one pack and reads it back. It holds the first of `ready`: its name and the bytes of
    /// each are the answer.
    fn write_pack(&self, place: &Place<'_>, ready: &[Ready]) -> Result<(String, Vec<u64>), Void> {
        let name = pack::new_name(place.minute, place.node)?;
        let tmp = place.dir.join(format!(".{name}.tmp"));
        std::fs::create_dir_all(&place.dir)?;
        let done = self.fill(place, &name, &tmp, ready).and_then(|()| {
            publish(&place.dir, &tmp, &name)?;
            Ok(read_back(place, &name)?)
        });
        if done
            .as_ref()
            .is_err_and(|e| !matches!(e, Void::Pack(e) if e.is::<Crashed>()))
        {
            // Under its own name only once it is no longer under this one.
            if std::fs::remove_file(&tmp).is_err() {
                let _gone = std::fs::remove_file(place.dir.join(&name));
            }
        }
        done.map(|bytes| (name, bytes))
    }

    fn fill(&self, place: &Place<'_>, name: &str, tmp: &Path, ready: &[Ready]) -> Result<(), Void> {
        let failed = Rc::new(Cell::new(false));
        #[expect(
            clippy::disallowed_methods,
            reason = "written through SteadyFile below"
        )]
        let file = std::fs::File::create_new(tmp)?;
        let out = Out {
            file: BufWriter::new(SteadyFile::after(file, 0)),
            failed: Rc::clone(&failed),
        };
        let (minute, node) = (place.minute, place.node);
        let mut pack = PackWriter::new(out, place.key, name, minute, node, crate::RELEASE_VERSION)?;
        for (row, r) in ready.iter().enumerate() {
            if pack.full() {
                break;
            }
            // From nothing: a pack before it may have been void.
            if let Some(new) = &r.new {
                new.work.set(0);
            }
            let piece = r.new.as_ref().map(|new| PieceOf {
                before: new.before,
                last: new.last,
                entries: Box::new(Entries {
                    read: Box::new(|after| {
                        #[cfg(feature = "testing")]
                        crate::testing::read_piece(&self.config.data_dir, &r.of.app)?;
                        self.engine.applied_entries(r.group.id(), after, READ_BYTES)
                    }),
                    after: new.before.map(|b| b.index),
                    last: new.last.index,
                    at_hand: Vec::new().into_iter(),
                    until: place.until,
                    work: &new.work,
                }),
                added: &new.added,
                removed: &new.removed,
                whole_parts: new.whole_parts,
                digests: &new.digests,
                end: new.end.clone(),
            });
            let named = RowOf {
                of: r.of.clone(),
                committed: Some(r.committed),
                complete: r.complete,
                at: Some(r.applied_at.at),
                guessed: r.applied_at.guessed,
                confirmed_at: r.confirmed_at,
                proof: r.proof.clone(),
                proving: r.proving,
                doubt: r.doubt,
                piece,
            };
            match pack.app_with(named, self.backs_up_uncompressed(&r.of.app)) {
                Err(e) if failed.get() => return Err(Void::Pack(e)),
                Err(e) => return Err(Void::App(row, e)),
                Ok(()) => {}
            }
        }
        let mut out = pack.finish()?;
        out.flush()?;
        step(&place.dir, Step::Written)?;
        out.file.get_ref().sync_all()?;
        Ok(step(&place.dir, Step::FileSynced)?)
    }

    /// Counts a minute's packs that `wrote`, or failed.
    fn count_pack(
        &self,
        wrote: eyre::Result<bool>,
        all_named: Option<u64>,
        failed: &mut Vec<(String, eyre::Report)>,
    ) {
        let mut state = self.pieces.state();
        match wrote {
            Ok(_) => {
                state.failed_in_a_row = 0;
                state.all_named = all_named.unwrap_or(state.all_named);
            }
            Err(e) => {
                state.failed_in_a_row += 1;
                let in_a_row = state.failed_in_a_row;
                let error_kind = crate::log_safe::kind(e.as_ref());
                if in_a_row >= FAILED_IN_A_ROW {
                    error!(in_a_row, %error_kind, "no pack of the apps' entries could be written");
                } else {
                    warn!(in_a_row, %error_kind, "a pack was not written: its entries go into the next");
                }
                failed.push((PIECES.to_owned(), e));
            }
        }
    }

    /// Puts the proof of each of its full copies that waits for one beside it.
    async fn prove_copies(&self, dir: &Path) -> Vec<(String, eyre::Report)> {
        let waiting: Vec<(History, Copied)> = {
            let state = self.pieces.state();
            let copies = state
                .chains
                .iter()
                .filter_map(|(of, c)| Some((of, c.copy.as_ref()?)));
            let waiting =
                copies.filter(|(_, c)| c.proof.is_none() && c.digest_version == DIGEST_VERSION);
            let waiting = waiting.map(|(of, c)| (of.clone(), c.clone()));
            waiting.collect()
        };
        let asks = (waiting.iter()).map(|(of, c)| (of.group, c.last.index));
        let asks: Vec<_> = asks.collect();
        let of: Vec<_> = waiting.iter().map(|(of, _)| of).collect();
        let mut proofs = self.proven(&of, self.prove_copies_at(&asks)).await.proofs;
        let mut failed = Vec::new();
        for (of, copied) in waiting {
            let Some(proof) = proofs.remove(&of.group) else {
                continue;
            };
            if let Err(e) = self.keep_proof(dir, &of, &copied, &proof) {
                failed.push((of.app, e));
            }
        }
        failed
    }

    /// Puts `proof` beside a full copy, if it is one of it.
    fn keep_proof(
        &self,
        dir: &Path,
        of: &History,
        copied: &Copied,
        proof: &Proof,
    ) -> eyre::Result<()> {
        let holds = copied.as_kept || proof.at.index == copied.last.index;
        if !holds {
            return Ok(());
        }
        off_workers(|| put_proof(dir, &self.cluster_key, of, copied, proof))?;
        let mut state = self.pieces.state();
        let copy = state.chains.get_mut(of).and_then(|c| c.copy.as_mut());
        if let Some(copy) = copy.filter(|c| c.name == copied.name) {
            copy.proof = Some(proof.clone());
        }
        Ok(())
    }

    /// What `ask` proves of the logs `of`, and what is recorded of a difference between the replicas
    /// of each. That is read again after the voters answered: where it changed they may have answered
    /// before it did, so it is not known until the next time, and proves nothing.
    async fn proven(
        &self,
        of: &[&History],
        ask: impl Future<Output = BTreeMap<GroupId, Outcome>>,
    ) -> Judged {
        let before = self.recorded(of).await;
        #[cfg(feature = "testing")]
        crate::testing::wait_to_prove(&self.config.data_dir).await;
        let outcomes = ask.await;
        let mut differ = BTreeSet::new();
        for (group, outcome) in &outcomes {
            if let Outcome::Differ { index, digests } = outcome {
                self.note_difference(*group, *index, digests);
                let _new = differ.insert(*group);
            }
        }
        // Not known before, it is not known now: root is not waited for twice.
        let mut found = if before.values().all(|f| *f == Found::NotKnown) {
            before.clone()
        } else {
            self.recorded(of).await
        };
        for (group, now) in &mut found {
            if before[group] != *now {
                *now = Found::NotKnown;
            }
        }
        let proofs = outcomes.into_iter().filter_map(|(group, o)| {
            let decided_at = match found[&group] {
                Found::Never => None,
                Found::Closed { decided_at_ms } => Some(decided_at_ms),
                Found::Open | Found::NotKnown => return None,
            };
            match o {
                Outcome::Proven(mut proof) => {
                    proof.decided_at = decided_at;
                    Some((group, proof))
                }
                _ => None,
            }
        });
        let proofs = proofs.collect();
        Judged {
            found,
            proofs,
            differ,
        }
    }

    /// What is recorded of a difference between the replicas of each of `of`, by one round of root's.
    async fn recorded(&self, of: &[&History]) -> BTreeMap<GroupId, Found> {
        let (mut found, mut root) = (BTreeMap::new(), None);
        let mut answers = true;
        for of in of {
            let mut state = Found::NotKnown;
            // Each of many apps would wait for a leader of root that does not answer.
            if answers {
                let known = self.recorded_difference(&of.app, of.group, root).await;
                answers = known.root_index.is_some() || known.found == Found::Open;
                (state, root) = (known.found, known.root_index.or(root));
                // One of a group before it counts here too: its state came from there.
                state = match self.doubt_of(&of.app, of.group) {
                    Some(d) if d.open && is_settled(state) => Found::Open,
                    Some(d) if is_settled(state) => (d.decided_at)
                        .map_or(state, |decided_at_ms| Found::Closed { decided_at_ms }),
                    _ => state,
                };
            }
            let _group = found.insert(of.group, state);
        }
        found
    }

    /// Told when a full copy may be due ([`Self::write_due_copies`]).
    pub(crate) fn copies_due(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.pieces.copies_due)
    }

    /// Writes the full copies that are due, one after the other. Answers the apps it failed for,
    /// which are due again after the next pass. While the uploader does not work only an app without a
    /// copy its pieces go on from gets one: a longer replay costs less than a full disk.
    pub async fn write_due_copies(&self) -> Vec<(String, eyre::Report)> {
        let mut failed = Vec::new();
        let Some(dir) = self.config.backup_dir.as_ref() else {
            return failed;
        };
        let _one = self.pieces.copying.lock().await;
        let mut due: Vec<_> = (self.backup_groups(false).into_iter())
            .filter_map(|item| {
                let Listed::App(app, g) = &item else {
                    return None;
                };
                Some((self.history(app, g)?, item))
            })
            .collect();
        // First those of which no minute can be built until then.
        due.sort_by_key(|(of, _)| {
            let state = self.pieces.state();
            !state.chains.get(of).is_some_and(Chain::lacks_copy)
        });
        for (of, item) in due {
            let Listed::App(app, g) = &item else { continue };
            let uploads = self.pieces.state().uploads;
            let due = |c: &Chain| {
                let state = self.engine.state_bytes(g.id()).ok().flatten();
                (uploads || c.lacks_copy())
                    && c.copy_due(state.unwrap_or_default(), self.backup_clock())
            };
            if !self.pieces.state().chains.get(&of).is_some_and(due)
                || !self.backs_apps_up_in_pieces()
                || !self.still_ours(&item, false)()
            {
                continue;
            }
            if let Err(e) = self.write_copy(dir, &of, g).await {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(app = %app, %error_kind, "a full copy was not written");
                failed.push((app.clone(), e));
            }
        }
        failed
    }

    /// Writes a full copy of what this node has applied of `g`.
    async fn write_copy(&self, dir: &Path, of: &History, g: &AppGroup) -> eyre::Result<()> {
        let (wrote, proof) = match self.copy_of(dir, of, g).await {
            Ok((copy, proof)) => (Ok(copy), proof),
            Err(e) => (Err(e), None),
        };
        if let Some(chain) = self.pieces.state().chains.get_mut(of) {
            match &wrote {
                Ok(copy) => chain.copied(copy.clone(), self.backup_clock()),
                Err(e) => {
                    chain.copy_fault = Some(if e.is::<NoRoom>() {
                        reason::LOW_DISK
                    } else {
                        reason::FAILED
                    });
                }
            }
        }
        if let Ok(copy) = &wrote {
            if let Some(proof) = &proof {
                if let Err(e) = self.keep_proof(dir, of, copy, proof) {
                    let error_kind = crate::log_safe::kind(e.as_ref());
                    warn!(app = %of.app, %error_kind, "a full copy's proof was not written");
                }
            }
            // Now, while the replicas still know the digests they had then.
            for (app, e) in self.prove_copies(dir).await {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(app = %app, %error_kind, "a full copy's proof was not written");
            }
        }
        wrote.map(drop)
    }

    async fn copy_of(
        &self,
        dir: &Path,
        of: &History,
        g: &AppGroup,
    ) -> eyre::Result<(Copied, Option<Proof>)> {
        off_workers(|| self.room_for_copy(dir, g.id()))?;
        let wait = super::seal_wait(self.engine.state_bytes(g.id())?);
        let quiet = self.quiet_after();
        let (last, id, file) = g.sealed_snapshot_at_digest(wait, quiet).await?;
        let last = last.ok_or_else(|| eyre::eyre!("nothing is applied of the app's group"))?;
        #[cfg(feature = "testing")]
        crate::testing::copy_sealed(&dir.join(&of.app)).await;
        let asked_at = self.backup_clock();
        let ends = self.ends_of(&[g.id()]).await;
        let end = ends.get(&g.id()).copied().flatten();
        // Before the copy is written: the replicas know a digest for a few minutes only.
        let asks = [(g.id(), last.index)];
        let mut proofs = (self.proven(&[of], self.prove_copies_at(&asks)).await).proofs;
        let proof = proofs.remove(&g.id()).filter(|p| p.at.index == last.index);
        let chain = self.pieces.state().chains.get(of).cloned();
        let applied_at = self.applied_at(g, last, &chain.unwrap_or_default());
        let confirmed_at = end.filter(|end| *end <= last).map(|_| asked_at);
        let copied: eyre::Result<_> = off_workers(|| {
            let key = &self.cluster_key;
            let (name, _new, as_kept) =
                self.copy_sealed(dir, of, (&id, &file), last, &applied_at, confirmed_at)?;
            let own = crate::RELEASE_VERSION;
            let wrote = Copy::look(dir, key, &of.app, &name, own)?;
            let wrote = wrote.ok_or_else(|| eyre::eyre!("a full copy is another file"))?;
            Ok(Copied {
                as_kept,
                ..Copied::of(dir, key, name, wrote)?
            })
        });
        Ok((copied?, proof))
    }

    /// Writes the state of `of` at `last` into `dir` as a full copy, from its sealed file: its name,
    /// whether it is a new file, and whether its digest is the one kept of that entry.
    pub(super) fn copy_sealed(
        &self,
        dir: &Path,
        of: &History,
        (id, file): (&str, &Path),
        last: LogId,
        applied_at: &Applied,
        confirmed_at: Option<u64>,
    ) -> eyre::Result<(String, bool, bool)> {
        let key = &self.cluster_key;
        // Twice through one sealed file: a copy is named by the digest of its rows.
        let rows = |each: &mut EachRow<'_>| {
            calimero_log::read_snapshot_file(key, of.group, id, file, each)
        };
        let mut digest = StateDigest::default();
        rows(&mut |k, v| {
            digest = digest.plus(StateDigest::of_row(k, v));
            Ok(())
        })?;
        let kept = self.engine.kept_digest(of.group, id)?;
        eyre::ensure!(
            kept.is_none_or(|k| k == digest),
            "the rows of the state are not those its digest was kept of"
        );
        let manifest = CopyManifest {
            format: COPY_FORMAT,
            merod: crate::RELEASE_VERSION.to_owned(),
            release: self.own_release(),
            node: self.config.node_id,
            of: of.clone(),
            last,
            digest,
            digest_version: DIGEST_VERSION,
            state_bytes: 0,
            state_rows: 0,
            at: applied_at.at,
            guessed: applied_at.guessed,
            confirmed_at,
            file_bytes: 0,
            sha256: String::new(),
            needed_to_read: Vec::new(),
        };
        let whole = of.app != crate::backup::SYSTEM && self.backs_up_uncompressed(&of.app);
        let write = |out: &mut CopyWriter<_>| {
            if whole {
                out.uncompressed();
            }
            rows(&mut |k, v| out.row(k, v))
        };
        let (name, new) = copy::write_new(dir, key, manifest, write)?;
        Ok((name, new, kept.is_some()))
    }

    /// Forgets what this node knows of its packs, as a start does.
    #[cfg(feature = "testing")]
    pub fn forget_pieces(&self) {
        *self.pieces.state() = State::default();
        let held = std::mem::take(&mut *self.pieces.held());
        held.keys().for_each(|g| self.engine.release_log(*g));
    }
}

#[cfg(test)]
mod tests;
