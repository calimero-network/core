//! A pack: the log entries one node's apps applied since its last pack, one piece for each app that
//! has any, and a table that names every app it writes for.
//!
//! The file is a [`calimero_log::sealed_file`]: the pieces one after another, then the table, which
//! is read first. A pack is authentic once its table opened, a piece once it was read to its end.
//!
//! Spec: [Pieces](https://calimero-network.github.io/core/protocol/operator/#pieces)

use std::collections::BTreeSet;
use std::io::{Read, Seek, Write};

use calimero_log::sealed_file::{
    damaged, list_items, FileError, Frame, FrameAt, FrameSink, FrameSource, ListFrames,
};
use calimero_log::types::{command_of, Entry, LogId};
use calimero_log::{DigestAt, NodeId, StateDigest};
use ring::rand::SecureRandom as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::check_release;
use crate::component::ComponentCmd;
pub use crate::node::proof::Proof;

/// How a pack's name ends.
pub(super) const PACK_SUFFIX: &str = ".pack";
/// Raised by a change an older reader must not pass over that [`Head::needed_to_read`] cannot say.
pub const PACK_FORMAT: u32 = 1;
const PACK: u8 = 2; // the kind of file
const ENTRIES: u8 = 2;
const PARTS_ADDED: u8 = 3;
const PARTS_REMOVED: u8 = 4;
const DIGESTS: u8 = 5;
const TABLE: u8 = 6;
// Every reader of this format refuses more than these: larger ones need another format number.
/// An entry is never split, and its command alone is up to [`calimero_log::MAX_ENTRY_BYTES`].
const MAX_FRAME_BYTES: u32 = 4 << 20;
const MAX_TABLE_BYTES: usize = 16 << 20;
/// Room for the last app a table takes and for its [`Head`].
const TABLE_SPARE: usize = 64 << 10;
const MAX_APPS: usize = 65_536;
const MAX_PIECES: usize = 65_536;
/// What a pack, a full copy or its proof may need its reader to know, beyond its format.
const KNOWN: [&str; 0] = [];

/// The hash that names a part (a segment) of a file.
pub type PartHash = [u8; 32];

/// Which history of an app: its log's group, in the founding of the cluster it ran in.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    pub app: String,
    pub group: u64,
    pub founding: String,
}

impl Proof {
    /// Whether it names voters at all: one set, or the two of a change.
    pub(super) fn names_voters(&self) -> bool {
        matches!(self.voters.len(), 1 | 2) && self.voters.iter().all(|v| !v.is_empty())
    }
}

/// What the table says of a piece.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Piece {
    /// Where its first frame is, and how many it has.
    offset: u64,
    position: u64,
    frames: u64,
    pub entries: u64,
    /// The entry before its first: what it goes on from. `None` at the start of a log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<LogId>,
    pub first: LogId,
    pub last: LogId,
    /// The added parts are all the state lists at `last`, not only those new since the piece before by
    /// the same node. Some it listed shortly before or after may be among them, and none is missing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole_parts: bool,
    pub end: End,
}

/// Where a piece leaves the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct End {
    /// The state's digest before the first entry, when the writer knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest_before: Option<StateDigest>,
    pub digest: StateDigest,
    pub digest_version: u32,
    pub state_bytes: u64,
    pub state_rows: u64,
    /// When the last entry was applied, Unix seconds, and whether that is a guess: as in [`Row`].
    pub at: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guessed: bool,
}

/// How the last attempt to prove an app's state ended, when the row was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Proving {
    /// [`Row::proof`] is of it.
    Proven,
    /// Too few voters confirmed a state, or it is not known whether an earlier difference stands.
    NotYet,
    /// The voters have different states, or a difference between them is still open.
    Differ,
}

/// What is known of the differences between an app's replicas, by root's log and the writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Doubt {
    /// The lowest index there was one at.
    pub from: u64,
    /// The operator's last decision, by the time root's log gives it: each later one has a later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<u64>,
    /// Whether one waits for a decision.
    pub open: bool,
}

