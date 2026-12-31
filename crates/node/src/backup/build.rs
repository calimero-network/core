//! Builds the state an app had at a minute, from its full copies and the packs after them, as an
//! ordinary backup a restore takes. The app may run meanwhile: nothing of it is read or changed.
//!
//! It takes only what [`super::chain`] accepts, and gives nothing out unless the replay finds every
//! digest on its way: those the writer recorded, and those a majority of the replicas agreed on.
//!
//! Spec: [The state of a minute](https://calimero-network.github.io/core/protocol/operator/#the-state-of-a-minute)

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use calimero_log::digest::DIGEST_EVERY;
use calimero_log::machine::replay::REPLAY_MEMORY;
use calimero_log::store::{MemoryBudget, Sealer};
use calimero_log::types::Entry;
use calimero_log::{DigestAt, NodeId, Replay, ReplayError, StateDigest, DIGEST_VERSION};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::chain::{Backups, CopyAt, Plan, Refusal, RowAt, Step, Want};
use super::copy::{self, Copy};
use super::pack::{self, Content, History, Pack, PACK_SUFFIX};
use super::{
    brought_back, file_name, file_sha256, move_backup, open_file, put_file, read_note, stored_id,
    tag, unproven_id, write_as, BackupError, Manifest, FORMAT,
};
use crate::app::AppMachine;
use crate::log_safe;

/// Where a backup directory keeps its packs.
pub const PIECES: &str = "pieces";
/// How the directory a build works in ends, in [`Build::to`].
pub(crate) const SCRATCH: &str = ".build";
const MIB: u64 = 1024 * 1024;
/// What an app's state takes in memory: tenths of its bytes, and more for each row. With rows of
/// 1 kB the first alone is what was measured; the second is on the safe side for small ones.
const STATE_TENTHS: u64 = 14;
const PER_ROW: u64 = 512;
const PER_ROW_ON_DISK: u64 = 64;
const BESIDE: u64 = 200 * MIB;
/// The caches a replay is tried with, largest first.
const CACHES: [u64; 3] = [256 * MIB, 128 * MIB, 64 * MIB];
const NAMED: usize = 20; // files an answer names, of those not used
/// How many minutes after the one wanted are looked at first, for the proof of its end.
const PROVEN_WITHIN: u64 = 60;

/// The directory a build of `app` works in.
pub(crate) fn scratch_of(app: &str) -> String {
    format!(".{app}{SCRATCH}")
}

/// Why nothing was built. Nothing was changed either, and nothing is left behind.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The app whose state is being built.
    #[error("the state of {0} is being built on this node; ask again once that ends")]
    Busy(String),
    #[error(
        "the state needs about {need} MiB of {what} while it is built, and {room} MiB may be used; \
         build it on a node with more{unread}"
    )]
    TooLarge {
        what: &'static str,
        need: u64,
        room: u64,
        unread: Unreads,
    },
    #[error("{why}{unread}")]
    Refused { why: Refusal, unread: Unreads },
    /// A file of a newer release is among those at hand, and without it the minute is not had.
    #[error("{why}; without it: {without}{unread}")]
    Newer {
        why: String,
        without: Refusal,
        unread: Unreads,
    },
    /// A file the state would be built from does not read or is of another state, and nothing else
    /// gives it.
    #[error("not every backup is good; without those that are not: {without}{unread}")]
    NoOther { without: Refusal, unread: Unreads },
    /// `others`: what the release a file on the way was written by may have done otherwise.
    #[error(
        "the backups do not give the state they say, at entry {index}: {what}{others}{unread}"
    )]
    NotTheState {
        index: u64,
        what: &'static str,
        others: String,
        unread: Unreads,
    },
    #[error("the node stopped before the state was built; ask for it again once it runs")]
    Stopping,
    #[error(
        "the state was not built within the time a build may take (`maxRestoreBuildHours`); build it on \
         a faster node, or a minute sooner after a full copy"
    )]
    TooLong,
    #[error("a state is not built into the backup directory it is built from")]
    Inside,
    /// Its words may name a path on this node.
    #[error("this node failed while the state was built: {}", log_safe::kind(.0.as_ref()))]
    Other(#[from] eyre::Report),
}

impl BuildError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Busy(_) => "BUILD_IN_PROGRESS",
            Self::TooLarge { .. } => "BUILD_TOO_LARGE",
            Self::Refused { why, .. } => why.code(),
            Self::Newer { .. } => "BACKUP_FROM_NEWER_RELEASE",
            Self::NoOther { .. } | Self::NotTheState { .. } => "BAD_BACKUP",
            Self::Stopping => "NODE_STOPPING",
            Self::TooLong => "BUILD_TOO_LONG",
            Self::Inside | Self::Other(_) => "INTERNAL",
        }
    }

    /// Why there is no way to the minute, where that is the reason.
    #[must_use]
    pub const fn refusal(&self) -> Option<&Refusal> {
        match self {
            Self::Refused { why, .. } => Some(why),
            Self::Newer { without, .. } | Self::NoOther { without, .. } => Some(without),
            Self::Busy(_)
            | Self::TooLarge { .. }
            | Self::NotTheState { .. }
            | Self::Stopping
            | Self::TooLong
            | Self::Inside
            | Self::Other(_) => None,
        }
    }

    /// The same, naming the files that were not used.
    fn naming(mut self, files: Unreads) -> Self {
        match &mut self {
            Self::TooLarge { unread, .. }
            | Self::Refused { unread, .. }
            | Self::Newer { unread, .. }
            | Self::NoOther { unread, .. }
            | Self::NotTheState { unread, .. } => *unread = files,
            Self::Busy(_) | Self::Stopping | Self::TooLong | Self::Inside | Self::Other(_) => {}
        }
        self
    }
}

/// A file that may be of the app and could not be used. It is never as if it were not there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub file: String,
    pub why: String,
    newer: bool,
    /// Only while the state was built, or a whole directory: more than the file itself is in doubt.
    found: bool,
}

/// The first of those files, what the operator has to act on before the rest, and how many more
/// there are: a writer that was wrong for days leaves thousands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unreads {
    pub files: Vec<Unread>,
    pub more: usize,
}

