//! The writer of packs: once a minute, the log entries of every app this node backs up go into one
//! file for all of them ([`crate::backup::pack`]), which a build replays to a minute
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#pieces)).
//!
//! An app's mark is the last of its entries that this node's packs hold. It moves only once the pack
//! was read back under its name, and is read from the directory after a start.
//!
//! Beside the packs each app gets a full copy ([`crate::backup::copy`]) that a build starts from,
//! written as a task of its own whenever `Chain::copy_due` says so.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use calimero_log::digest::DIGEST_EVERY;
use calimero_log::state_copy::COPY_FORMAT;
use calimero_log::store::LogStore;
use calimero_log::types::{Entry, LogId};
use calimero_log::{DigestAt, Digests, Group, GroupId, NodeId, StateDigest, DIGEST_VERSION};
use futures_util::FutureExt as _;
use openraft::storage::RaftLogReader as _;
use tracing::{error, warn};

use super::backup_files::disk_is_low;
use super::digests::{DigestsAnswer, DigestsAsk, DIGEST_GROUPS_PER_ASK};
use super::uploaded;
use super::{off_workers, Listed, Node};
use crate::app::AppMachine;
use crate::backup::build::PIECES;
use crate::backup::copy::{self, Copy, CopyManifest};
use crate::backup::pack::{End, History, Pack, PackWriter, PartHash, PieceOf, Proof, RowOf};
use crate::backup::{reason, CheckedGroup, GroupBackup, PiecesBackup};
use crate::component::{decode_entry, ComponentCmd};
use crate::system::cluster_version::Feature;

/// How often every app has a row in a pack, in minutes: until its next row nothing says that a
/// quiet app's minutes were quiet.
pub const ALL_APPS_EVERY: u64 = 10;
/// How much of a log is read at once.
const READ_BYTES: usize = 4 << 20;
/// How many packs in a row may fail before that is an error.
const FAILED_IN_A_ROW: u32 = 3;
/// How long a leader may take to say where its log ends.
const ENDS_WITHIN: Duration = Duration::from_secs(5);
/// What a row of a state takes where nothing has counted them.
const ROW_BYTES: u64 = 100;
/// A full copy is due this long after the first piece since the last one, in seconds.
const COPY_EVERY: u64 = 24 * 60 * 60;
/// How long a node that began to write for an app waits before its first full copy, in seconds: it
/// may not keep the app.
const COPY_AFTER_WRITING_FOR: u64 = 10 * 60;
/// A copy is due once the pieces since the last are larger than the state, and than ten times it
/// up to the second of these, and than the first.
const COPY_FROM_BYTES: u64 = 256 << 20;
const COPY_AT_MOST_BYTES: u64 = 10 << 30;
/// How much work of a replay makes one due: with pieces as large as the state, and with any.
const COPY_WORK: u64 = 10_000_000 * ENTRY_WORK;
const COPY_WORK_ANYWAY: u64 = 40_000_000 * ENTRY_WORK;
/// What an entry counts, where a row it writes counts one.
const ENTRY_WORK: u64 = 4;
const HOUR: u64 = 60 * 60;
/// How long an app's newest states may stay unproven before its backup is not good, in seconds.
const PROVEN_WITHIN: u64 = 10 * 60;
/// How long a group that goes waits for its last piece.
pub(super) const LAST_PIECE_WITHIN: Duration = Duration::from_secs(30);

type AppGroup = Group<AppMachine>;

/// What this node knows of the packs it wrote.
#[derive(Default)]
pub(crate) struct Pieces {
    state: Mutex<State>,
    logs: Mutex<Logs>,
    /// Told after each pass: a full copy may be due.
    copies_due: Arc<tokio::sync::Notify>,
    /// Held while the node writes full copies.
    copying: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    /// Whether the marks were read from the directory since the start.
    read: bool,
    chains: BTreeMap<History, Chain>,
    /// The minute of the last pack with a row of every app.
    all_named: u64,
    failed_in_a_row: u32,
    mode: Mode,
    /// The apps the last pass failed for.
    failed: BTreeSet<String>,
}

/// What the backups of this node's apps are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    /// Whole states.
    #[default]
    States,
    Pieces,
    /// Pieces, and none is written: nothing takes them away, and the disk is nearly full.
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
    /// The parts of files the app listed at the mark; `None`: not known since the start.
    parts: Option<BTreeSet<String>>,
    /// This node's newest full copy.
    copy: Option<Copied>,
    /// The pieces since, by the hour.
    since: Vec<Since>,
    /// Whether the pieces since are not all there, and whether the group is new: either way a full
    /// copy is due whatever the pieces are.
    gap: bool,
    new_group: bool,
    /// When the newest piece was written, Unix seconds.
    at: Option<u64>,
    /// Since when there is a state after the newest proven one, Unix seconds.
    unproven_since: Option<u64>,
    /// The segments of the files the state lists.
    segments: Option<Arc<Vec<String>>>,
    /// The newest state of it that is proven.
    proof: Option<Proof>,
}

/// What is done with each row of a state, its key and its value.
type EachRow<'a> = dyn FnMut(&[u8], &[u8]) -> eyre::Result<()> + 'a;