impl Doubt {
    /// Whether `proof` says nothing any more: the difference is open, or it was decided since.
    pub fn voids(&self, proof: &Proof) -> bool {
        self.voids_at(proof.at.index, proof.decided_at)
    }

    /// [`Self::voids`] a proof of entry `index` that counts after the decision of `decided_at`.
    pub(crate) fn voids_at(&self, index: u64, decided_at: Option<u64>) -> bool {
        index >= self.from && (self.open || decided_at < self.decided_at)
    }

    /// What this and `other`, of the same log, say together.
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        let (decided_at, open) = (self.decided_at, self.open).max((other.decided_at, other.open));
        Self {
            from: self.from.min(other.from),
            decided_at,
            open,
        }
    }
}

/// What the table says of an app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    /// One row for each history, whatever a release adds.
    pub of: History,
    /// The last entry known to be committed when the pack was written, and whether nothing was
    /// after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed: Option<LogId>,
    /// Only once a majority confirmed it: a node cut off from the others may not know of more.
    pub complete: bool,
    /// When the writer's replica applied the last entry it has, by the writer's clock, Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// The writer does not know that time, as after a start: `at` was taken once it had read the
    /// entry, so it is too late, never too early.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guessed: bool,
    /// Up to when nothing came after `committed`, by the same clock: taken before the writer asked
    /// for the log's end, so it may be before `at`. Only a complete row has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<u64>,
    pub proving: Proving,
    /// The newest state of it that is proven, of this pack's piece or of one before: an app that
    /// went idle is proven later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Proof>,
    /// What stands against its proofs, of this pack or another; the latest holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doubt: Option<Doubt>,
    /// What a reader has to know to read this row and its pieces. It refuses those, and reads the
    /// others'. A row is decoded before these are looked at: a field that changes its type needs
    /// [`Head::needed_to_read`] instead, or another [`PACK_FORMAT`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needed_to_read: Vec<String>,
    pub pieces: Vec<Piece>,
}

/// The first item of the table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Head {
    /// The minute it was written for, in Unix minutes, and by whom: as in the file's name.
    pub minute: u64,
    pub node: NodeId,
    /// The `merod` version that wrote it: an older one does not read it.
    pub merod: String,
    /// What a reader has to know to read this pack: it refuses a name it does not.
    #[serde(default)]
    pub needed_to_read: Vec<String>,
    apps: u64,
}

/// A name for a new pack: `{minute}.{node}.{random}.pack`. A table is bound to its file's name, so
/// no name is ever used again: a node may write several packs for one minute, as after a restart.
pub fn new_name(minute: u64, node: NodeId) -> eyre::Result<String> {
    let mut random = [0_u8; 8];
    (ring::rand::SystemRandom::new().fill(&mut random))
        .map_err(|_| eyre::eyre!("no random bytes for a pack's name"))?;
    Ok(name_of(minute, node, &hex::encode(random)))
}

fn name_of(minute: u64, node: NodeId, random: &str) -> String {
    format!("{minute}.{node}.{random}{PACK_SUFFIX}")
}

/// The minute and the node a pack's name says; `None`: `name` is not one [`new_name`] gives.
pub(crate) fn parse_name(name: &str) -> Option<(u64, NodeId)> {
    let mut parts = name.strip_suffix(PACK_SUFFIX)?.splitn(3, '.');
    let (minute, node, random) = (parts.next()?, parts.next()?, parts.next()?);
    let (minute, node) = (minute.parse().ok()?, node.parse().ok()?);
    let is_hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    let whole = random.len() == 16 && random.bytes().all(is_hex);
    (whole && name_of(minute, node, random) == name).then_some((minute, node))
}