impl Unreads {
    /// Takes `file`, and lets go of the one that matters least once there are too many.
    fn push(&mut self, file: Unread) {
        self.files.push(file);
        (self.files).sort_by_key(|u| (!u.found, !u.newer, u.file.starts_with(PIECES)));
        if self.files.len() > NAMED {
            self.files.truncate(NAMED);
            self.more += 1;
        }
    }
}

impl std::fmt::Display for Unreads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for u in &self.files {
            write!(f, "; {}: {}", u.file, u.why)?;
        }
        if self.more > 0 {
            write!(f, "; and {} more files", self.more)?;
        }
        Ok(())
    }
}

fn found(file: String, why: String) -> Unread {
    Unread {
        file,
        why,
        newer: false,
        found: true,
    }
}

fn unread(file: String, why: &eyre::Report) -> Unread {
    let of = why.downcast_ref::<BackupError>();
    Unread {
        file,
        why: format!("{why:#}"),
        newer: matches!(of, Some(BackupError::NewerRelease { .. })),
        found: false,
    }
}

/// The directory `file` that does not list, as when a file lies where it belongs.
fn unlisted(file: &str, why: &std::io::Error) -> Unread {
    let why = format!("its files cannot be listed: {}", why.kind());
    found(file.to_owned(), why)
}

fn not_the_state(index: u64, what: &'static str) -> BuildError {
    BuildError::NotTheState {
        index,
        what,
        others: String::new(),
        unread: Unreads::default(),
    }
}

/// The state that is being built, and what the caller asked for.
#[derive(Clone, Debug, Default)]
pub struct Asked {
    pub app: String,
    pub minute: u64,
    /// When it began, Unix seconds.
    pub since: u64,
    /// Its files are being looked through, and nothing is replayed yet.
    pub searching: bool,
    pub founding: Option<String>,
    pub unproven: bool,
    /// The request whose uploaded backups it is built from.
    pub brought_back: Option<String>,
}

/// One state is built at a time on a node: each takes as much memory as the app does.
#[derive(Debug, Default)]
pub struct Builds(Mutex<Option<Asked>>);

/// The turn to build a state.
#[derive(Debug)]
pub struct Turn<'a>(&'a Builds);

impl Builds {
    /// What is being built, which neither begins nor ends while the caller holds this.
    pub fn now(&self) -> MutexGuard<'_, Option<Asked>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the turn, if nobody has it.
    pub fn start(&self, asked: Asked) -> Result<Turn<'_>, BuildError> {
        let mut now = self.now();
        if let Some(running) = &*now {
            return Err(BuildError::Busy(running.app.clone()));
        }
        *now = Some(asked);
        drop(now);
        Ok(Turn(self))
    }
}

impl Turn<'_> {
    /// Runs `search`, and says so to who asks meanwhile.
    fn searching<T>(&self, search: impl FnOnce() -> T) -> T {
        let say = |searching| {
            if let Some(asked) = &mut *self.0.now() {
                asked.searching = searching;
            }
        };
        say(true);
        let found = search();
        say(false);
        found
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.now() = None;
    }
}

/// How the last build of an app went, beside what it built in [`Build::to`].
const LAST: &str = ".last";

fn last_sealer(cluster_key: &[u8; 32]) -> Sealer {
    Sealer::new(&tag(cluster_key, "calimero.backup.built.v1"))
}

/// Keeps `last` as what the last build of `app` came to, instead of what was kept before.
pub(crate) fn keep_last(
    to: &Path,
    cluster_key: &[u8; 32],
    app: &str,
    last: &impl Serialize,
) -> eyre::Result<()> {
    let at = to.join(app);
    std::fs::create_dir_all(&at)?;
    let sealed = last_sealer(cluster_key).seal(app.as_bytes(), &serde_json::to_vec(last)?)?;
    put_file(&at, LAST, &sealed)
}

/// What [`keep_last`] kept.
///
/// # Errors
/// It is there and does not read.
pub(crate) fn last<T: DeserializeOwned>(
    to: &Path,
    cluster_key: &[u8; 32],
    app: &str,
) -> eyre::Result<Option<T>> {
    let Some(kept) = read_note(&to.join(app), LAST)? else {
        return Ok(None);
    };
    let sealed = kept.ok_or_else(|| eyre::eyre!("how the last build went is too large to read"))?;
    let plain = last_sealer(cluster_key).open(app.as_bytes(), &sealed)?;
    Ok(Some(serde_json::from_slice(&plain)?))
}

/// A backup file, which reads no further once the node stops or the build's time is over.
struct Stops<'a> {
    file: std::fs::File,
    stopping: &'a CancellationToken,
    until: Instant,
}

impl Read for Stops<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.stopping.is_cancelled() || Instant::now() >= self.until {
            return Err(std::io::Error::other("the build has ended"));
        }
        self.file.read(buf)
    }
}

impl Seek for Stops<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}

/// What a build may take of a node, in bytes; `None`: it cannot tell, and is not asked.
#[derive(Clone, Copy, Debug, Default)]
pub struct Room {
    pub memory: Option<u64>,
    pub disk: Option<u64>,
}

/// What to build, from where, and for which node.
pub struct Build<'a> {
    pub dir: &'a Path,
    pub cluster_key: &'a [u8; 32],
    pub app: &'a str,
    pub want: &'a Want,
    /// The `merod` version and the release of this node, and its number.
    pub own: &'a str,
    pub release: &'a str,
    pub node: u64,
    /// A directory of its own, outside `dir`: what is built is no backup of the cluster's.
    pub to: &'a Path,
    pub stopping: &'a CancellationToken,
    /// When it is given up: no other begins on the node meanwhile.
    pub until: Instant,
    /// What the cluster itself knows of differences between the app's replicas.
    pub known: &'a [(History, pack::Doubt)],
}

/// The backup files of an app that were looked at.
pub(crate) struct AtHand {
    pub backups: Backups,
    /// Those not to be used.
    pub unread: Unreads,
    /// The newest minute of a pack that opened.
    pub newest: u64,
    pub named: Named,
}

/// The last minute in which each node's packs name a log.
type Named = BTreeMap<History, BTreeMap<NodeId, u64>>;

/// The latest word on differences in a log.
pub(crate) struct Doubts {
    pub known: Vec<(History, Option<pack::Doubt>)>,
    /// The newest minute of a pack that opened.
    pub newest: u64,
    /// The last minute in which each node's packs name the log.
    pub named: BTreeMap<NodeId, u64>,
}