/// What a full copy says of itself.
#[derive(Clone, Debug, PartialEq)]
struct Copied {
    name: String,
    /// Whether its proof lies beside it.
    proven: bool,
    last: LogId,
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

/// What reading a log's applied entries gives.
enum LogRead {
    /// Those after the one asked for, as many as fit; none when it is the last.
    Entries(Vec<Entry>),
    /// The log no longer reaches back to it.
    Cut,
}

/// What a group's replicas say of its state.
#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    /// A majority of the voters had one state there.
    Proven(Proof),
    NotYet,
    /// They had another state than this node.
    Differ {
        index: u64,
    },
}

/// The logs of the stand-ins below, up to where each is to be kept, and the groups whose replicas
/// had another state than this node.
#[derive(Default)]
struct Logs {
    differ: BTreeSet<GroupId>,
    open: BTreeMap<GroupId, LogStore>,
    held: BTreeMap<GroupId, u64>,
}

/// An app's row, ready to be written.
struct Ready {
    group: Arc<AppGroup>,
    of: History,
    committed: LogId,
    complete: bool,
    proof: Option<Proof>,
    new: Option<New>,
}

/// The entries after an app's mark.
struct New {
    /// Whether the log goes on from the mark no more.
    gap: bool,
    /// Whether the log is one that this node led from its start.
    new_group: bool,
    segments: Arc<Vec<String>>,
    /// The work its entries are, once they were read.
    work: Cell<u64>,
    before: Option<LogId>,
    last: LogId,
    digests: Vec<DigestAt>,
    added: Vec<PartHash>,
    removed: Vec<PartHash>,
    parts: BTreeSet<String>,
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
    file: BufWriter<std::fs::File>,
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

/// The minute and the node a pack's name says; `None`: the name of no pack.
fn parse_pack_name(name: &str) -> Option<(u64, NodeId)> {
    let mut parts = name.strip_suffix(".pack")?.split('.');
    let named = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    let _random = parts.next()?;
    parts.next().is_none().then_some(named)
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
    let looked = names.iter().rev().filter_map(|name| {
        let looked = Copy::look(place.root, place.key, &of.app, name, crate::RELEASE_VERSION);
        looked.ok().flatten().map(|m| (name, m))
    });
    let mut own = looked.filter(|(_, m)| m.of == *of && m.node == place.node);
    let (name, manifest) = own.next()?;
    let mut copied = Copied::of(name.clone(), &manifest);
    let copy = Copy {
        path: place.root.join(&of.app).join(name),
        name: name.clone(),
        manifest,
    };
    copied.proven = matches!(copy.proof(place.key), Ok(Some(_)));
    Some(copied)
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
    let openraft::EntryPayload::Normal(command) = &entry.payload else {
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

fn open(place: &Place<'_>, name: &str) -> eyre::Result<Pack<BufReader<std::fs::File>>> {
    let file = BufReader::new(std::fs::File::open(place.dir.join(name))?);
    Pack::open(file, place.key, name, crate::RELEASE_VERSION)
}

/// What the packs `place`'s node wrote say of each app's mark. What it left unfinished is removed.
fn read_chains(place: &Place<'_>) -> eyre::Result<BTreeMap<History, Chain>> {
    let mut chains = BTreeMap::<History, Chain>::new();
    let files = match std::fs::read_dir(&place.dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(chains),
        files => files?,
    };
    let mut own = Vec::new();
    for file in files {
        let name = file?.file_name().to_string_lossy().into_owned();
        let whole = name.strip_prefix('.').and_then(|n| n.strip_suffix(".tmp"));
        let is_own = |n: &str| parse_pack_name(n).filter(|(_, node)| *node == place.node);
        if whole.is_some_and(|n| is_own(n).is_some()) {
            std::fs::remove_file(place.dir.join(&name))?;
        } else if let Some((minute, _)) = is_own(&name) {
            own.push((minute, name));
        }
    }
    own.sort();
    let newest = own.last().map(|(minute, _)| *minute);
    for (minute, name) in own {
        // Only a pack of the last minute may be one that was not read back yet.
        let read = (Some(minute) == newest).then(|| read_back(place, &name).map(drop));
        let pack = read.unwrap_or(Ok(())).and_then(|()| open(place, &name));
        let pack = match pack {
            Ok(pack) => pack,
            Err(e) => {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(pack = %name, %error_kind, "a pack of this node does not read: its entries are written again");
                continue;
            }
        };
        for n in 0..pack.apps() {
            let Ok(row) = pack.row(n) else { continue };
            let chain = chains.entry(row.of.clone()).or_insert_with(|| Chain {
                copy: own_copy(place, &row.of),
                ..Chain::default()
            });
            chain.add(row, minute * 60, pack.piece_bytes(n));
        }
    }
    Ok(chains)
}

impl Copied {
    const fn of(name: String, m: &CopyManifest) -> Self {
        Self {
            name,
            proven: false,
            last: m.last,
            at: m.at,
            digest_version: m.digest_version,
            bytes: m.state_bytes,
            rows: m.state_rows,
        }
    }
}

impl Chain {
    /// Takes in what a later pack, written `at`, says. A row without a piece whose log is not
    /// complete names an entry no pack may hold.
    fn add(&mut self, row: &crate::backup::pack::Row, at: u64, bytes: u64) {
        if let Some(committed) = row.committed {
            self.told = Some((committed, row.complete));
        }
        let proven = self.proven_at();
        if row.proof.is_some() {
            self.proof.clone_from(&row.proof);
        }
        if let Some(piece) = row.pieces.last().filter(|p| Some(p.last) > self.mark) {
            let copied = self.copy.as_ref().map(|c| c.last);
            if Some(piece.last) > copied {
                // What its entries wrote is not in the table: a row each.
                let entries = row.pieces.iter().map(|p| p.entries).sum::<u64>();
                self.count(at, piece.last, bytes, entries * (ENTRY_WORK + 1));
                let goes_on = row.pieces.first().is_some_and(|p| p.before == self.mark);
                self.gap |= self.mark.is_some() && !goes_on;
            }
            self.mark = Some(piece.last);
            self.digest = Some(piece.end.digest);
            self.at = Some(at);
        }
        if row.complete && row.committed > self.mark {
            (self.mark, self.digest) = (row.committed, None);
        }
        self.judge_proof(proven, at);
    }

    /// `ready` is in a pack that was read back, with a piece of so many `bytes`.
    fn wrote(&mut self, ready: Ready, at: u64, bytes: u64) {
        let proven = self.proven_at();
        self.told = Some((ready.committed, ready.complete));
        if ready.proof.is_some() {
            self.proof = ready.proof;
        }
        if let Some(new) = ready.new {
            self.count(at, new.last, bytes, new.work.get());
            self.gap |= new.gap;
            self.new_group |= new.new_group;
            self.mark = Some(new.last);
            self.digest = Some(new.end.digest);
            self.at = Some(at);
            self.parts = Some(new.parts);
            self.segments = Some(new.segments);
        }
        self.judge_proof(proven, at);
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

    /// A full copy was written: what it holds needs no other.
    fn copied(&mut self, copy: Copied) {
        self.since.retain(|s| s.last > copy.last.index);
        for hour in &mut self.since {
            hour.at = hour.at.max(copy.at);
        }
        self.copy = Some(copy);
    }

    /// Whether a full copy is due at `now`, for a state of `state` bytes. Never of an app that wrote
    /// nothing since the last.
    fn copy_due(&self, state: u64, now: u64) -> bool {
        let Some(first) = self.since.first() else {
            return false;
        };
        let other_digest = |c: &Copied| c.digest_version != DIGEST_VERSION;
        if self.gap || self.new_group || self.copy.as_ref().is_some_and(other_digest) {
            return true;
        }
        let bytes: u64 = self.since.iter().map(|s| s.bytes).sum();
        let work: u64 = self.since.iter().map(|s| s.work).sum();
        let large = state.saturating_mul(10).min(COPY_AT_MOST_BYTES);
        let after = match self.copy {
            Some(_) => COPY_EVERY,
            None => COPY_AFTER_WRITING_FOR,
        };
        now.saturating_sub(first.at) >= after
            || bytes > state.max(large).max(COPY_FROM_BYTES)
            || (work >= COPY_WORK && bytes >= state)
            || work >= COPY_WORK_ANYWAY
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
fn step(dir: &Path, step: Step) -> eyre::Result<()> {
    eyre::ensure!(!crate::testing::pieces_stop(dir, step), Crashed);
    Ok(())
}

#[cfg(not(feature = "testing"))]
#[allow(clippy::unnecessary_wraps, reason = "a test has it fail")]
const fn step(_dir: &Path, _step: Step) -> eyre::Result<()> {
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
                Ok(LogRead::Entries(entries)) => self.at_hand = entries.into_iter(),
                Ok(LogRead::Cut) => {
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

impl Pieces {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn logs(&self) -> MutexGuard<'_, Logs> {
        self.logs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the digests of `me` and of the others say of the state: see [`Node::prove_groups`].
fn judge(
    me: NodeId,
    own: &Digests,
    theirs: &BTreeMap<NodeId, &Digests>,
    voters: Vec<BTreeSet<NodeId>>,
    from: Option<u64>,
) -> Outcome {
    let known = |d: &Digests| -> BTreeMap<u64, StateDigest> {
        let all = d.recorded.iter().chain([&d.applied]);
        all.map(|d| (d.index, d.digest)).collect()
    };
    let same_version = theirs.iter().filter(|(_, d)| d.version == own.version);
    let theirs: Vec<_> = same_version.map(|(n, d)| (*n, known(d))).collect();
    let most = |of: &BTreeSet<NodeId>| {
        !voters.is_empty()
            && voters
                .iter()
                .all(|v| 2 * v.intersection(of).count() > v.len())
    };
    let within = |index: u64| from.is_none_or(|c| index >= c && index - c <= DIGEST_EVERY);
    let mut found = Outcome::NotYet;
    for (index, digest) in known(own).into_iter().filter(|(i, _)| within(*i)) {
        let mut by = BTreeMap::<[u8; 32], BTreeSet<NodeId>>::new();
        let _own = by.entry(digest.to_bytes()).or_default().insert(me);
        for (node, d) in theirs
            .iter()
            .filter_map(|(n, d)| Some((*n, d.get(&index)?)))
        {
            let _new = by.entry(d.to_bytes()).or_default().insert(node);
        }
        match by.into_iter().find(|(_, of)| most(of)) {
            Some((d, _)) if d != digest.to_bytes() => return Outcome::Differ { index },
            Some((_, agreed)) => {
                if from.is_some() && found != Outcome::NotYet {
                    continue;
                }
                found = Outcome::Proven(Proof {
                    at: DigestAt { index, digest },
                    digest_version: own.version,
                    agreed,
                    voters: voters.clone(),
                });
            }
            None => {}
        }
    }
    found
}

/// What others bring: each body here stands in for a call of theirs.
impl Node {
    /// The applied entries of `g` after index `after` (`None`: from its first), up to `max_bytes`
    /// and at least one.
    fn applied_entries(
        &self,
        g: &AppGroup,
        after: Option<u64>,
        max_bytes: usize,
    ) -> eyre::Result<LogRead> {
        let first = after.map_or(0, |a| a + 1);
        let applied = g.read_local(|_, index| index);
        if first > applied {
            return Ok(LogRead::Entries(Vec::new()));
        }
        let mut log = {
            let mut logs = self.pieces.logs();
            match logs.open.get(&g.id()) {
                Some(log) => log.clone(),
                None => {
                    let log = LogStore::open(g.state())?;
                    logs.open.entry(g.id()).or_insert(log).clone()
                }
            }
        };
        let end = if max_bytes < READ_BYTES {
            first
        } else {
            applied
        };
        let read = log.limited_get_log_entries(first, end + 1).now_or_never();
        let entries = read.ok_or_else(|| eyre::eyre!("a read of the log waits"))??;
        if entries.first().is_none_or(|e| e.log_id.index != first) {
            return Ok(LogRead::Cut);
        }
        Ok(LogRead::Entries(entries))
    }

    /// Keeps the log of `group` from the entry after index `after` on.
    fn hold_log(&self, group: GroupId, after: u64) {
        let _before = self.pieces.logs().held.insert(group, after);
    }

    fn release_log(&self, group: GroupId) {
        let mut logs = self.pieces.logs();
        let _held = logs.held.remove(&group);
        let _open = logs.open.remove(&group);
    }

    /// Where the log of each of `groups` ends, as its leader says: `None` when none does.
    async fn ends_of(&self, groups: &[Arc<AppGroup>]) -> BTreeMap<GroupId, Option<LogId>> {
        let ends = groups.iter().map(|g| async move {
            let read = g.read_strong(|_, index| index);
            let index = tokio::time::timeout(ENDS_WITHIN, read).await;
            let index = index.ok().and_then(Result::ok);
            (g.id(), index.and_then(|index| self.id_at(g, index)))
        });
        futures_util::future::join_all(ends)
            .await
            .into_iter()
            .collect()
    }

    /// Which state of each of `asks` a majority of its voters had: the newest, or the first from an
    /// index on that a full copy at it is proven by.
    async fn prove_groups(&self, asks: &[(GroupId, Option<u64>)]) -> BTreeMap<GroupId, Outcome> {
        let me = self.config.node_id;
        let mut groups = Vec::new();
        let mut peers = BTreeMap::<NodeId, Vec<GroupId>>::new();
        for (id, from) in asks {
            let Some(g) = self.app_group(*id) else {
                continue;
            };
            let Some(own) = g.digests() else { continue };
            let voters = g.voter_sets();
            for peer in voters.iter().flatten().filter(|n| **n != me) {
                let of = peers.entry(*peer).or_default();
                if !of.contains(id) {
                    of.push(*id);
                }
            }
            groups.push((*id, *from, own, voters));
        }
        let asked = peers.into_iter().map(|(peer, groups)| async move {
            let addr = self.sys(|s| s.fleet.nodes.get(&peer).map(|n| n.addr.clone()));
            let mut all = BTreeMap::new();
            let Some(addr) = addr else { return (peer, all) };
            for groups in groups.chunks(DIGEST_GROUPS_PER_ASK) {
                let ask = DigestsAsk {
                    groups: groups.to_vec(),
                };
                let answer = self.peer_post(&addr, "internal/digests", &ask);
                let answer = tokio::time::timeout(ENDS_WITHIN, answer).await;
                let answer = answer.ok().and_then(Result::ok);
                let answer = answer.and_then(|a| serde_json::from_value::<DigestsAnswer>(a).ok());
                all.extend(answer.unwrap_or_default().groups);
            }
            (peer, all)
        });
        let said: BTreeMap<_, _> = futures_util::future::join_all(asked)
            .await
            .into_iter()
            .collect();
        let mut outcomes = BTreeMap::new();
        for (id, from, own, voters) in groups {
            let theirs = said.iter().filter_map(|(n, of)| Some((*n, of.get(&id)?)));
            let outcome = judge(me, &own, &theirs.collect(), voters, from);
            let mut logs = self.pieces.logs();
            match outcome {
                Outcome::Proven(_) => _ = logs.differ.remove(&id),
                Outcome::Differ { .. } => _ = logs.differ.insert(id),
                Outcome::NotYet => {}
            }
            let _one = outcomes.insert(id, outcome);
        }
        outcomes
    }

    /// Whether the replicas of `group` have different states.
    fn differs(&self, group: GroupId) -> bool {
        self.pieces.logs().differ.contains(&group)
    }

    /// What tells this founding of the cluster from another.
    fn founding_id(&self) -> String {
        self.config.cluster.clone()
    }
}

impl Node {
    /// The id of the applied entry of `g` at `index`.
    fn id_at(&self, g: &AppGroup, index: u64) -> Option<LogId> {
        let m = g.metrics();
        let known = [m.last_applied, m.snapshot, m.purged];
        let known = known.into_iter().flatten().find(|l| l.index == index);
        known.or_else(|| {
            let read = off_workers(|| self.applied_entries(g, index.checked_sub(1), 1));
            match read {
                Ok(LogRead::Entries(e)) => e.first().map(|e| e.log_id),
                _ => None,
            }
        })
    }

    /// What the backups of apps in `dir` are now: pieces only while a program takes them away, or
    /// once some are there, for as long as the disk has room.
    fn mode_in(&self, dir: &Path) -> Mode {
        if !self.feature_logged(Feature::BackupPieces) {
            return Mode::States;
        }
        let upload = self.config.backup_upload.as_ref();
        let state = upload.and_then(|u| uploaded::read(&u.state, &u.url));
        if state.is_some_and(|s| s.active_lately(self.backup_clock())) {
            return Mode::Pieces;
        }
        let own = |name: &String| {
            parse_pack_name(name).is_some_and(|(_, node)| node == self.config.node_id)
        };
        // Where it does not list, that a pack is there cannot be ruled out.
        let packs = crate::backup::names(&dir.join(PIECES));
        match packs.map_or(true, |names| names.iter().any(own)) {
            false => Mode::States,
            true if disk_is_low(dir) => Mode::Stopped,
            true => Mode::Pieces,
        }
    }

    /// Whether pieces are the backups of this node's apps, as the last pass found it.
    pub(super) fn backs_apps_up_in_pieces(&self) -> bool {
        self.pieces.state().mode != Mode::States
    }

    /// Whether no piece is written because the disk is nearly full.
    pub(crate) fn pieces_stopped(&self) -> bool {
        self.pieces.state().mode == Mode::Stopped
    }

    /// The minute's pack in `dir`: what each app of `listed` that this node backs up applied since
    /// its mark. Answers the apps, or the pack, it failed for.
    pub(super) async fn write_pieces(
        &self,
        dir: &Path,
        listed: &[Listed],
    ) -> Vec<(String, eyre::Report)> {
        let mode = off_workers(|| self.mode_in(dir));
        let before = std::mem::replace(&mut self.pieces.state().mode, mode);
        if mode == Mode::Stopped && before != mode {
            error!(
                "the apps' entries are backed up no more: nothing takes the packs away, and the \
                 backup directory's disk is nearly full"
            );
        }
        let place = self.packs_in(dir);
        if mode != Mode::Pieces {
            self.hold_only(&[]);
            // What there is of each app is still told.
            let known = (mode == Mode::Stopped).then(|| self.know_marks(&place, &[]));
            let unread = known.and_then(Result::err);
            return unread.map(|e| (PIECES.to_owned(), e)).into_iter().collect();
        }
        let apps = listed.iter().filter_map(|item| match item {
            Listed::App(app, g) if self.still_ours(item, false)() => {
                Some((app.clone(), Arc::clone(g)))
            }
            _ => None,
        });
        let apps: Vec<_> = apps.collect();
        self.hold_only(&apps);
        let mut failed = Vec::new();
        if let Err(e) = self.know_marks(&place, &apps) {
            self.count_pack(Err(e), None, &mut failed);
            return failed;
        }
        let all = place.minute / ALL_APPS_EVERY != self.pieces.state().all_named / ALL_APPS_EVERY;
        let ready = self.ready(apps, all, &mut failed).await;
        let wrote = off_workers(|| self.write_packs(&place, ready, &mut failed));
        self.count_pack(wrote, all.then_some(place.minute), &mut failed);
        failed.extend(self.prove_copies(dir).await);
        self.pieces.state().failed = failed.iter().map(|(app, _)| app.clone()).collect();
        self.pieces.copies_due.notify_one();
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

    /// Writes what `g` applied since the last pack, if this node writes for it: it is about to drop
    /// the group. It gives up after `within`.
    pub async fn write_last_piece(&self, g: &Arc<AppGroup>, within: Duration) {
        let writes = self.pieces.logs().held.contains_key(&g.id());
        let Some(dir) = self.config.backup_dir.as_ref().filter(|_| writes) else {
            return;
        };
        let place = Place {
            until: Some(Instant::now() + within),
            ..self.packs_in(dir)
        };
        let app = g.read_local(|m, _| m.app_id.clone());
        let last = tokio::time::timeout(within, async {
            let _one = self.backing_up.lock().await;
            let mut failed = Vec::new();
            let apps = vec![(app.clone(), Arc::clone(g))];
            let ready = self.ready(apps, false, &mut failed).await;
            let wrote = off_workers(|| self.write_packs(&place, ready, &mut failed))?;
            failed.pop().map_or(Ok(wrote), |(_, e)| Err(e))
        });
        if !matches!(last.await, Ok(Ok(_))) {
            warn!(app = %app, group = g.id(), "the last entries of a group that goes are in no pack");
        }
        self.release_log(g.id());
    }

    /// What there is of `app`'s backup in pieces. `last` is what the pass before found.
    pub(super) fn checked_pieces(
        &self,
        app: &str,
        g: &AppGroup,
        last: Option<&CheckedGroup>,
    ) -> CheckedGroup {
        let of = self.history(app, g);
        let listed = || Arc::new(g.read_local(|m, _| m.listed_segments()));
        let now = self.backup_clock();
        let differs = self.differs(g.id());
        let mut state = self.pieces.state();
        let failed = state.failed.contains(app) || state.failed_in_a_row >= FAILED_IN_A_ROW;
        let mode = state.mode;
        let chain = state.chains.entry(of).or_default();
        let segments = Arc::clone(chain.segments.get_or_insert_with(listed));
        let unproven = |since: u64| now.saturating_sub(since) >= PROVEN_WITHIN;
        let wrong = if g.stopped().is_some() {
            Some(reason::STOPPED)
        } else if mode == Mode::Stopped {
            Some(reason::LOW_DISK)
        } else if failed || chain.mark.is_none() {
            Some(reason::FAILED)
        } else if chain.gap {
            Some(reason::GAP)
        } else if differs {
            Some(reason::DIFFERS)
        } else if chain.unproven_since.is_some_and(unproven) {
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
        CheckedGroup::of_pieces(g.id(), found, segments.to_vec(), last)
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

    fn history(&self, app: &str, g: &AppGroup) -> History {
        History {
            app: app.to_owned(),
            group: g.id(),
            founding: self.founding_id(),
        }
    }

    /// Lets go of the logs of groups this node no longer writes for, and holds the whole log of one
    /// it begins with. One its app moved out of waits for its last piece.
    fn hold_only(&self, apps: &[(String, Arc<AppGroup>)]) {
        let ours: BTreeSet<GroupId> = apps.iter().map(|(_, g)| g.id()).collect();
        let held: BTreeSet<GroupId> = self.pieces.logs().held.keys().copied().collect();
        let waits = |id: GroupId| {
            let g = self.app_group(id).filter(|g| g.status().is_leader);
            g.is_some_and(|g| !self.serves_app(&g)) && self.pieces.state().mode == Mode::Pieces
        };
        for group in held.difference(&ours).filter(|g| !waits(**g)) {
            self.release_log(*group);
        }
        for group in ours.difference(&held) {
            self.hold_log(*group, 0);
        }
    }

    /// Reads the marks from the directory, once since the start.
    fn know_marks(&self, place: &Place<'_>, apps: &[(String, Arc<AppGroup>)]) -> eyre::Result<()> {
        if !self.pieces.state().read {
            let chains = off_workers(|| read_chains(place))?;
            let mut state = self.pieces.state();
            (state.chains, state.read) = (chains, true);
        }
        for (app, g) in apps {
            let of = self.history(app, g);
            let mark = self.pieces.state().chains.get(&of).and_then(|c| c.mark);
            if let Some(mark) = mark {
                self.hold_log(g.id(), mark.index);
            }
        }
        Ok(())
    }

    /// The rows of the minute's pack: of `all` the apps, or of those with something to say.
    async fn ready(
        &self,
        apps: Vec<(String, Arc<AppGroup>)>,
        all: bool,
        failed: &mut Vec<(String, eyre::Report)>,
    ) -> Vec<Ready> {
        let chain = |app: &str, g: &AppGroup| {
            let chains = &self.pieces.state().chains;
            chains
                .get(&self.history(app, g))
                .cloned()
                .unwrap_or_default()
        };
        // Of an app that went idle too, until its last state is proven.
        let unproven = apps
            .iter()
            .filter(|(app, g)| chain(app, g).proven_at() < Some(g.applied()) && g.applied() > 0);
        let asks: Vec<_> = unproven.map(|(_, g)| (g.id(), None)).collect();
        let mut proofs = self.prove_groups(&asks).await;
        let mut due = Vec::new();
        for (app, g) in apps {
            let of = self.history(&app, &g);
            let chain = chain(&app, &g);
            let proof = match proofs.remove(&g.id()) {
                Some(Outcome::Proven(p)) if Some(p.at.index) > chain.proven_at() => Some(p),
                _ => None,
            };
            let quiet = chain.told.is_some_and(|(_, complete)| complete)
                && chain.mark.is_some_and(|m| m.index >= g.applied());
            if all || !quiet || proof.is_some() {
                due.push((of, g, chain, proof));
            }
        }
        let groups: Vec<_> = due.iter().map(|(_, g, ..)| Arc::clone(g)).collect();
        // Asked before the logs are read: an entry read later is then no surprise.
        let ends = self.ends_of(&groups).await;
        let mut ready = Vec::new();
        for (of, g, chain, proof) in due {
            let end = ends.get(&g.id()).copied().flatten();
            let app = of.app.clone();
            let new_proof = proof.is_some();
            match off_workers(|| self.row_of(of, g, &chain, end, proof)) {
                Ok(r)
                    if all
                        || new_proof
                        || r.new.is_some()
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

    /// What to say of an app whose log its leader says ends at `end`.
    fn row_of(
        &self,
        of: History,
        group: Arc<AppGroup>,
        chain: &Chain,
        end: Option<LogId>,
        proof: Option<Proof>,
    ) -> eyre::Result<Ready> {
        // Before the state that is written: a file dropped meanwhile is one of its files.
        let listed = group.read_local(|m, _| m.listed_segments());
        let digests = group
            .digests()
            .ok_or_else(|| eyre::eyre!("an app without a digest"))?;
        let applied = digests.applied.index;
        let new = if chain.mark.is_some_and(|m| m.index >= applied) {
            None
        } else {
            Some(self.new_of(&of, &group, chain, digests, listed)?)
        };
        let last = new.as_ref().map(|n| n.last).or(chain.mark);
        let last = last.ok_or_else(|| eyre::eyre!("an app without an entry"))?;
        // One that was given before too: whichever pack is lost, a later one has it.
        let proof = proof.or_else(|| chain.proof.clone());
        Ok(Ready {
            proof: proof.filter(|_| !self.differs(group.id())),
            group,
            of,
            committed: end.map_or(last, |end| end.max(last)),
            complete: end.is_some_and(|end| end <= last),
            new,
        })
    }

    fn new_of(
        &self,
        of: &History,
        g: &AppGroup,
        chain: &Chain,
        digests: Digests,
        mut segments: Vec<String>,
    ) -> eyre::Result<New> {
        let applied = digests.applied.index;
        let mut before = chain.mark;
        let new_group = before.is_none() && self.is_new(of, g);
        let mut gap = false;
        if let LogRead::Cut = self.applied_entries(g, before.map(|b| b.index), 1)? {
            before = g.metrics().purged;
            gap = chain.mark.is_some();
            warn!(app = %of.app, "the log no longer reaches back to the last pack");
        }
        let after = before.map(|b| b.index);
        let last = self.id_at(g, applied);
        let last = last.ok_or_else(|| eyre::eyre!("the last applied entry is not in the log"))?;
        let parts: BTreeSet<String> = g
            .read_local(|m, _| m.listed_segments())
            .into_iter()
            .collect();
        segments.extend(parts.iter().cloned());
        segments.sort_unstable();
        segments.dedup();
        if let Some(dir) = &self.config.backup_dir {
            let last = self.backups_checked();
            let last = last.as_ref().and_then(|l| l.groups.get(&of.app));
            self.hold_for_backup(dir, &of.app, segments.clone(), last)?;
        }
        let known = chain.parts.clone().unwrap_or_default();
        let hashes = |of: BTreeSet<&String>| -> eyre::Result<Vec<PartHash>> {
            let hash = |h: &&String| Ok(<PartHash>::try_from(hex::decode(h)?.as_slice())?);
            of.iter().map(hash).collect()
        };
        let state_bytes = self.engine.state_bytes(g.id())?.unwrap_or_default();
        Ok(New {
            gap,
            new_group,
            segments: Arc::new(segments),
            work: Cell::new(0),
            before,
            last,
            added: hashes(parts.difference(&known).collect())?,
            removed: hashes(known.difference(&parts).collect())?,
            parts,
            end: End {
                digest_before: chain.digest.filter(|_| before == chain.mark),
                digest: digests.applied.digest,
                digest_version: digests.version,
                state_bytes,
                state_rows: chain.rows_in(state_bytes),
                at: self.backup_clock(),
            },
            digests: (digests.recorded.into_iter())
                .filter(|d| Some(d.index) > after && d.index <= applied)
                .collect(),
        })
    }

    /// Whether `g`, of which this node wrote nothing yet, is a new group and not one it took over:
    /// it led it from the first entry on, or wrote for the app in the group before.
    fn is_new(&self, of: &History, g: &AppGroup) -> bool {
        let wrote_before = |h: &History| h.app == of.app && h.founding == of.founding;
        if self.pieces.state().chains.keys().any(wrote_before) {
            return true;
        }
        let m = g.metrics();
        // The first is the members a group begins with, which no leader wrote.
        match self.applied_entries(g, Some(0), 1) {
            Ok(LogRead::Entries(e)) => e.first().is_some_and(|e| {
                e.log_id.leader_id.node_id == self.config.node_id
                    && m.last_applied
                        .is_some_and(|l| l.leader_id == e.log_id.leader_id)
            }),
            _ => false,
        }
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
                Ok(bytes) => {
                    for (r, bytes) in ready.drain(..bytes.len()).zip(bytes) {
                        let mut state = self.pieces.state();
                        let chain = state.chains.entry(r.of.clone()).or_default();
                        let group = r.group.id();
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

    /// Writes one pack and reads it back. It holds the first of `ready`: the bytes of each are the
    /// answer.
    fn write_pack(&self, place: &Place<'_>, ready: &[Ready]) -> Result<Vec<u64>, Void> {
        let random = hex::encode(calimero_identity::random::<8>());
        let name = format!("{}.{}.{random}.pack", place.minute, place.node);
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
        done
    }

    fn fill(&self, place: &Place<'_>, name: &str, tmp: &Path, ready: &[Ready]) -> Result<(), Void> {
        let failed = Rc::new(Cell::new(false));
        let out = Out {
            file: BufWriter::new(std::fs::File::create_new(tmp)?),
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
                        crate::testing::read_piece(&r.of.app)?;
                        self.applied_entries(&r.group, after, READ_BYTES)
                    }),
                    after: new.before.map(|b| b.index),
                    last: new.last.index,
                    at_hand: Vec::new().into_iter(),
                    until: place.until,
                    work: &new.work,
                }),
                added: &new.added,
                removed: &new.removed,
                digests: &new.digests,
                end: new.end.clone(),
            });
            let named = RowOf {
                of: r.of.clone(),
                committed: Some(r.committed),
                complete: r.complete,
                proof: r.proof.clone(),
                piece,
            };
            match pack.app(named) {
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
            let waiting = copies.filter(|(_, c)| !c.proven && c.digest_version == DIGEST_VERSION);
            waiting.map(|(of, c)| (of.clone(), c.clone())).collect()
        };
        let asks = waiting.iter().map(|(of, c)| (of.group, Some(c.last.index)));
        let mut proofs = self.prove_groups(&asks.collect::<Vec<_>>()).await;
        let mut failed = Vec::new();
        for (of, copied) in waiting {
            let Some(Outcome::Proven(proof)) = proofs.remove(&of.group) else {
                continue;
            };
            if self.differs(of.group) {
                continue;
            }
            match off_workers(|| put_proof(dir, &self.cluster_key, &of, &copied, &proof)) {
                Ok(()) => {
                    let mut state = self.pieces.state();
                    let copy = state.chains.get_mut(&of).and_then(|c| c.copy.as_mut());
                    if let Some(copy) = copy.filter(|c| c.name == copied.name) {
                        copy.proven = true;
                    }
                }
                Err(e) => failed.push((of.app, e)),
            }
        }
        failed
    }

    /// Told when a full copy may be due ([`Self::write_due_copies`]).
    pub(crate) fn copies_due(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.pieces.copies_due)
    }

    /// Writes the full copies that are due, one after the other. Answers the apps it failed for,
    /// which are due again after the next pass.
    pub async fn write_due_copies(&self) -> Vec<(String, eyre::Report)> {
        let mut failed = Vec::new();
        let Some(dir) = self.config.backup_dir.as_ref() else {
            return failed;
        };
        let _one = self.pieces.copying.lock().await;
        for item in self.backup_groups(false) {
            let Listed::App(app, g) = &item else { continue };
            let of = self.history(app, g);
            let due = |c: &Chain| {
                let state = self.engine.state_bytes(g.id()).ok().flatten();
                c.copy_due(state.unwrap_or_default(), self.backup_clock())
            };
            if !self.pieces.state().chains.get(&of).is_some_and(due)
                || self.pieces.state().mode != Mode::Pieces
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
        let at = self.backup_clock();
        let due = {
            let mut state = self.pieces.state();
            let chain = state.chains.get_mut(of);
            // A gap from here on is not in it.
            chain.map_or((false, false), |c| {
                (std::mem::take(&mut c.gap), std::mem::take(&mut c.new_group))
            })
        };
        let wrote = self.copy_of(dir, of, g, at).await;
        let written = wrote.is_ok();
        if let Some(chain) = self.pieces.state().chains.get_mut(of) {
            match &wrote {
                Ok(copy) => chain.copied(copy.clone()),
                Err(_) => {
                    chain.gap |= due.0;
                    chain.new_group |= due.1;
                }
            }
        }
        if written {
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
        at: u64,
    ) -> eyre::Result<Copied> {
        let (index, id, file) = self.fresh_snapshot(g).await?;
        let last = self.id_at(g, index);
        let last = last.ok_or_else(|| eyre::eyre!("the state's last entry is not in the log"))?;
        off_workers(|| {
            let key = &self.cluster_key;
            // Twice through one sealed file: a copy is named by the digest of its rows.
            let rows = |each: &mut EachRow<'_>| {
                calimero_log::read_snapshot_file(key, g.id(), &id, &file, each)
            };
            let mut digest = StateDigest::default();
            rows(&mut |k, v| {
                digest = digest.plus(StateDigest::of_row(k, v));
                Ok(())
            })?;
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
                at,
                sha256: String::new(),
                needed_to_read: Vec::new(),
            };
            let name = copy::write(dir, key, manifest, |out| rows(&mut |k, v| out.row(k, v)))?;
            let own = crate::RELEASE_VERSION;
            let wrote = Copy::look(dir, key, &of.app, &name, own)?;
            let wrote = wrote.ok_or_else(|| eyre::eyre!("a full copy is another file"))?;
            Ok(Copied::of(name, &wrote))
        })
    }

    /// Forgets what this node knows of its packs, as a start does.
    #[cfg(feature = "testing")]
    pub fn forget_pieces(&self) {
        *self.pieces.state() = State::default();
        *self.pieces.logs() = Logs::default();
    }
}

#[cfg(test)]
mod tests;