/// The bytes a piece's frames are bound to. A part's length comes before it, so two never read alike.
fn of_piece(of: &History, number: u64, first: LogId) -> eyre::Result<Vec<u8>> {
    let first = calimero_cbor::to_vec(&first)?;
    let mut out = b"piece".to_vec();
    for part in [of.app.as_bytes(), of.founding.as_bytes(), &first] {
        out.extend_from_slice(&(part.len() as u64).to_be_bytes());
        out.extend_from_slice(part);
    }
    out.extend_from_slice(&of.group.to_be_bytes());
    out.extend_from_slice(&number.to_be_bytes());
    Ok(out)
}

fn of_table(name: &str) -> Vec<u8> {
    [b"table", name.as_bytes()].concat()
}

fn follows(before: Option<LogId>, next: LogId) -> bool {
    // Raft's first entry of a group, its first membership, has index 0.
    let index = before.map_or(Some(0), |b| b.index.checked_add(1));
    index == Some(next.index) && Some(next) > before
}

/// Refuses what this release does not know of `needed`.
pub(super) fn known(needed: &[String]) -> eyre::Result<()> {
    let unknown = needed.iter().find(|n| !KNOWN.contains(&n.as_str()));
    unknown.map_or(Ok(()), |n| Err(FileError::NeedsLater(n.clone()).into()))
}

/// Whether `last` is `committed` or before it. By order alone an entry of an older term would be,
/// at an index past it that was never committed.
fn is_committed(last: LogId, committed: Option<LogId>) -> bool {
    committed.is_some_and(|c| last == c || (last < c && last.index < c.index))
}

/// Whether what a row says of its log's end fits, for a piece that ends at `last`.
fn ends_well(committed: Option<LogId>, complete: bool, last: Option<LogId>) -> bool {
    (!complete || committed.is_some()) && last.is_none_or(|l| is_committed(l, committed))
}

/// Whether a row's times fit the rest of it, for a last piece whose end was applied at `piece`.
fn times_fit(
    complete: bool,
    (at, guessed, confirmed_at): (Option<u64>, bool, Option<u64>),
    piece: Option<&End>,
) -> bool {
    complete == confirmed_at.is_some()
        && (at.is_some() || (!complete && !guessed))
        && piece.is_none_or(|p| (Some(p.at), p.guessed) == (at, guessed))
}

/// Whether `proof` names voters, and is there when the state is said to be proven.
fn proof_fits(proving: Proving, proof: Option<&Proof>) -> bool {
    proof.map_or(proving != Proving::Proven, Proof::names_voters)
}

fn doubt_fits(proving: Proving, doubt: Option<Doubt>) -> bool {
    proving == Proving::Differ || !doubt.is_some_and(|d| d.open)
}

/// A pack being written. Its bytes are the caller's to sync and to name.
pub struct PackWriter<W> {
    out: FrameSink<W>,
    name: String,
    minute: u64,
    node: NodeId,
    merod: String,
    rows: Vec<Vec<u8>>,
    table_bytes: usize,
    named: BTreeSet<History>,
    pieces: u64,
    /// An app was not written to its end: the file may hold frames no row names.
    broken: bool,
}

impl<W: Write> PackWriter<W> {
    /// `name` is the one the file will have, from [`new_name`]: its table opens under no other.
    pub fn new(
        out: W,
        cluster_key: &[u8; 32],
        name: &str,
        minute: u64,
        node: NodeId,
        merod: &str,
    ) -> eyre::Result<Self> {
        eyre::ensure!(
            parse_name(name) == Some((minute, node)),
            "a pack is written under a name of its own"
        );
        Ok(Self {
            out: FrameSink::new(out, cluster_key, (PACK_FORMAT, PACK), MAX_FRAME_BYTES)?,
            name: name.to_owned(),
            minute,
            node,
            merod: merod.to_owned(),
            rows: Vec::new(),
            table_bytes: 0,
            named: BTreeSet::new(),
            pieces: 0,
            broken: false,
        })
    }

    /// Whether no other app fits: the caller ends this pack and begins another.
    #[must_use]
    pub fn full(&self) -> bool {
        self.rows.len() >= MAX_APPS
            || self.pieces as usize >= MAX_PIECES
            || self.table_bytes > MAX_TABLE_BYTES - TABLE_SPARE
    }