/// The full copies of an app, and why others are not among them.
type Copies = (Vec<CopyAt>, Unreads);
/// The pieces read to their end: of a pack, the number of a row and of a piece of it.
type Whole = BTreeSet<(String, usize, usize)>;

/// A state that was built.
#[derive(Clone, Debug)]
pub struct Built {
    /// What it was built to. Its minute is the one the state really is of, also when that is the
    /// one asked for. `proven` says nothing of whether it is the newest there was.
    pub plan: Plan,
    /// The newest minute of a pack that opened, and the last in which each node's name this log.
    pub newest: u64,
    pub named: BTreeMap<NodeId, u64>,
    /// Its file below [`Build::to`], as `{app}/{name}`, and that file's SHA-256.
    pub name: String,
    pub sha256: String,
    pub unread: Unreads,
}

/// The memory a replay of a state of `bytes` in `rows` may take: the largest cache that fits `free`.
fn budget((bytes, rows): (u64, u64), free: Option<u64>) -> Result<MemoryBudget, BuildError> {
    let with = |cache: u64| MemoryBudget {
        block_cache_bytes: usize::try_from(cache).unwrap_or(usize::MAX),
        ..REPLAY_MEMORY
    };
    let state = (bytes / 10)
        .saturating_mul(STATE_TENTHS)
        .saturating_add(rows.saturating_mul(PER_ROW));
    let need = |cache: u64| {
        let buffers = REPLAY_MEMORY.write_buffer_bytes as u64;
        state.saturating_add(cache + buffers + BESIDE)
    };
    let fits = |cache: &u64| free.is_none_or(|free| need(*cache) <= free);
    let least = CACHES[CACHES.len() - 1];
    let cache = CACHES.into_iter().find(fits);
    cache.map(with).ok_or_else(|| BuildError::TooLarge {
        what: "memory",
        need: need(least) / MIB,
        room: free.unwrap_or_default() / MIB,
        unread: Unreads::default(),
    })
}

/// Why a replay gave nothing.
enum Failed {
    /// The full copy it starts from does not read: another one may.
    Copy(eyre::Report),
    /// These packs do not read, or are of another state than it finds. From entry `settled` on it
    /// is not the copy that is wrong: a row that was may have been written anew before.
    Packs {
        packs: BTreeMap<String, Wrong>,
        settled: Option<u64>,
    },
    /// The state is not the one the replicas agreed on, and the copy's own proof was not reached.
    Differs(BuildError),
    Build(BuildError),
}

impl<E: Into<BuildError>> From<E> for Failed {
    fn from(e: E) -> Self {
        Self::Build(e.into())
    }
}

/// Why a replay went no further.
enum Stop {
    /// A pack gave no more entries: [`Way::wrong`] says which.
    Pack,
    Build(BuildError),
}

impl<E: Into<BuildError>> From<E> for Stop {
    fn from(e: E) -> Self {
        Self::Build(e.into())
    }
}

/// What is wrong with a pack.
struct Wrong {
    why: String,
    /// It does not read, whatever copy the replay started from.
    unreadable: bool,
    /// The first entry at which it says another state.
    from: u64,
}

impl Wrong {
    fn unreadable(why: &eyre::Report) -> Self {
        Self {
            why: format!("{why:#}"),
            unreadable: true,
            from: 0,
        }
    }
}

/// A copy not yet seen to be right, and the packs that disagree with it: either may be wrong.
struct Doubt {
    copy: CopyAt,
    packs: Vec<(String, String)>,
    /// The entry it came to its proof at: the packs disagree with it before that.
    settled: Option<u64>,
}

/// What was found not to be good, while a state is built.
struct Bad<'a> {
    app: &'a str,
    unread: Unreads,
    /// Tried again, the newest first, once nothing else gives the minute.
    doubted: VecDeque<Doubt>,
    /// The one of them that is being tried.
    taken: Option<Doubt>,
    /// The packs found not to be good, whichever copy is.
    wrong: BTreeSet<String>,
    /// Whether any file was of another state: more may be.
    any_differs: bool,
}

impl Bad<'_> {
    fn copy(&mut self, name: &str, why: String) {
        let file = format!("{}/{name}", self.app);
        self.unread.push(found(file, why));
    }

    fn pack(&mut self, name: &str, why: String) {
        let file = format!("{PIECES}/{name}");
        self.unread.push(found(file, why));
    }

    /// Leaves the copy `name` out for good, and takes the packs again that disagreed with it and
    /// were not found wrong since.
    fn drop_copy(&mut self, backups: &mut Backups, name: &str, why: String) {
        self.leave_out(backups, name);
        self.copy(name, why);
    }

    fn leave_out(&mut self, backups: &mut Backups, name: &str) {
        let taken = self.taken.take_if(|d| d.copy.name == name);
        let packs = taken.into_iter().flat_map(|d| d.packs);
        let packs = packs.map(|(pack, _)| pack);
        let packs: Vec<_> = packs.filter(|pack| !self.wrong.contains(pack)).collect();
        backups.drop_copy(name, &packs);
    }

    /// Whether nothing is left against the copy: it came to its proof, and each pack that
    /// disagreed with it before that was found wrong.
    fn is_cleared(&self, d: &Doubt) -> bool {
        d.settled.is_some() && d.packs.iter().all(|(pack, _)| self.wrong.contains(pack))
    }

    /// Leaves out the copies that are as wrong as `pack` is from entry `from` on, for a state at
    /// `end`: a replay from a proven one has shown it.
    fn copies_like(&mut self, backups: &mut Backups, pack: &str, from: u64, end: u64) {
        for name in backups.as_wrong_as(pack, from, end) {
            let why = format!(
                "nothing at hand proves it, and {PIECES}/{pack}, of the same node or the \
                 same state, is wrong"
            );
            self.drop_copy(backups, &name, why);
        }
    }

    /// Names the copies still in doubt.
    fn doubts(&mut self) {
        for d in std::mem::take(&mut self.doubted) {
            if !self.is_cleared(&d) {
                self.copy(&d.copy.name, d.why());
            }
        }
    }

    /// Says what the state that was built as `plan` says leaves open.
    fn built(&mut self, plan: &Plan) {
        let name = &plan.copy.name;
        let other = self.taken.take_if(|d| d.copy.name != *name);
        self.doubted.extend(other);
        self.doubts();
        if let Some(at) = plan.proven_at {
            // From there on the state is the replicas' own.
            let mut packs = self.taken.take().map_or_else(Vec::new, |d| d.packs);
            packs.retain(|(pack, _)| !self.wrong.contains(pack));
            for (pack, why) in packs {
                self.pack(
                    &pack,
                    format!("{why}, or {name} is wrong before entry {at}"),
                );
            }
        } else if let Some(d) = self.taken.take() {
            let why = "the state is built from it all the same, and may be wrong: nothing proves \
                       it, and the packs named here disagree with it";
            self.first(name, why);
            for (pack, why) in &d.packs {
                self.pack(
                    pack,
                    format!("{why}, or {name} is wrong: nothing proves which"),
                );
            }
        } else if self.any_differs {
            let why = "the state is built from it, and nothing at hand proves it: it may be of \
                       another state too, as what is named here is";
            self.first(name, why);
        }
    }

    /// Names the copy `name` before all else, as only so many files are named.
    fn first(&mut self, name: &str, why: &str) {
        let file = format!("{}/{name}", self.app);
        self.unread.files.insert(0, found(file, why.into()));
    }
}