    /// Names an app, with its piece unless it has none. After an error the pack cannot be finished:
    /// the caller begins another without that app.
    ///
    /// The apps lie in the file as they are named: a caller draws their order anew for each pack,
    /// or whoever sees the files could follow one app by its place.
    pub fn app(&mut self, row: RowOf<'_>) -> eyre::Result<()> {
        self.app_with(row, false)
    }

    /// [`Self::app`], but a piece that is `uncompressed` says nothing of its content by its size.
    pub fn app_with(&mut self, row: RowOf<'_>, uncompressed: bool) -> eyre::Result<()> {
        let whole = !std::mem::replace(&mut self.broken, true);
        eyre::ensure!(whole, "a pack goes on after an app that failed");
        self.add(row, uncompressed)?;
        self.broken = false;
        Ok(())
    }

    fn add(&mut self, row: RowOf<'_>, uncompressed: bool) -> eyre::Result<()> {
        let RowOf {
            of,
            committed,
            complete,
            at,
            guessed,
            confirmed_at,
            proving,
            proof,
            doubt,
            piece,
        } = row;
        eyre::ensure!(!self.full(), "a pack holds no more apps");
        eyre::ensure!(self.named.insert(of.clone()), "a pack names an app once");
        let pieces = match piece {
            Some(p) => vec![self.piece(&of, p, uncompressed)?],
            None => Vec::new(),
        };
        let last = pieces.last().map(|p| p.last);
        eyre::ensure!(
            ends_well(committed, complete, last),
            "an app's log does not end where it is said to"
        );
        eyre::ensure!(
            times_fit(
                complete,
                (at, guessed, confirmed_at),
                pieces.last().map(|p| &p.end)
            ),
            "an app's times do not fit its log"
        );
        eyre::ensure!(
            proof_fits(proving, proof.as_ref()),
            "a proof is missing or names no voters"
        );
        eyre::ensure!(
            doubt_fits(proving, doubt),
            "an app's replicas are not said to differ"
        );
        let row = calimero_cbor::to_vec(&Row {
            of,
            committed,
            complete,
            at,
            guessed,
            confirmed_at,
            proving,
            proof,
            doubt,
            needed_to_read: Vec::new(),
            pieces,
        })?;
        eyre::ensure!(row.len() < TABLE_SPARE / 2, "an app's names are too long");
        self.table_bytes += row.len() + 4;
        self.rows.push(row);
        Ok(())
    }

    fn piece(&mut self, of: &History, p: PieceOf<'_>, uncompressed: bool) -> eyre::Result<Piece> {
        let from = self.out.at();
        let mut entries = p.entries;
        let Some(head) = entries.next().transpose()? else {
            eyre::bail!("a piece has entries");
        };
        let first = head.log_id;
        let context = of_piece(of, self.pieces, first)?;
        let (mut last, mut count) = (p.before, 0);
        let mut list = ListFrames::default();
        let mut secret = false; // whether an entry not written yet holds one
        for entry in std::iter::once(Ok(head)).chain(entries) {
            let entry = entry?;
            eyre::ensure!(follows(last, entry.log_id), "a piece's entries have a hole");
            last = Some(entry.log_id);
            count += 1;
            secret |= command_of(&entry).is_some_and(ComponentCmd::sets_secret);
            if let Some(frame) = list.push(&calimero_cbor::to_vec(&entry)?)? {
                let whole = std::mem::take(&mut secret) || uncompressed;
                (self.out).frame_with(ENTRIES, &context, &frame, whole)?;
            }
        }
        if let Some(frame) = list.end() {
            (self.out).frame_with(ENTRIES, &context, &frame, secret || uncompressed)?;
        }
        eyre::ensure!(
            last == Some(p.last),
            "a piece ends elsewhere than it should"
        );
        eyre::ensure!(
            !p.whole_parts || p.removed.is_empty(),
            "a whole list of parts takes none away"
        );
        self.list(PARTS_ADDED, &context, p.added.iter().map(|h| h.to_vec()))?;
        self.list(
            PARTS_REMOVED,
            &context,
            p.removed.iter().map(|h| h.to_vec()),
        )?;
        let digests = p.digests.iter().map(|d| {
            let mut item = d.index.to_be_bytes().to_vec();
            item.extend_from_slice(&d.digest.to_bytes());
            item
        });
        self.list(DIGESTS, &context, digests)?;
        self.pieces += 1;
        Ok(Piece {
            offset: from.offset,
            position: from.position,
            frames: self.out.at().position - from.position,
            entries: count,
            before: p.before,
            first,
            last: p.last,
            whole_parts: p.whole_parts,
            end: p.end,
        })
    }