impl Doubt {
    fn why(&self) -> String {
        let first = self.packs.first();
        let first = first.map_or_else(String::new, |(p, why)| format!("{PIECES}/{p}: {why}"));
        let all = self.packs.len();
        if let Some(at) = self.settled {
            return format!(
                "it comes to its proof at entry {at}, but {all} packs disagree with it before \
                 that, the first {first}"
            );
        }
        let proof = match self.copy.proof {
            Some(_) => "it was not seen to come to its proof",
            None => "nothing proves it",
        };
        format!("{proof}, and {all} packs disagree with it, the first {first}")
    }
}

/// Removes a directory with all that is in it when it goes.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!(error_kind = ?e.kind(), "a build's files were not removed");
        }
    }
}

impl Build<'_> {
    /// Builds it. Blocks on the disk, for minutes: the caller gives it a thread.
    pub fn run(&self, turn: &Turn<'_>, room: Room) -> Result<Built, BuildError> {
        if self.to.starts_with(self.dir) {
            return Err(BuildError::Inside);
        }
        let built = self.build_near(turn, room).and_then(|built| match built {
            Some(built) => Ok(built),
            None => self.build(turn.searching(|| self.at_hand())?, room),
        });
        // What fails once it is to end fails for that.
        built.map_err(|e| self.go_on().err().unwrap_or(e))
    }

    /// Builds it from the packs between the newest proven copy before the minute and a while after
    /// it. `None`: they do not give a proven state, so every pack counts.
    fn build_near(&self, turn: &Turn<'_>, room: Room) -> Result<Option<Built>, BuildError> {
        let copies = self.copies()?;
        let until = self.want.minute.saturating_add(1).saturating_mul(60);
        let before = copies.0.iter().filter(|c| c.proof.is_some());
        let before = before.map(|c| &c.manifest).filter(|m| m.at < until);
        let Some(copy) = before.max_by_key(|m| m.at) else {
            return Ok(None);
        };
        let (of, from) = (copy.of.clone(), (copy.at / 60).saturating_sub(1));
        let to = self.want.minute.saturating_add(PROVEN_WITHIN);
        let (copies, mut unread) = copies;
        let wanted = |minute| (from..=to).contains(&minute);
        let near = turn.searching(|| {
            let doubts = self.latest_doubts(&of, &mut unread, wanted)?;
            let mut near = self.with_packs((copies, unread), &doubts.known, wanted)?;
            near.newest = doubts.newest;
            let _in_those = near.named.insert(of.clone(), doubts.named);
            Ok::<_, BuildError>(near)
        })?;
        let plan = near.backups.plan(self.want, self.stopping);
        if !plan.is_ok_and(|plan| plan.proven && plan.copy.manifest.of == of) {
            return Ok(None);
        }
        match self.build(near, room) {
            Err(e) if e.refusal().is_some() || matches!(e, BuildError::NotTheState { .. }) => {
                Ok(None)
            }
            built => built.map(Some),
        }
    }

    pub(crate) fn build(&self, at_hand: AtHand, room: Room) -> Result<Built, BuildError> {
        let AtHand {
            mut backups,
            unread,
            newest,
            mut named,
        } = at_hand;
        let mut bad = Bad {
            app: self.app,
            unread,
            doubted: VecDeque::new(),
            taken: None,
            wrong: BTreeSet::new(),
            any_differs: false,
        };
        let built = self.build_from(&mut backups, &mut bad, room);
        match built {
            Ok((plan, name, sha256)) => Ok(Built {
                newest,
                named: named.remove(&plan.copy.manifest.of).unwrap_or_default(),
                plan,
                name,
                sha256,
                unread: bad.unread,
            }),
            Err(e) => {
                bad.doubted.extend(bad.taken.take());
                bad.doubts();
                Err(e.naming(bad.unread))
            }
        }
    }

    /// Each round leaves out a pack or a copy, or takes one of the copies in doubt, which are never
    /// more than there are copies: it ends.
    fn build_from(
        &self,
        backups: &mut Backups,
        bad: &mut Bad<'_>,
        room: Room,
    ) -> Result<(Plan, String, String), BuildError> {
        let mut whole = Whole::new();
        loop {
            self.go_on()?;
            let plan = match backups.plan(self.want, self.stopping) {
                Ok(plan) => plan,
                Err(without) => {
                    if let Some(taken) = &bad.taken {
                        let (name, why) = (taken.copy.name.clone(), taken.why());
                        if bad.is_cleared(taken) {
                            bad.leave_out(backups, &name);
                        } else {
                            bad.drop_copy(backups, &name, why);
                        }
                    }
                    if let Some(next) = bad.doubted.pop_front() {
                        backups.put_back(next.copy.clone());
                        next.packs.iter().for_each(|(p, _)| backups.set_aside(p));
                        bad.taken = Some(next);
                        continue;
                    }
                    let unread = Unreads::default();
                    let newer = bad
                        .unread
                        .files
                        .iter()
                        .find(|u| u.newer)
                        .map(|u| u.why.clone());
                    return Err(match newer {
                        // One found bad on the way is a reason of its own.
                        _ if bad.unread.files.iter().any(|u| u.found) => {
                            BuildError::NoOther { without, unread }
                        }
                        Some(why) => BuildError::Newer {
                            why,
                            without,
                            unread,
                        },
                        None => BuildError::Refused {
                            why: without,
                            unread,
                        },
                    });
                }
            };
            let copy = &plan.copy.name;
            let memory = self.memory(&plan, room)?;
            let whole = self.check(&plan, &mut whole);
            match whole.and_then(|()| self.replay(&plan, memory)) {
                Ok((name, sha256)) => {
                    bad.built(&plan);
                    return Ok((plan, name, sha256));
                }
                // An older copy may do.
                Err(Failed::Copy(why)) => bad.drop_copy(backups, copy, format!("{why:#}")),
                Err(Failed::Packs { packs, settled }) => {
                    bad.any_differs |= packs.values().any(|wrong| !wrong.unreadable);
                    let mut differ = Vec::new();
                    for (pack, wrong) in packs {
                        if wrong.unreadable || settled.is_some_and(|at| at <= wrong.from) {
                            backups.set_aside(&pack);
                            let _new = bad.wrong.insert(pack.clone());
                            if !wrong.unreadable {
                                bad.copies_like(backups, &pack, wrong.from, plan.end.index);
                            }
                            bad.pack(&pack, wrong.why);
                        } else {
                            differ.push((pack, wrong.why));
                        }
                    }
                    if differ.is_empty() {
                        continue;
                    }
                    if let Some(taken) = &mut bad.taken {
                        differ.iter().for_each(|(p, _)| backups.set_aside(p));
                        taken.packs.extend(differ);
                        taken.settled = taken.settled.or(settled);
                        continue;
                    }
                    // It may be the copy that is wrong: the others first.
                    backups.drop_copy(copy, &[]);
                    bad.doubted.push_back(Doubt {
                        copy: plan.copy.clone(),
                        packs: differ,
                        settled,
                    });
                }
                Err(Failed::Differs(e)) => {
                    bad.any_differs = true;
                    bad.drop_copy(backups, copy, e.to_string());
                }
                Err(Failed::Build(e)) => return Err(e),
            }
        }
    }

    /// Names the other releases that wrote what `plan` replays, for a state that differs: an entry
    /// may do otherwise in this one.
    fn others(&self, plan: &Plan) -> String {
        let wrote = plan.steps.iter().map(|s| s.merod.as_str());
        let wrote = wrote.chain([plan.copy.manifest.merod.as_str()]);
        let wrote: BTreeSet<&str> = wrote.filter(|m| *m != self.own).collect();
        if wrote.is_empty() {
            return String::new();
        }
        let wrote: Vec<_> = wrote.into_iter().collect();
        format!(
            "; merod {} wrote some of them, and may apply an entry otherwise than this node's \
             {}: the backups may be good, so build it on a node of that release",
            wrote.join(" and "),
            self.own
        )
    }

    /// The memory the replay of `plan` may take, where there is room for the state.
    fn memory(&self, plan: &Plan, room: Room) -> Result<MemoryBudget, BuildError> {
        let ends = plan.steps.iter().map(|s| &s.what.end);
        let ends = ends.map(|end| (end.state_bytes, end.state_rows));
        let copy = &plan.copy.manifest;
        let first = (copy.state_bytes, copy.state_rows);
        let state = ends.fold(first, |most, at| (most.0.max(at.0), most.1.max(at.1)));
        // The replay's own store, the file it writes, and the backup made of that.
        let on_disk = (state.1.saturating_mul(PER_ROW_ON_DISK)).saturating_add(state.0);
        let log = REPLAY_MEMORY.max_wal_bytes;
        let disk = on_disk.saturating_mul(3).saturating_add(log);
        if let Some(free) = room.disk.filter(|free| *free < disk) {
            return Err(BuildError::TooLarge {
                what: "disk",
                need: disk / MIB,
                room: free / MIB,
                unread: Unreads::default(),
            });
        }
        budget(state, room.memory)
    }

    /// Between two steps that read no backup file, and so do not end by themselves.
    fn go_on(&self) -> Result<(), BuildError> {
        if self.stopping.is_cancelled() {
            return Err(BuildError::Stopping);
        }
        if Instant::now() >= self.until {
            return Err(BuildError::TooLong);
        }
        Ok(())
    }

    /// Reads the pieces of `plan` that are not yet known to be `whole`, so that none that is
    /// damaged costs a replay.
    fn check(&self, plan: &Plan, whole: &mut Whole) -> Result<(), Failed> {
        let mut packs = BTreeMap::new();
        for step in &plan.steps {
            let piece = (step.pack.clone(), step.number, step.piece);
            if whole.contains(&piece) {
                continue;
            }
            let read = self.open_step(plan, step);
            match read.and_then(|mut pack| pack.piece(step.number, step.piece, |_| Ok(()))) {
                Ok(()) => {
                    let _new = whole.insert(piece);
                }
                Err(e) => {
                    let _same = packs.insert(step.pack.clone(), Wrong::unreadable(&e));
                }
            }
        }
        self.go_on()?;
        if packs.is_empty() {
            return Ok(());
        }
        let settled = None;
        Err(Failed::Packs { packs, settled })
    }

    /// Every full copy and every row of the app in the directory, and what did not read.
    pub(crate) fn at_hand(&self) -> Result<AtHand, BuildError> {
        self.with_packs(self.copies()?, &self.known(), |_| true)
    }

    fn copies(&self) -> Result<Copies, BuildError> {
        let (mut copies, mut not) = (Vec::<CopyAt>::new(), Unreads::default());
        let (mut bad, mut bad_proofs) = (Vec::new(), Vec::new());
        for dir in self.copy_dirs(&mut not) {
            let app_dir = dir.join(self.app);
            let copied = copy::names(&app_dir).unwrap_or_else(|e| {
                not.push(unlisted(self.app, &e));
                Vec::new()
            });
            for name in copied {
                self.go_on()?;
                let looked = Copy::look(&dir, self.cluster_key, self.app, &name, self.own);
                let manifest = match looked {
                    Ok(Some(manifest)) => manifest,
                    Ok(None) => continue,
                    Err(e) => {
                        bad.push((name, e));
                        continue;
                    }
                };
                let proof = copy::proof_of(&app_dir, self.cluster_key, self.app, &name);
                // Without its proof the copy is still good, but proves nothing.
                let proof = proof.unwrap_or_else(|e| {
                    bad_proofs.push((name.clone(), e));
                    None
                });
                match copies.iter_mut().find(|c| c.name == name) {
                    Some(same) => {
                        let both = same.proof.take().into_iter().chain(proof);
                        same.proof = both.max_by_key(|p| (p.decided_at, p.at.index));
                    }
                    None => copies.push(CopyAt {
                        name,
                        manifest,
                        proof,
                    }),
                }
            }
        }
        // What another node's file of that name makes good is not missed.
        let has = |name: &str| copies.iter().find(|c| c.name == name);
        bad.retain(|(name, _)| has(name).is_none());
        bad_proofs.retain(|(name, _)| has(name).is_none_or(|c| c.proof.is_none()));
        for (name, e) in bad {
            not.push(unread(format!("{}/{name}", self.app), &e.into()));
        }
        for (name, e) in bad_proofs {
            let file = format!("{}/{name}{}", self.app, copy::PROOF_SUFFIX);
            not.push(unread(file, &e.into()));
        }
        Ok((copies, not))
    }

    fn copy_dirs(&self, not: &mut Unreads) -> Vec<PathBuf> {
        brought_back::copy_dirs(self.dir).unwrap_or_else(|e| {
            not.push(unlisted(self.app, &e));
            Vec::new()
        })
    }

    /// The full copy `name`, of the first directory in which its file is the one its manifest says.
    fn find_copy(&self, name: &str) -> Result<Copy, BackupError> {
        let mut found = Err(BackupError::NotFound(format!(
            "of {} named {name}",
            self.app
        )));
        for dir in self.copy_dirs(&mut Unreads::default()) {
            let read = |p: &Path| self.read(p);
            found = Copy::find_with(&dir, self.cluster_key, self.app, name, self.own, read);
            if found.is_ok() {
                break;
            }
        }
        found
    }

    /// `copies` beside the app's rows of the packs `wanted` takes, by the minute in their names.
    fn with_packs(
        &self,
        (copies, mut not): Copies,
        known: &[(History, Option<pack::Doubt>)],
        wanted: impl Fn(u64) -> bool,
    ) -> Result<AtHand, BuildError> {
        let (mut rows, mut newest) = (Vec::new(), 0);
        for (minute, pack) in self.packs(&mut not) {
            self.go_on()?;
            if !wanted(minute) {
                continue;
            }
            match self.rows_of(&pack, &mut rows, &mut not) {
                Ok(()) => newest = minute.max(newest),
                Err(e) => not.push(unread(format!("{PIECES}/{pack}"), &e)),
            }
        }
        let mut named = Named::new();
        for r in &rows {
            let last = named.entry(r.row.of.clone()).or_default();
            let last = last.entry(r.node).or_default();
            *last = r.minute.max(*last);
        }
        Ok(AtHand {
            backups: Backups::new(copies, rows, known, DIGEST_VERSION),
            unread: not,
            newest,
            named,
        })
    }

    fn known(&self) -> Vec<(History, Option<pack::Doubt>)> {
        let known = self.known.iter();
        known
            .map(|(of, doubt)| (of.clone(), Some(*doubt)))
            .collect()
    }

    /// The latest word on differences in the log `of`: each node's in the last minute in which it
    /// names that log, however far back, and what the cluster knows. A pack that is not `wanted` too
    /// is named in `not` if it does not read.
    pub(crate) fn latest_doubts(
        &self,
        of: &History,
        not: &mut Unreads,
        wanted: impl Fn(u64) -> bool,
    ) -> Result<Doubts, BuildError> {
        let mut named = BTreeMap::<NodeId, u64>::new();
        let (mut known, mut newest) = (self.known(), 0);
        for (minute, name) in self.packs(&mut Unreads::default()).into_iter().rev() {
            self.go_on()?;
            let Some((_, node)) = pack::parse_name(&name) else {
                continue;
            };
            if named.get(&node).is_some_and(|at| *at > minute) {
                continue;
            }
            let (mut rows, mut unread_rows) = (Vec::new(), Unreads::default());
            match self.rows_of(&name, &mut rows, &mut unread_rows) {
                Ok(()) => newest = minute.max(newest),
                Err(e) => unread_rows.push(unread(format!("{PIECES}/{name}"), &e)),
            }
            if !wanted(minute) {
                unread_rows.files.into_iter().for_each(|f| not.push(f));
            }
            for row in rows.into_iter().map(|r| r.row).filter(|r| r.of == *of) {
                let _first = named.insert(node, minute);
                known.push((row.of, row.doubt));
            }
        }
        Ok(Doubts {
            known,
            newest,
            named,
        })
    }

    /// The packs at hand, each with the minute in its name. A name that is no pack's is not repeated:
    /// it may hold anything.
    fn packs(&self, not: &mut Unreads) -> Vec<(u64, String)> {
        let mut all = super::names(&self.dir.join(PIECES)).unwrap_or_else(|e| {
            not.push(unlisted(PIECES, &e));
            Vec::new()
        });
        // One being written is not a pack yet.
        all.retain(|n| n.ends_with(PACK_SUFFIX) && !n.starts_with('.'));
        let found = all.len();
        let named = |n: String| Some((pack::parse_name(&n)?.0, n));
        let mut all: Vec<_> = all.into_iter().filter_map(named).collect();
        if all.len() < found {
            not.push(Unread {
                file: PIECES.to_owned(),
                why: format!("{} files in it have no pack's name", found - all.len()),
                newer: false,
                found: false,
            });
        }
        all.sort();
        all
    }

    fn read(&self, path: &Path) -> std::io::Result<BufReader<Stops<'_>>> {
        let file = open_file(path)?;
        let stopping = self.stopping;
        let until = self.until;
        Ok(BufReader::new(Stops {
            file,
            stopping,
            until,
        }))
    }

    fn open(&self, pack: &str) -> eyre::Result<Pack<BufReader<Stops<'_>>>> {
        let file = self.read(&self.dir.join(PIECES).join(pack))?;
        Pack::open(file, self.cluster_key, pack, self.own)
    }

    /// The pack of `step`, once it is seen to hold the piece `plan` was made with: the file may be
    /// another one by now.
    fn open_step(&self, plan: &Plan, step: &Step) -> eyre::Result<Pack<BufReader<Stops<'_>>>> {
        let pack = self.open(&step.pack)?;
        let row = pack.row(step.number)?;
        let same =
            row.of == plan.copy.manifest.of && row.pieces.get(step.piece) == Some(&step.what);
        eyre::ensure!(same, "it is not the file it was when the build began");
        Ok(pack)
    }

    fn rows_of(&self, pack: &str, rows: &mut Vec<RowAt>, not: &mut Unreads) -> eyre::Result<()> {
        let read = self.open(pack)?;
        for number in 0..read.apps() {
            if read.named(number).is_none_or(|of| of.app != self.app) {
                continue;
            }
            match read.row(number) {
                Ok(row) => rows.push(RowAt {
                    pack: pack.to_owned(),
                    number,
                    minute: read.head.minute,
                    node: read.head.node,
                    merod: read.head.merod.clone(),
                    row: row.clone(),
                }),
                Err(e) => not.push(unread(format!("{PIECES}/{pack}"), &e)),
            }
        }
        Ok(())
    }

    /// Replays `plan` and answers the name and hash of the backup written at its end.
    fn replay(&self, plan: &Plan, memory: MemoryBudget) -> Result<(String, String), Failed> {
        let from = &plan.copy.manifest;
        let copy = (self.find_copy(&plan.copy.name)).map_err(|e| Failed::Copy(e.into()))?;
        std::fs::create_dir_all(self.to).map_err(eyre::Report::from)?;
        let scratch = Scratch(self.to.join(scratch_of(self.app)));
        if scratch.0.exists() {
            // Of a build this node did not live to end: only one runs at a time.
            std::fs::remove_dir_all(&scratch.0).map_err(eyre::Report::from)?;
        }
        let machine = AppMachine::new(self.app.to_owned());
        let mut replay = Replay::new(&scratch.0, self.cluster_key, from.of.group, machine, memory)?;
        let file = self.read(&copy.path).map_err(|e| Failed::Copy(e.into()))?;
        copy.load_into(&mut replay, self.cluster_key, file)
            .map_err(|e| match e {
                ReplayError::Given(e) => Failed::Copy(e),
                ReplayError::Store(e) => BuildError::from(e).into(),
            })?;

        let mut way = Way::of(plan, self.others(plan));
        let mut written = None;
        let followed = self.follow(plan, &mut replay, &mut way, &mut written);
        match followed {
            // An error of this node is no fault of a file.
            Err(Stop::Build(e)) if !matches!(e, BuildError::NotTheState { .. }) => {
                return Err(e.into())
            }
            // What else is wrong may come of the same packs.
            _ if !way.wrong.is_empty() => {
                return Err(Failed::Packs {
                    packs: way.wrong,
                    settled: way.settled,
                })
            }
            Err(Stop::Build(BuildError::NotTheState { index, what, .. })) => {
                let e = BuildError::NotTheState {
                    index,
                    what,
                    others: way.others,
                    unread: Unreads::default(),
                };
                return Err(if way.settled.is_some() {
                    e.into()
                } else {
                    Failed::Differs(e)
                });
            }
            _ => {}
        }
        // Only now is it known to be good: until here it lay beside the replay's own files.
        let (index, id, file) = written.ok_or_else(|| eyre::eyre!("no state was written"))?;
        let manifest = Manifest {
            format: FORMAT,
            merod: self.own.to_owned(),
            release: self.release.to_owned(),
            app: self.app.to_owned(),
            group: from.of.group,
            index,
            snapshot_id: id.clone(),
            sha256: String::new(),
            written_at: plan.minute.saturating_mul(60),
            node: self.node,
        };
        let stored = if plan.proven {
            stored_id(self.app, &id)
        } else {
            unproven_id(self.app, &id)
        };
        let name = file_name(index, from.of.group, &stored);
        self.go_on()?;
        // Beside the replay's files too, so that nothing is left of one cut short.
        let done = scratch.0.join("built");
        let _new = write_as(&done, self.cluster_key, &file, &manifest, stored)?;
        let sha256 = file_sha256(&done.join(self.app).join(&name))?;
        move_backup(&done.join(self.app), &self.to.join(self.app), &name)?;
        Ok((name, sha256))
    }

    /// Replays the steps of `plan` as far as there is something to compare.
    fn follow(
        &self,
        plan: &Plan,
        replay: &mut Replay<AppMachine>,
        way: &mut Way,
        written: &mut Option<(u64, String, calimero_log::SnapshotLease)>,
    ) -> Result<(), Stop> {
        way.check(replay)?;
        self.write_at_end(plan, replay, written)?;
        for step in &plan.steps {
            if way.is_done() {
                break;
            }
            self.replay_step(plan, step, replay, way, |replay| {
                self.write_at_end(plan, replay, written)
            })?;
        }
        match way.next() {
            Some(index) => Err(not_the_state(index, "the entries end before it").into()),
            None => Ok(()),
        }
    }

    /// Writes the state once the replay stands at the plan's end.
    fn write_at_end(
        &self,
        plan: &Plan,
        replay: &mut Replay<AppMachine>,
        written: &mut Option<(u64, String, calimero_log::SnapshotLease)>,
    ) -> Result<(), BuildError> {
        let (at, _) = replay.stands_at()?;
        if at.is_none_or(|at| at.index != plan.end.index) || written.is_some() {
            return Ok(());
        }
        if at != Some(plan.end) {
            return Err(not_the_state(plan.end.index, "another entry stands there"));
        }
        self.go_on()?;
        *written = Some(replay.write()?);
        Ok(())
    }

    /// Replays a piece, stopping wherever `way` has something to compare.
    fn replay_step(
        &self,
        plan: &Plan,
        step: &Step,
        replay: &mut Replay<AppMachine>,
        way: &mut Way,
        mut stopped: impl FnMut(&mut Replay<AppMachine>) -> Result<(), BuildError>,
    ) -> Result<(), Stop> {
        if let Some(digest) = step.what.end.digest_before {
            let (at, own) = replay.stands_at()?;
            if at == step.what.before && own != digest {
                let index = at.map_or(0, |at| at.index);
                way.differs(&step.pack, index, "its piece began from another state");
            }
        }
        let mut pack = match self.open_step(plan, step) {
            Ok(pack) => pack,
            Err(e) => return Err(way.unreadable(&step.pack, &e)),
        };
        let mut failed: Result<(), Stop> = Ok(());
        let mut own = BTreeMap::new();
        let read = pack.piece(step.number, step.piece, |content| {
            match content {
                Content::Entries(mut entries) => {
                    while !entries.is_empty() && failed.is_ok() && !way.is_done() {
                        let rest = way.split(&mut entries);
                        let applied = replay.apply(entries).map_err(|e| match e {
                            ReplayError::Given(e) => {
                                way.disagrees(
                                    &step.pack,
                                    step.what.first.index,
                                    format!("its entries do not apply: {e:#}"),
                                );
                                Stop::Pack
                            }
                            ReplayError::Store(e) => BuildError::from(e).into(),
                        });
                        entries = rest;
                        failed = applied.and_then(|()| {
                            let recorded = replay.take_recorded()?;
                            own.extend(recorded.iter().map(|d| (d.index, d.digest)));
                            way.check(replay)?;
                            Ok(stopped(replay)?)
                        });
                    }
                }
                // After the entries, and so of some past the last one replayed too.
                Content::Digests(said) => {
                    let differs = |d: &&DigestAt| own.get(&d.index).is_some_and(|o| *o != d.digest);
                    if let Some(d) = said.iter().find(differs) {
                        way.differs(&step.pack, d.index, BY_WRITER);
                    }
                }
                Content::Added(_) | Content::Removed(_) => {}
            }
            eyre::ensure!(failed.is_ok(), "the replay has ended");
            Ok(())
        });
        failed?;
        read.map_err(|e| way.unreadable(&step.pack, &e))
    }
}