    fn list(
        &mut self,
        kind: u8,
        context: &[u8],
        items: impl Iterator<Item = Vec<u8>>,
    ) -> eyre::Result<()> {
        let mut list = ListFrames::default();
        for item in items {
            if let Some(frame) = list.push(&item)? {
                self.out.frame(kind, context, &frame)?;
            }
        }
        if let Some(frame) = list.end() {
            self.out.frame(kind, context, &frame)?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> eyre::Result<W> {
        eyre::ensure!(!self.broken, "a pack ends after an app that failed");
        let head = Head {
            minute: self.minute,
            node: self.node,
            merod: self.merod.clone(),
            needed_to_read: Vec::new(),
            apps: self.rows.len() as u64,
        };
        let head = calimero_cbor::to_vec(&head)?;
        let items = std::iter::once(head).chain(std::mem::take(&mut self.rows));
        let (context, at) = (of_table(&self.name), self.out.at());
        self.list(TABLE, &context, items)?;
        self.out.finish(&context, Some(at))
    }
}

/// An app to name, as [`Row`] has it.
pub struct RowOf<'a> {
    pub of: History,
    pub committed: Option<LogId>,
    pub complete: bool,
    pub at: Option<u64>,
    pub guessed: bool,
    pub confirmed_at: Option<u64>,
    pub proving: Proving,
    pub proof: Option<Proof>,
    pub doubt: Option<Doubt>,
    pub piece: Option<PieceOf<'a>>,
}

/// A piece to write.
pub struct PieceOf<'a> {
    pub before: Option<LogId>,
    /// The last of `entries`: a log read that ends sooner is an error, not a shorter piece.
    pub last: LogId,
    pub entries: Box<dyn Iterator<Item = eyre::Result<Entry>> + 'a>,
    /// The parts of files the app lists since, and those it lists no more.
    pub added: &'a [PartHash],
    pub removed: &'a [PartHash],
    /// As in [`Piece`].
    pub whole_parts: bool,
    /// The writer's digests at the indexes other replicas know too.
    pub digests: &'a [DigestAt],
    pub end: End,
}

/// A pack being read: its table was opened and says nothing that contradicts itself.
pub struct Pack<R> {
    from: FrameSource<R>,
    pub head: Head,
    rows: Vec<Row>,
    /// Where its table begins, after the last piece.
    table_at: u64,
}

fn read<T: DeserializeOwned>(item: &[u8]) -> eyre::Result<T> {
    calimero_cbor::from_slice(item).map_err(|e| damaged(format!("a pack does not read: {e}")))
}