/// The digests to find on the way.
struct Way {
    /// By index, and the pack each is of; `None`: the replicas agreed on it.
    said: BTreeMap<u64, Vec<(StateDigest, Option<String>)>>,
    /// The packs that are not good, as far as the replay went.
    wrong: BTreeMap<String, Wrong>,
    /// The entry the copy is proven at, and the same once the replay found that proof's state there.
    proven_at: Option<u64>,
    settled: Option<u64>,
    /// What to say with a state that differs: see [`Build::others`].
    others: String,
}

const BY_REPLICAS: &str = "the replicas agreed on another state";
const BY_WRITER: &str = "the node that wrote it had another state";

impl Way {
    fn of(plan: &Plan, others: String) -> Self {
        let mut all = BTreeMap::<u64, Vec<_>>::new();
        let to = (plan.checks.last()).map_or(plan.end.index, |d| d.index.max(plan.end.index));
        for d in &plan.checks {
            all.entry(d.index).or_default().push((d.digest, None));
        }
        for step in &plan.steps {
            let what = &step.what;
            if what.last.index <= to {
                let of = (what.end.digest, Some(step.pack.clone()));
                all.entry(what.last.index).or_default().push(of);
            }
        }
        // Where no proof is of the end or after it, a piece that goes on past it has the next digest
        // its writer recorded, or that of its own end.
        let past = plan.steps.last().map(|s| (&s.pack, &s.what));
        let past = past.filter(|(_, what)| to == plan.end.index && what.last.index > to);
        let judged = plan.checks.last().is_some_and(|d| d.index == to);
        if let Some((pack, what)) = past.filter(|_| !judged) {
            let next = (to + 1).next_multiple_of(DIGEST_EVERY);
            let there = all.entry(next.min(what.last.index)).or_default();
            if next >= what.last.index {
                there.push((what.end.digest, Some(pack.clone())));
            }
        }
        // The replay stops at the end wanted, whether or not a digest is known there.
        let said = plan.at_end.iter();
        let said = said.map(|(pack, d)| (*d, Some(pack.clone())));
        all.entry(plan.end.index).or_default().extend(said);
        Self {
            said: all,
            wrong: BTreeMap::new(),
            proven_at: plan.proven_at,
            settled: None,
            others,
        }
    }