impl<R: Read + Seek> Pack<R> {
    /// The pack the file `name` is, for a node that runs `own`. One a newer `merod` wrote is
    /// [`super::BackupError::NewerRelease`], whatever else this release would find wrong with it.
    pub fn open(from: R, cluster_key: &[u8; 32], name: &str, own: &str) -> eyre::Result<Self> {
        let mut from = FrameSource::open(from, cluster_key, PACK_FORMAT, MAX_FRAME_BYTES)?;
        eyre::ensure!(
            from.header().kind == PACK,
            damaged("a backup file, but not a pack")
        );
        let pieces_from = from.at();
        from.go_to_table()?;
        let table_at = from.at();
        let context = of_table(name);
        let (mut head, mut rows, mut bytes) = (None::<Head>, Vec::new(), 0);
        while let Frame::Of(kind, plain) = from.next(&context)? {
            bytes += plain.len();
            eyre::ensure!(
                bytes <= MAX_TABLE_BYTES,
                damaged("a pack's table is too large")
            );
            if kind != TABLE {
                continue;
            }
            for item in list_items(&plain)? {
                if head.is_some() {
                    eyre::ensure!(rows.len() < MAX_APPS, damaged("a pack names too many apps"));
                    rows.push(read::<Row>(item)?);
                    continue;
                }
                let first: Head = read(item)?;
                check_release(name, &first.merod, own)?;
                known(&first.needed_to_read)?;
                head = Some(first);
            }
        }
        let head = head.ok_or_else(|| damaged("a pack has no table"))?;
        eyre::ensure!(
            parse_name(name) == Some((head.minute, head.node)),
            damaged("a pack under a name that is not a pack's")
        );
        eyre::ensure!(
            head.apps == rows.len() as u64,
            damaged("a pack's table is not whole")
        );
        check(&rows, pieces_from, table_at)?;
        Ok(Self {
            from,
            head,
            rows,
            table_at: table_at.offset,
        })
    }

    /// How many apps it names.
    #[must_use]
    pub fn apps(&self) -> usize {
        self.rows.len()
    }

    /// How many bytes of the file the pieces of row `n` take.
    #[must_use]
    pub fn piece_bytes(&self, n: usize) -> u64 {
        let first = |n: usize| {
            let mut rest = self.rows.iter().skip(n).flat_map(|r| &r.pieces);
            rest.next().map_or(self.table_at, |p| p.offset)
        };
        first(n + 1).saturating_sub(first(n))
    }

    /// Which app row `n` is of, whether or not this release can read the rest.
    #[must_use]
    pub fn named(&self, n: usize) -> Option<&History> {
        self.rows.get(n).map(|r| &r.of)
    }

    /// What it says of app `n`: [`FileError::NeedsLater`] when this release cannot tell what that
    /// means, for an idle app too.
    pub fn row(&self, n: usize) -> eyre::Result<&Row> {
        let row = (self.rows.get(n)).ok_or_else(|| eyre::eyre!("no such app"))?;
        known(&row.needed_to_read)?;
        Ok(row)
    }

    /// Reads piece `number` of `row` to its end, a frame at a time. What `each` was given is
    /// proven whole only once this answers.
    pub fn piece(
        &mut self,
        row: usize,
        number: usize,
        mut each: impl FnMut(Content) -> eyre::Result<()>,
    ) -> eyre::Result<()> {
        let before: usize = self.rows.iter().take(row).map(|r| r.pieces.len()).sum();
        let of = self.row(row)?;
        let piece = (of.pieces.get(number).cloned()).ok_or_else(|| eyre::eyre!("no such piece"))?;
        let context = of_piece(&of.of, (before + number) as u64, piece.first)?;
        self.from.go_to(FrameAt {
            offset: piece.offset,
            position: piece.position,
        })?;
        let (mut last, mut entries) = (piece.before, 0);
        for _ in 0..piece.frames {
            let Frame::Of(kind, plain) = self.from.next(&context)? else {
                eyre::bail!(damaged("a pack ends inside a piece"));
            };
            match kind {
                ENTRIES => {
                    let mut out = Vec::new();
                    for item in list_items(&plain)? {
                        let entry: Entry = read(item)?;
                        eyre::ensure!(
                            follows(last, entry.log_id),
                            damaged("a piece's entries have a hole")
                        );
                        last = Some(entry.log_id);
                        out.push(entry);
                    }
                    entries += out.len() as u64;
                    each(Content::Entries(out))?;
                }
                PARTS_ADDED => each(Content::Added(parts(&plain)?))?,
                PARTS_REMOVED => each(Content::Removed(parts(&plain)?))?,
                DIGESTS => each(Content::Digests(digests(&plain)?))?,
                // Of a later release, which would have named it if it mattered.
                _ => {}
            }
        }
        eyre::ensure!(
            last == Some(piece.last) && entries == piece.entries,
            damaged("a piece is not the one its table names")
        );
        Ok(())
    }
}

/// What a frame of a piece holds.
#[derive(Debug, PartialEq)]
pub enum Content {
    Entries(Vec<Entry>),
    Added(Vec<PartHash>),
    Removed(Vec<PartHash>),
    Digests(Vec<DigestAt>),
}

fn parts(frame: &[u8]) -> eyre::Result<Vec<PartHash>> {
    let part = |i: &[u8]| {
        i.try_into()
            .map_err(|_| damaged("a part's name is not one"))
    };
    list_items(frame)?.into_iter().map(part).collect()
}

fn digests(frame: &[u8]) -> eyre::Result<Vec<DigestAt>> {
    let digest = |i: &[u8]| {
        let (index, digest) = (i.split_first_chunk::<8>())
            .filter(|(_, d)| d.len() == 32)
            .ok_or_else(|| damaged("a digest in a pack is not one"))?;
        Ok(DigestAt {
            index: u64::from_be_bytes(*index),
            digest: StateDigest::from_bytes(digest),
        })
    };
    list_items(frame)?.into_iter().map(digest).collect()
}

/// Whether the pieces `rows` name fill the file from `from` to the table at `to`, in order. Of a
/// row that needs a later release only that is asked, and that its app has no other: the rest may
/// mean something else.
fn check(rows: &[Row], from: FrameAt, to: FrameAt) -> eyre::Result<()> {
    let bad = |why: &str| damaged(format!("a pack's table contradicts itself: {why}"));
    let pieces = || rows.iter().flat_map(|r| &r.pieces);
    eyre::ensure!(pieces().count() <= MAX_PIECES, bad("too many pieces"));
    let apps: BTreeSet<&History> = rows.iter().map(|r| &r.of).collect();
    eyre::ensure!(apps.len() == rows.len(), bad("an app twice"));
    for r in rows.iter().filter(|r| known(&r.needed_to_read).is_ok()) {
        eyre::ensure!(
            proof_fits(r.proving, r.proof.as_ref()),
            bad("a proof that is missing or without voters")
        );
        eyre::ensure!(
            doubt_fits(r.proving, r.doubt),
            bad("an open difference between replicas that do not differ")
        );
        let last = r.pieces.last().map(|p| p.last);
        eyre::ensure!(
            ends_well(r.committed, r.complete, last),
            bad("the end of a log")
        );
        let piece = r.pieces.last().map(|p| &p.end);
        eyre::ensure!(
            times_fit(r.complete, (r.at, r.guessed, r.confirmed_at), piece),
            bad("the times of a log")
        );
        let joined = |two: &[Piece]| two[1].before == Some(two[0].last);
        eyre::ensure!(
            r.pieces.windows(2).all(joined),
            bad("pieces that do not join")
        );
        for p in &r.pieces {
            let length =
                p.entries > 0 && p.last.index.checked_sub(p.entries - 1) == Some(p.first.index);
            eyre::ensure!(
                length && follows(p.before, p.first),
                bad("a piece's entries")
            );
        }
    }
    let first = pieces().next().map_or(to, |p| FrameAt {
        offset: p.offset,
        position: p.position,
    });
    eyre::ensure!(first == from, bad("frames no piece has"));
    // The offset of a later piece needs no check: at another one its frames do not open.
    let mut at = from.position;
    for p in pieces() {
        eyre::ensure!(p.position == at, bad("a piece's frames"));
        at = (at.checked_add(p.frames)).ok_or_else(|| bad("a piece's frames"))?;
    }
    eyre::ensure!(at == to.position, bad("a piece's frames"));
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