    /// The writer of `pack` had another state at `index`. The replay goes on, to find all such.
    fn differs(&mut self, pack: &str, index: u64, what: &'static str) {
        self.disagrees(
            pack,
            index,
            format!("at entry {index}, {what}{}", self.others),
        );
    }

    fn disagrees(&mut self, pack: &str, from: u64, why: String) {
        let first = self.wrong.entry(pack.to_owned()).or_insert(Wrong {
            why,
            unreadable: false,
            from,
        });
        first.from = first.from.min(from);
    }

    fn unreadable(&mut self, pack: &str, why: &eyre::Report) -> Stop {
        let _differs = (self.wrong).insert(pack.to_owned(), Wrong::unreadable(why));
        Stop::Pack
    }

    fn next(&self) -> Option<u64> {
        self.said.keys().next().copied()
    }

    fn is_done(&self) -> bool {
        self.said.is_empty()
    }

    /// Leaves in `entries` those up to the next index to stop at, and answers the rest.
    fn split(&self, entries: &mut Vec<Entry>) -> Vec<Entry> {
        let next = self.next().unwrap_or(u64::MAX);
        let up_to = entries.partition_point(|e| e.log_id.index <= next);
        entries.split_off(up_to)
    }

    /// Compares the state `replay` stands at with all that was said of it there.
    fn check(&mut self, replay: &Replay<AppMachine>) -> Result<(), BuildError> {
        let (at, digest) = replay.stands_at()?;
        let Some(index) = at.map(|at| at.index) else {
            return Ok(());
        };
        while let Some(here) = self.said.first_entry().filter(|e| *e.key() <= index) {
            let (said_at, said) = here.remove_entry();
            if said_at < index {
                return Err(not_the_state(said_at, "the replay did not stop there"));
            }
            for (_, by) in said.iter().filter(|(said, _)| *said != digest) {
                match by {
                    None => return Err(not_the_state(index, BY_REPLICAS)),
                    Some(pack) => self.differs(pack, index, BY_WRITER),
                }
            }
            self.settled = self.settled.or(self.proven_at.filter(|at| *at == index));
        }
        Ok(())
    }
}
