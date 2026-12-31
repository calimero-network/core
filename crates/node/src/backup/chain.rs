//! Which full copy and which pieces bring an app back to a minute, and whether they may.
//!
//! Each file is authentic by itself; this judges whether they belong together. It reads no file:
//! what replaying finds (the digest, the entry at the end) is checked against [`Plan`] there.
//!
//! Spec: [The state of a minute](https://calimero-network.github.io/core/protocol/operator/#the-state-of-a-minute)

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};
use std::ops::RangeInclusive;

use calimero_log::types::LogId;
use calimero_log::{DigestAt, NodeId, StateDigest};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::build::PIECES;
use super::copy::CopyManifest;
use super::pack::{Doubt, History, Piece, Proof, Proving, Row, PACK_SUFFIX};
use crate::node::pieces::ALL_APPS_EVERY;
use crate::node::proof::majority;

/// How far a copy's proof may stand after it: replicas record a digest every 16 entries.
const PROOF_WITHIN: u64 = calimero_log::digest::DIGEST_EVERY;
/// How many minutes on each side are tried for the nearest that can be had: two weeks of them.
const NEAR_TRIED: usize = 14 * 24 * 60;
/// How much of the time up to a minute's end may be unaccounted for, in seconds: that of the pack of
/// the minute itself, and of one before it.
const MAY_LACK: u64 = 120;
/// How far apart the clocks of two nodes may be, in seconds. Within it the later of two times of an
/// entry counts, so that a state is rather older than asked, and never newer.
const CLOCKS: u64 = 60;

/// A full copy at hand.
#[derive(Clone, Debug)]
pub struct CopyAt {
    pub name: String,
    pub manifest: CopyManifest,
    pub proof: Option<Proof>,
}

/// An app's row in a pack at hand: the pack's name, the row's number in it, and its minute.
#[derive(Clone, Debug)]
pub struct RowAt {
    pub pack: String,
    pub number: usize,
    pub minute: u64,
    pub node: NodeId,
    /// The release that wrote the pack.
    pub merod: String,
    pub row: Row,
}

/// A piece to replay: the `piece`th of row `number` of `pack`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub pack: String,
    pub number: usize,
    pub piece: usize,
    pub merod: String,
    pub what: Piece,
}

/// How to bring an app back to `minute`.
#[derive(Clone, Debug)]
pub struct Plan {
    pub minute: u64,
    pub copy: CopyAt,
    /// In order, each going on where the one before ended, or before that.
    pub steps: Vec<Step>,
    /// The last entry of the minute: the state to give back is the one after exactly this.
    pub end: LogId,
    /// Every digest a majority agreed on that the replay passes, by index. It goes on past `end`
    /// to the last of them, and has to find each.
    pub checks: Vec<DigestAt>,
    /// Whether they prove the state at `end`; if not, the caller accepted that.
    pub proven: bool,
    /// Why it is not proven, if it is not.
    pub not_proven: Option<Unproven>,
    /// The entry, up to `end`, at which they prove the copy it starts from.
    pub proven_at: Option<u64>,
    /// What every pack at hand with a piece that ends at `end` says the state is there.
    pub at_end: Vec<(String, StateDigest)>,
    /// When the entry at `end` was applied, Unix seconds: the latest a file at hand says.
    pub end_at: u64,
    /// Up to when the state holds every entry, Unix seconds: at most the end of the minute.
    pub as_of: u64,
    /// The last entry known to have come before the end of the minute, if that is after `end`.
    pub later: Option<u64>,
    /// The nodes whose packs of the minute are at hand and name the app.
    pub packs_of: BTreeSet<NodeId>,
    /// The voters named by the proof that `end` is judged by, if there is one.
    pub voters: BTreeSet<NodeId>,
    /// Whether anything at hand is of the log after `end` and no piece goes on from it: entries
    /// between are missing, and may be of this minute.
    pub hole_after: bool,
}

/// Why nothing proves a state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "camelCase")]
pub enum Unproven {
    #[error("too few replicas confirmed the state of that minute, and none is known to differ")]
    TooFew,
    #[error("the replicas are known to have had different states in that minute")]
    ReplicasDiffer,
    #[error("no pack at hand names the app's log, so whether its replicas differed is not known")]
    NoPack,
}

/// Why an app cannot be brought back to a minute from what is at hand.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("there is nothing to build from: no full copy and no pack of the app is at hand")]
    None,
    #[error("backups of the app from the foundings {0:?} are at hand: name one of them")]
    Foundings(BTreeSet<String>),
    #[error("no pack at hand says where the app's log ended in that minute; {0}{later}", later = .0.or_later())]
    NotNamed(Near),
    /// By the clock of the node that wrote it, which may be wrong.
    #[error(
        "{file} is of no later minute than {than} and knows of later entries, or of a newer log of \
         the app: the clock of one of them was wrong, or the app was restored; {near}"
    )]
    FurtherBefore {
        file: Box<str>,
        than: Box<str>,
        near: Near,
    },
    #[error("the app moved from one log to another around that minute; {0}")]
    BetweenGroups(Near),
    #[error("entries after index {after} are missing; {near}")]
    Gap { after: u64, near: Near },
    #[error("{why}; {near}")]
    NotProven { why: Unproven, near: Near },
    #[error(
        "the state's digest is taken as version {version}, and this release takes another; {near}"
    )]
    OtherDigestVersion { version: u32, near: Near },
    #[error("the backups contradict each other: {what}; {near}")]
    Contradiction { what: &'static str, near: Near },
}

impl Refusal {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::None => "BACKUP_NOT_FOUND",
            Self::Foundings(_) => "FOUNDING_NOT_CLEAR",
            Self::NotNamed(_) | Self::FurtherBefore { .. } => "MINUTE_NOT_BACKED_UP",
            Self::BetweenGroups(_) => "APP_BETWEEN_GROUPS",
            Self::Gap { .. } => "BACKUP_GAP",
            Self::NotProven { .. } => "NOT_PROVEN",
            Self::OtherDigestVersion { .. } => "OTHER_DIGEST_VERSION",
            Self::Contradiction { .. } => "BAD_BACKUP",
        }
    }

    /// The nearest minutes that can be had instead, where it looked for them.
    #[must_use]
    pub const fn nearest(&self) -> Option<Near> {
        match self {
            Self::None | Self::Foundings(_) => None,
            Self::NotNamed(near)
            | Self::BetweenGroups(near)
            | Self::NotProven { near, .. }
            | Self::FurtherBefore { near, .. }
            | Self::Gap { near, .. }
            | Self::OtherDigestVersion { near, .. }
            | Self::Contradiction { near, .. } => Some(*near),
        }
    }
}

/// The nearest minutes the app can be brought back to instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Near {
    pub before: Option<u64>,
    pub after: Option<u64>,
}

impl Near {
    /// What to do where only a pack still to come can say that the app was quiet.
    fn or_later(self) -> String {
        if self.before.is_none() || self.after.is_some() {
            return String::new();
        }
        format!(
            "; an app that writes nothing is named only every {ALL_APPS_EVERY} minutes: ask again \
             after that, or take the nearest minute before, the last state these files show"
        )
    }
}

impl std::fmt::Display for Near {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let one = |m: Option<u64>| m.map_or_else(|| "none".to_owned(), |m| m.to_string());
        let (before, after) = (one(self.before), one(self.after));
        write!(
            f,
            "the nearest minute before it is {before}, after it {after}"
        )
    }
}

/// What the caller asks for, and accepts.
#[derive(Clone, Debug, Default)]
pub struct Want {
    pub minute: u64,
    /// Needed when backups of more than one founding are at hand.
    pub founding: Option<String>,
    pub unproven: bool,
}

/// `a` is `b`, or before it in one log: by index and by order both.
fn up_to(a: LogId, b: LogId) -> bool {
    a == b || (a < b && a.index < b.index)
}

/// The latest word on each log: what the rows of packs `said` of it, and what is `known` beside them,
/// where a difference of a group counts for the later ones too. A log without an entry has none.
pub(crate) fn latest_doubts<'a>(
    said: impl Iterator<Item = (&'a History, Option<Doubt>)> + Clone,
    of_copies: impl Iterator<Item = &'a History>,
    known: &'a [(History, Option<Doubt>)],
) -> BTreeMap<History, Option<Doubt>> {
    let mut doubts = BTreeMap::<History, Option<Doubt>>::new();
    let mut logs: BTreeSet<&History> = said.clone().map(|(of, _)| of).collect();
    logs.extend(of_copies);
    let logs = &logs;
    let later = known.iter().flat_map(|(from, doubt)| {
        let came_from_it = |of: &&History| {
            (&of.app, &of.founding) == (&from.app, &from.founding) && of.group > from.group
        };
        let doubt = doubt.map(|d| Doubt { from: 0, ..d });
        let of = logs.iter().copied().filter(came_from_it);
        of.filter_map(move |of| Some((of, Some(doubt?))))
    });
    let known = known.iter().map(|(of, d)| (of, *d));
    for (of, doubt) in said.chain(known).chain(later) {
        let latest = doubts.entry(of.clone()).or_default();
        *latest = latest.map_or(doubt, |l| Some(doubt.map_or(l, |d| l.and(d))));
    }
    doubts
}

/// The backups of one app that are at hand.
pub struct Backups {
    copies: Vec<CopyAt>,
    rows: Vec<RowAt>,
    digest_version: u32,
    /// The packs whose pieces are left out.
    aside: BTreeSet<String>,
}

impl Backups {
    /// `known`: what is known of differences beside the rows, `None` for none, where one of a group
    /// counts for the later ones too, whose state came from it; the latest word on a
    /// log takes away the proofs that no longer count, and without any word none does.
    /// `digest_version`: the one this release takes.
    #[must_use]
    pub fn new(
        mut copies: Vec<CopyAt>,
        mut rows: Vec<RowAt>,
        known: &[(History, Option<Doubt>)],
        digest_version: u32,
    ) -> Self {
        let said = rows.iter().map(|r| (&r.row.of, r.row.doubt));
        let doubts = latest_doubts(said, copies.iter().map(|c| &c.manifest.of), known);
        let voided = |of: &History, proof: &mut Proof| {
            (doubts.get(of)).is_none_or(|latest| latest.is_some_and(|d| d.voids(proof)))
        };
        for c in &mut copies {
            let _voided = c.proof.take_if(|p| voided(&c.manifest.of, p));
        }
        for RowAt { row, .. } in &mut rows {
            if row.proof.take_if(|p| voided(&row.of, p)).is_some() {
                row.proving = Proving::Differ;
                row.doubt = doubts.get(&row.of).copied().flatten();
            }
        }
        Self {
            copies,
            rows,
            digest_version,
            aside: BTreeSet::new(),
        }
    }

    /// Leaves out the copy `name`. The pieces of `packs`, which were set aside for it, are taken
    /// again: they were compared with the wrong state.
    pub fn drop_copy(&mut self, name: &str, packs: &[String]) {
        self.copies.retain(|c| c.name != name);
        self.aside.retain(|p| !packs.contains(p));
    }

    /// Takes a copy that was left out again.
    pub fn put_back(&mut self, copy: CopyAt) {
        self.copies.push(copy);
    }

    /// The copies to leave out for a state at entry `end`, once `pack` is known to be wrong from
    /// entry `from` on: those of a state it says from there on, and its writer's own, back to the
    /// last one that is proven and on to the next. Not one whose proof stands up to `end`: a replay
    /// from it comes to that proof.
    pub fn as_wrong_as(&self, pack: &str, from: u64, end: u64) -> Vec<String> {
        let rows = self.rows.iter().filter(|r| r.pack == pack);
        let proven = |c: &CopyAt| self.proven_at(c) == Some(c.manifest.last.index);
        let doubtful = |c: &CopyAt| {
            let (m, at) = (&c.manifest, c.manifest.last.index);
            let mut of = rows.clone().filter(|r| r.row.of == m.of);
            let says_so = (of.clone().flat_map(|r| &r.row.pieces))
                .any(|p| p.last == m.last && p.end.digest == m.digest);
            let was_right = |o: &CopyAt| {
                let (by, index) = (&o.manifest, o.manifest.last.index);
                let between = (at < index && index < from) || (from <= index && index <= at);
                by.node == m.node && by.of == m.of && between && proven(o)
            };
            (at >= from && says_so)
                || (of.any(|r| r.node == m.node) && !self.copies.iter().any(was_right))
        };
        (self.copies.iter())
            .filter(|c| self.proven_at(c).is_none_or(|at| at > end) && doubtful(c))
            .map(|c| c.name.clone())
            .collect()
    }

    /// Leaves out the pieces of `pack`, whose writer had another state. What its rows say of where
    /// the log ended, and what the replicas agreed on, still counts.
    pub fn set_aside(&mut self, pack: &str) {
        let _new = self.aside.insert(pack.to_owned());
    }

    /// How to bring the app back to the minute wanted: to that one and no other. It looks no
    /// further once the node stops, and what it says then counts for nothing.
    pub fn plan(&self, want: &Want, stopping: &CancellationToken) -> Result<Plan, Refusal> {
        let of_all =
            (self.copies.iter().map(|c| &c.manifest.of)).chain(self.rows.iter().map(|r| &r.row.of));
        let all: BTreeSet<&str> = of_all.map(|h| h.founding.as_str()).collect();
        let founding = match (&want.founding, all.len()) {
            (_, 0) => return Err(Refusal::None),
            (Some(f), _) if all.contains(f.as_str()) => f.as_str(),
            (None, 1) => all.first().copied().unwrap_or_default(),
            _ => {
                let names = all.into_iter().map(str::to_owned).collect();
                return Err(Refusal::Foundings(names));
            }
        };
        let founded = Founded::new(self, founding, stopping);
        let found = founded.way_to(want.minute, want.unproven);
        found
            .map(|way| founded.plan(want.minute, &way))
            .map_err(|why| founded.near(want, why))
    }

    fn same_digest(&self, version: u32) -> Result<(), Refusal> {
        if version == self.digest_version {
            return Ok(());
        }
        Err(other_digest(version))
    }

    /// The index at which the copy itself is proven: its own, with its own digest, or where the
    /// next digest after it was recorded, which is then one of [`Plan::checks`].
    fn proven_at(&self, copy: &CopyAt) -> Option<u64> {
        let proof = copy.proof.as_ref();
        let proof = proof.filter(|p| p.digest_version == self.digest_version);
        proof.and_then(|p| proves(p, &copy.manifest))
    }
}

/// The index at which `proof` proves `copy`: its own, or where the next digest was recorded.
pub(crate) fn proves(proof: &Proof, copy: &CopyManifest) -> Option<u64> {
    let (at, last) = (proof.at.index, copy.last.index);
    let here = at == last && proof.at.digest == copy.digest;
    let after = at > last && at - last <= PROOF_WITHIN;
    let holds = (here || after) && majority(&proof.voters, &proof.agreed);
    holds.then_some(at)
}

/// A piece at hand: the `number`th of its row.
#[derive(Clone, Copy)]
struct PieceAt<'a> {
    row: &'a RowAt,
    number: usize,
    what: &'a Piece,
}

/// A copy, and every piece that goes on from it at hand.
struct Chain<'a> {
    copy: &'a CopyAt,
    proven_at: Option<u64>,
    pieces: Vec<PieceAt<'a>>,
    /// How many come before the first whose digests this release does not take, and their version.
    other_digest: Option<(usize, u32)>,
}

impl Chain<'_> {
    /// How many of its pieces reach `index`; `None`: they end before it.
    fn reach(&self, index: u64) -> Option<usize> {
        if self.copy.manifest.last.index >= index {
            return Some(0);
        }
        let before = (self.pieces).partition_point(|p| p.what.last.index < index);
        (before < self.pieces.len()).then_some(before + 1)
    }

    /// Where the first `pieces` of them leave the log.
    fn stands_at(&self, pieces: usize) -> LogId {
        let last = pieces.checked_sub(1).and_then(|n| self.pieces.get(n));
        last.map_or(self.copy.manifest.last, |p| p.what.last)
    }
}

/// What is at hand of one log.
#[derive(Default)]
struct Log<'a> {
    /// By their first entry's index.
    pieces: Vec<PieceAt<'a>>,
    /// For each piece, the one up to it that reaches furthest.
    furthest: Vec<PieceAt<'a>>,
    /// What a majority agreed on, by index, each once.
    proofs: Vec<DigestAt>,
    /// The indexes with two different proofs.
    doubled: Vec<u64>,
    /// The last entry anything at hand names.
    last: u64,
    /// The newest copy first.
    chains: Vec<Chain<'a>>,
}

impl<'a> Log<'a> {
    /// The piece that goes on from `at` and reaches furthest. One that begins sooner holds the
    /// entry `at` too: the replay sees whether it is the same one.
    fn next(&self, at: LogId) -> Option<PieceAt<'a>> {
        let up_to = (self.pieces).partition_point(|p| p.what.first.index <= at.index);
        let sooner = up_to.checked_sub(1).and_then(|n| self.furthest.get(n));
        let after = self.pieces.get(up_to..).unwrap_or_default().iter();
        let after = after
            .take_while(|p| p.what.first.index == at.index.saturating_add(1))
            .filter(|p| p.what.before == Some(at));
        let all = sooner.into_iter().chain(after).copied();
        all.filter(|p| p.what.last.index > at.index)
            .max_by_key(|p| p.what.last.index)
    }
}

/// A way to the end of a minute: some pieces of a chain, and the last proof they reach.
struct Way<'b, 'a> {
    log: &'b Log<'a>,
    chain: &'b Chain<'a>,
    end: LogId,
    end_at: u64,
    as_of: u64,
    later: Option<u64>,
    pieces: usize,
    proof: Option<u64>,
    from_proven: bool,
    proven: bool,
}

/// A group of the app and the last entry known in it, if any.
type Reached = (u64, Option<LogId>);
/// What a file names: its minute, a group, whether that may go on, its last entry, and the file.
type Named<'a> = (u64, u64, bool, Option<LogId>, &'a str);

/// What the files at hand say of an entry a log, or a piece or copy of it, ended with.
#[derive(Default)]
struct Known<'a> {
    /// When it was applied, from those below.
    at: u64,
    /// The earliest time any of them says: the entry was applied by then.
    first: Option<u64>,
    /// The times of those that know.
    knows: BTreeSet<u64>,
    /// The latest time up to which nothing came after it.
    confirmed: Option<u64>,
    /// The minutes of those that name it, and of those that call it the end, each with a file.
    named: BTreeMap<u64, &'a str>,
    said: BTreeMap<u64, &'a str>,
}

impl Known<'_> {
    /// The latest time known that the clocks may explain. One long after the first is of a replica
    /// that was down while the others applied the entry.
    fn applied(&self) -> Option<u64> {
        let first = self.first?;
        let mut known = self.knows.range(..=first.saturating_add(CLOCKS));
        Some(known.next_back().copied().unwrap_or(first))
    }
}

/// The entries of one log that are known as such an end.
#[derive(Default)]
struct Ends<'a> {
    all: BTreeMap<LogId, Known<'a>>,
    /// The confirmed ones by the time they were applied, each later than all before it.
    confirmed: Vec<(u64, LogId)>,
    /// The index of any of them by the earliest time a file gives it, in the same way.
    applied: Vec<(u64, u64)>,
    /// The index an incomplete row calls committed, by its minute, in the same way.
    open: Vec<(u64, u64)>,
    /// The first and last index of each row whose writer found that the replicas differ.
    differ: Vec<(u64, u64)>,
}

impl<'a> Ends<'a> {
    fn name(&mut self, end: LogId, (at, guessed): (u64, bool), minute: u64, file: &'a str) {
        let known = self.all.entry(end).or_default();
        if !guessed {
            let _new = known.knows.insert(at);
        }
        known.first = Some(known.first.map_or(at, |first| first.min(at)));
        let by = known.named.entry(minute).or_insert(file);
        *by = (*by).max(file);
    }

    fn say(&mut self, end: LogId, confirmed: u64, minute: u64, file: &'a str) {
        let known = self.all.entry(end).or_default();
        known.confirmed = known.confirmed.max(Some(confirmed));
        let by = known.said.entry(minute).or_insert(file);
        *by = (*by).max(file);
    }

    fn add(&mut self, r: &'a RowAt) {
        for p in &r.row.pieces {
            self.name(p.last, (p.end.at, p.end.guessed), r.minute, &r.pack);
        }
        let Some(committed) = r.row.committed else {
            return;
        };
        match (r.row.at, r.row.confirmed_at) {
            (Some(at), Some(confirmed)) if r.row.complete => {
                self.name(committed, (at, r.row.guessed), r.minute, &r.pack);
                self.say(committed, confirmed, r.minute, &r.pack);
            }
            _ => self.open.push((r.minute, committed.index)),
        }
        if r.row.proving == Proving::Differ {
            let from = r.row.doubt.map_or(0, |d| d.from);
            self.differ.push((from, committed.index));
        }
    }

    fn sort(&mut self) {
        (self.all.values_mut()).for_each(|k| k.at = k.applied().unwrap_or_default());
        let confirmed = self.all.iter().filter(|(_, k)| k.confirmed.is_some());
        self.confirmed = rising(confirmed.map(|(end, k)| (k.at, *end)).collect());
        let applied = self
            .all
            .iter()
            .filter_map(|(end, k)| Some((k.first?, end.index)));
        self.applied = rising(applied.collect());
        self.open = rising(std::mem::take(&mut self.open));
    }

    /// The index of the last entry known to have come by the end of `minute`, and when the first
    /// after `end` did at the latest, if there is any after it.
    fn after(&self, end: u64, minute: u64) -> Option<(u64, u64)> {
        let of = |all: &[(u64, u64)], to: u64| {
            let all = &all[..all.partition_point(|(at, _)| *at < to)];
            let first = all.get(all.partition_point(|(_, index)| *index <= end))?;
            Some((all.last()?.1, first.0))
        };
        let applied = of(&self.applied, end_of_minute(minute));
        let open = of(&self.open, minute.saturating_add(1));
        let open = open.map(|(last, minute)| (last, minute.saturating_mul(60)));
        let both = applied.into_iter().chain(open);
        both.reduce(|a, b| (a.0.max(b.0), a.1.min(b.1)))
    }
}

/// Of `all`, by their first part, those whose second is greater than that of any before.
fn rising<T: Ord + Copy>(mut all: Vec<(u64, T)>) -> Vec<(u64, T)> {
    all.sort_unstable();
    let mut most = None;
    all.retain(|(_, of)| {
        let more = most.is_none_or(|most| *of > most);
        most = most.max(Some(*of));
        more
    });
    all
}

fn end_of_minute(minute: u64) -> u64 {
    minute.saturating_add(1).saturating_mul(60)
}

/// The last entry of a minute that is confirmed as an end, and what is known beside it.
struct End<'b, 'a> {
    of: &'a History,
    ends: &'b Ends<'a>,
    last: LogId,
    /// Up to when nothing came after it, at most the end of the minute.
    as_of: u64,
}

/// The backups of one founding in the order they are looked for, so that trying a minute costs a
/// few look-ups: a refusal tries many.
struct Founded<'a> {
    all: &'a Backups,
    stopping: &'a CancellationToken,
    logs: BTreeMap<&'a History, Log<'a>>,
    minutes: BTreeMap<u64, Vec<&'a RowAt>>,
    ends: BTreeMap<&'a History, Ends<'a>>,
    /// The minutes in which a newer group, or a later entry, was named than in any before, and by
    /// which file.
    reached: BTreeMap<u64, (Reached, &'a str)>,
    /// Of each group the minutes that by a complete log ended sooner than every one after them, and
    /// by which file.
    ended: BTreeMap<u64, BTreeMap<u64, (LogId, &'a str)>>,
    /// The minutes from the first that names a group to the last in which one before it ended or
    /// went on, and the two files.
    crossed: Vec<(RangeInclusive<u64>, &'a str, &'a str)>,
}

impl<'a> Founded<'a> {
    fn new(all: &'a Backups, founding: &str, stopping: &'a CancellationToken) -> Self {
        let mut logs = BTreeMap::<&History, Log<'a>>::new();
        let mut minutes = BTreeMap::<u64, Vec<_>>::new();
        let mut all_ends = BTreeMap::<&History, Ends<'a>>::new();
        let proof = |p: &Proof| {
            (p.digest_version == all.digest_version && majority(&p.voters, &p.agreed))
                .then_some(p.at)
        };
        for row in all.rows.iter().filter(|r| r.row.of.founding == founding) {
            minutes.entry(row.minute).or_default().push(row);
            all_ends.entry(&row.row.of).or_default().add(row);
            let log = logs.entry(&row.row.of).or_default();
            log.last = (log.last).max(row.row.committed.map_or(0, |c| c.index));
            let used = !all.aside.contains(&row.pack);
            let pieces = row.row.pieces.iter().enumerate().filter(|_| used);
            (log.pieces).extend(pieces.map(|(number, what)| PieceAt { row, number, what }));
            // A row that says more is proven than was committed is no witness.
            let within = |p: &&Proof| row.row.committed.is_some_and(|c| p.at.index <= c.index);
            (log.proofs).extend(row.row.proof.as_ref().filter(within).and_then(proof));
        }
        for copy in (all.copies.iter()).filter(|c| c.manifest.of.founding == founding) {
            let log = logs.entry(&copy.manifest.of).or_default();
            log.last = log.last.max(copy.manifest.last.index);
            let (m, ends) = (
                &copy.manifest,
                all_ends.entry(&copy.manifest.of).or_default(),
            );
            ends.name(m.last, (m.at, m.guessed), m.at / 60, &copy.name);
            if let Some(confirmed) = m.confirmed_at {
                ends.say(m.last, confirmed, confirmed / 60, &copy.name);
            }
            log.proofs.extend(copy.proof.as_ref().and_then(proof));
            log.chains.push(Chain {
                copy,
                proven_at: all.proven_at(copy),
                pieces: Vec::new(),
                other_digest: None,
            });
        }
        all_ends.values_mut().for_each(Ends::sort);
        for log in logs.values_mut() {
            log.pieces.sort_by_key(|p| p.what.first.index);
            let ends = log.pieces.iter().map(|p| p.what.last.index);
            log.last = ends.fold(log.last, u64::max);
            for p in &log.pieces {
                let most = log.furthest.last().copied();
                let most = most.filter(|m| m.what.last.index > p.what.last.index);
                log.furthest.push(most.unwrap_or(*p));
            }
            log.proofs.sort_by_key(|d| (d.index, d.digest.to_bytes()));
            log.proofs.dedup();
            let two = log.proofs.windows(2).filter(|t| t[0].index == t[1].index);
            log.doubled = two.map(|t| t[0].index).collect();
            let mut chains = std::mem::take(&mut log.chains);
            chains.sort_by_key(|c| {
                std::cmp::Reverse((c.copy.manifest.last.index, c.copy.proof.is_some()))
            });
            for chain in &mut chains {
                let mut at = chain.copy.manifest.last;
                while let Some(next) = log.next(at).filter(|_| !stopping.is_cancelled()) {
                    at = next.what.last;
                    chain.pieces.push(next);
                }
                let version = |p: &PieceAt<'_>| p.what.end.digest_version;
                let other = |p: &PieceAt<'_>| version(p) != all.digest_version;
                let first = chain.pieces.iter().position(other);
                chain.other_digest = first.map(|n| (n, version(&chain.pieces[n])));
            }
            log.chains = chains;
        }
        let rows = minutes.values().flatten().map(|r| {
            let (of, open) = (r.row.of.group, !r.row.complete);
            (r.minute, of, open, r.row.committed, r.pack.as_str())
        });
        let copies = logs.values().flat_map(|l| &l.chains).map(|c| {
            let m = &c.copy.manifest;
            let last = Some(m.last);
            (m.at / 60, m.of.group, true, last, c.copy.name.as_str())
        });
        let mut named: Vec<Named<'_>> = rows.chain(copies).collect();
        named.sort_unstable();
        let mut reached = BTreeMap::<u64, (Reached, &str)>::new();
        let mut began = BTreeMap::<u64, (u64, &str)>::new();
        for &(minute, group, _, end, file) in &named {
            let _first = began.entry(group).or_insert((minute, file));
            let most = reached.values().next_back();
            if most.is_none_or(|(most, _)| (group, end) > *most) {
                let _less = reached.insert(minute, ((group, end), file));
            }
        }
        // By group: how far its log was, the minute a complete row last said so, and the last minute
        // in which it ended or went on. One cut off from the others may go on naming an old entry.
        let mut known = BTreeMap::<u64, (Option<LogId>, Option<u64>)>::new();
        let mut lived = BTreeMap::<u64, (u64, &str)>::new();
        for &(minute, group, open, end, file) in &named {
            let (level, said) = known.entry(group).or_default();
            if open && end <= *level {
                continue;
            }
            // Of a minute with several ends the first is the least.
            if open || *said != Some(minute) {
                *level = end;
            }
            if !open {
                *said = Some(minute);
            }
            let _before = lived.insert(group, (minute, file));
        }
        let crossed = began.iter().filter_map(|(group, (from, new))| {
            let (to, old) = lived.range(..group).map(|(_, l)| *l).max()?;
            (to >= *from).then_some((*from..=to, *new, old))
        });
        let crossed = crossed.collect();
        let mut ended = BTreeMap::<u64, BTreeMap<u64, (LogId, &str)>>::new();
        let complete = minutes.values().rev().flatten().filter(|r| r.row.complete);
        for (row, end) in complete.filter_map(|r| Some((r, r.row.committed?))) {
            let ends = ended.entry(row.row.of.group).or_default();
            if ends.values().next().is_none_or(|(least, _)| end < *least) {
                let _more = ends.insert(row.minute, (end, row.pack.as_str()));
            }
        }
        Self {
            all,
            stopping,
            logs,
            minutes,
            ends: all_ends,
            reached,
            ended,
            crossed,
        }
    }

    /// The way to the last confirmed end of `minute`, or to a later entry a file shows to be of it.
    /// A proven state comes before a later one.
    fn way_to(&self, minute: u64, unproven: bool) -> Result<Way<'_, 'a>, Refusal> {
        let end = self.end_of(minute)?;
        let until = end_of_minute(minute);
        let after = end.ends.all.range((Excluded(end.last), Unbounded));
        // Most minutes have none, and what comes after them is long.
        let any = end.ends.after(end.last.index, minute).is_some();
        let after = after.rev().take_while(|_| any);
        let after = after.filter(|(e, k)| k.at < until && up_to(end.last, **e));
        let after = after.map(|(e, _)| *e);
        let after = after.filter(|e| self.in_order(minute, end.of, *e).is_ok());
        let mut accepted = None;
        let mut refused = Refusal::None;
        for last in after.chain([end.last]) {
            match self.way_at(minute, &end, last) {
                Ok(way) if way.proven => return Ok(way),
                Ok(way) => accepted = accepted.or(Some(way)),
                Err(why) => refused = why,
            }
        }
        let Some(way) = accepted else {
            return Err(refused);
        };
        if unproven {
            return Ok(way);
        }
        let (why, near) = (self.unproven(end.of, end.last), Near::default());
        Err(Refusal::NotProven { why, near })
    }

    fn unproven(&self, of: &History, end: LogId) -> Unproven {
        let differ = &self.ends[of].differ;
        if (differ.iter()).any(|(from, to)| (*from..=*to).contains(&end.index)) {
            Unproven::ReplicasDiffer
        } else if self.all.rows.iter().any(|r| r.row.of == *of) {
            Unproven::TooFew
        } else {
            Unproven::NoPack
        }
    }

    fn way_at<'b>(
        &'b self,
        minute: u64,
        end: &End<'b, 'a>,
        last: LogId,
    ) -> Result<Way<'b, 'a>, Refusal> {
        let chains = self
            .logs
            .get(end.of)
            .into_iter()
            .flat_map(|log| &log.chains);
        let mut best: Option<Result<Way<'_, 'a>, Refusal>> = None;
        // The newest copy that gives a proven state; without one, the newest proven copy, whose
        // replay shows which writer is wrong; then the newest that gives any.
        let rank = |way: &Result<Way<'_, 'a>, Refusal>| {
            way.as_ref().map_or(0, |w| 1 + u8::from(w.from_proven))
        };
        for chain in chains.filter(|c| up_to(c.copy.manifest.last, last)) {
            let way = self.way_from(end.of, chain, last);
            let proven = way.as_ref().is_ok_and(|w| w.proven);
            if best.as_ref().is_none_or(|b| proven || rank(&way) > rank(b)) {
                best = Some(way);
            }
            if proven {
                break;
            }
        }
        let way = best.unwrap_or(Err(Refusal::Gap {
            after: 0,
            near: Near::default(),
        }))?;
        // Nothing is said to be whole past an entry that came after the confirmed end.
        let (_, came) = end.ends.after(end.last.index, minute).unzip();
        Ok(Way {
            end_at: end.ends.all.get(&last).map_or(0, |k| k.at),
            as_of: came.map_or(end.as_of, |at| end.as_of.min(at)),
            later: end.ends.after(last.index, minute).map(|(last, _)| last),
            ..way
        })
    }

    fn way_from<'b>(
        &'b self,
        of: &History,
        chain: &'b Chain<'a>,
        end: LogId,
    ) -> Result<Way<'b, 'a>, Refusal> {
        let log = &self.logs[of];
        self.all.same_digest(chain.copy.manifest.digest_version)?;
        let Some(mut pieces) = chain.reach(end.index) else {
            return Err(Refusal::Gap {
                after: chain.stands_at(chain.pieces.len()).index,
                near: Near::default(),
            });
        };
        let at = chain.stands_at(pieces);
        if at.index == end.index && at != end {
            return Err(contradiction("two different entries at the end"));
        }
        // The first proof of the end, if the entries up to where it stands are at hand.
        let next = log.proofs.partition_point(|d| d.index < end.index);
        let proof = log.proofs.get(next).map(|d| d.index);
        let proof = proof.and_then(|proof| Some((proof, chain.reach(proof)?)));
        if let Some((_, reach)) = proof {
            pieces = reach;
        }
        let proof = proof.map(|(proof, _)| proof);
        let checked = chain.copy.manifest.last.index..=proof.unwrap_or(end.index);
        if log.doubled.iter().any(|i| checked.contains(i)) {
            return Err(contradiction("two proofs of one entry"));
        }
        if let Some((_, version)) = chain.other_digest.filter(|(before, _)| *before < pieces) {
            return Err(other_digest(version));
        }
        // A copy proven only after the end may hold a row that was wrong there and written anew
        // before its proof.
        let from_proven = chain.proven_at.is_some_and(|at| at <= end.index);
        Ok(Way {
            log,
            chain,
            end,
            end_at: 0,
            as_of: 0,
            later: None,
            pieces,
            proof,
            from_proven,
            proven: from_proven && proof.is_some(),
        })
    }

    fn plan(&self, minute: u64, way: &Way<'_, 'a>) -> Plan {
        let (log, end, copy) = (way.log, way.end, way.chain.copy);
        let steps = way.chain.pieces.iter().take(way.pieces);
        let checked = copy.manifest.last.index..=way.proof.unwrap_or(end.index);
        let checks = log.proofs.iter().filter(|d| checked.contains(&d.index));
        let checks: Vec<_> = checks.copied().collect();
        let ends_there = || log.pieces.iter().filter(|p| p.what.last == end);
        let same = |p: &&PieceAt<'_>| p.what.end.digest_version == self.all.digest_version;
        let of = &copy.manifest.of;
        let packs = self.minutes.get(&minute).into_iter().flatten();
        let rows = self.minutes.values().flatten().filter(|r| r.row.of == *of);
        let proofs = rows.filter_map(|r| r.row.proof.as_ref());
        let proofs = proofs.chain(log.chains.iter().filter_map(|c| c.copy.proof.as_ref()));
        let judged = checks.last().filter(|d| Some(d.index) == way.proof);
        let voters = proofs.filter(|p| Some(&p.at) == judged);
        Plan {
            minute,
            copy: copy.clone(),
            steps: steps
                .map(|p| Step {
                    pack: p.row.pack.clone(),
                    number: p.row.number,
                    piece: p.number,
                    merod: p.row.merod.clone(),
                    what: p.what.clone(),
                })
                .collect(),
            end,
            packs_of: packs.map(|r| r.node).collect(),
            voters: voters.flat_map(|p| &p.voters).flatten().copied().collect(),
            checks,
            proven: way.proven,
            not_proven: (!way.proven).then(|| self.unproven(of, end)),
            proven_at: way.chain.proven_at.filter(|_| way.from_proven),
            at_end: ends_there()
                .filter(same)
                .map(|p| (p.row.pack.clone(), p.what.end.digest))
                .collect(),
            end_at: way.end_at,
            as_of: way.as_of,
            later: way.later,
            hole_after: log.last > end.index && log.next(end).is_none(),
        }
    }

    /// The last entry of `minute` that is confirmed as an end, by the time it was applied and not by
    /// the minute a file is named for. Of an app that moved to another group, the newer one's.
    fn end_of(&self, minute: u64) -> Result<End<'_, 'a>, Refusal> {
        let not_named = || Refusal::NotNamed(Near::default());
        let rows = self.minutes.get(&minute).map_or(&[][..], Vec::as_slice);
        one_end(rows)?;
        let until = end_of_minute(minute);
        let ends = self.ends.iter().filter_map(|(of, ends)| {
            let before = ends.confirmed.partition_point(|(at, _)| *at < until);
            let (_, last) = ends.confirmed.get(before.checked_sub(1)?)?;
            Some((*of, ends, *last))
        });
        let (of, ends, last) = ends.max_by_key(|(of, ..)| of.group).ok_or_else(not_named)?;
        // Another node saw the app in a newer group by then, and not where that one ended.
        if (rows.iter()).any(|r| !r.row.complete && r.row.of.group > of.group) {
            return Err(not_named());
        }
        self.in_order(minute, of, last)?;
        let confirmed = ends.all.get(&last).and_then(|k| k.confirmed);
        let as_of = confirmed.ok_or_else(not_named)?.min(until);
        if as_of < until.saturating_sub(MAY_LACK) {
            return Err(not_named());
        }
        Ok(End {
            of,
            ends,
            last,
            as_of,
        })
    }

    /// Refuses `end` for `minute` where the minutes of two files and what they name are not in one
    /// order: the clock of one of them was wrong.
    fn in_order(&self, minute: u64, of: &'a History, end: LogId) -> Result<(), Refusal> {
        let known = self.ends.get(of).and_then(|ends| ends.all.get(&end));
        let last = |by: Option<&BTreeMap<u64, &'a str>>| {
            let by = by.and_then(|by| by.range(..=minute).next_back().or(by.first_key_value()));
            by.map_or((minute, ""), |(at, file)| (minute.min(*at), *file))
        };
        let (said, pack) = last(known.map(|k| &k.said));
        let (named, by) = last(known.map(|k| &k.named));
        let before = self.reached.range(..said).next_back();
        let own = (of.group, Some(end));
        let before = before.filter(|(_, (at, _))| *at > own);
        // In the minute itself only a newer group counts: a copy may be of after the packs' end.
        let within = (self.reached.get(&minute)).filter(|(at, _)| at.0 > of.group);
        let after = self.ended.get(&of.group);
        let mut after = after
            .into_iter()
            .flat_map(|ends| ends.range((Excluded(named), Unbounded)));
        let after = after.next().filter(|(_, (at, _))| *at < end);
        let mut crossed = self.crossed.iter();
        let crossed = crossed.find(|(minutes, ..)| minutes.contains(&minute));
        let further = before.map(|(_, by)| by).or(within);
        let further = further.map(|(_, file)| (*file, pack));
        let further = further.or(after.map(|(_, (_, file))| (by, *file)));
        let further = further.or(crossed.map(|(_, new, old)| (*new, *old)));
        let Some((file, than)) = further else {
            return Ok(());
        };
        let place = |name: &str| {
            let is_pack = name.ends_with(PACK_SUFFIX);
            format!("{}/{name}", if is_pack { PIECES } else { &of.app }).into()
        };
        Err(Refusal::FurtherBefore {
            file: place(file),
            than: place(than),
            near: Near::default(),
        })
    }

    /// `why`, with the nearest minutes that can be had instead.
    fn near(&self, want: &Want, why: Refusal) -> Refusal {
        let good =
            |m: &u64| !self.stopping.is_cancelled() && self.way_to(*m, want.unproven).is_ok();
        let before = self.minutes.range(..want.minute).rev();
        let after = self.minutes.range((Excluded(want.minute), Unbounded));
        let near = Near {
            before: before.map(|(m, _)| *m).take(NEAR_TRIED).find(good),
            after: after.map(|(m, _)| *m).take(NEAR_TRIED).find(good),
        };
        match why {
            Refusal::NotNamed(_) if self.moved(near) => Refusal::BetweenGroups(near),
            Refusal::NotNamed(_) => Refusal::NotNamed(near),
            Refusal::FurtherBefore { file, than, .. } => {
                Refusal::FurtherBefore { file, than, near }
            }
            Refusal::Gap { after, .. } => Refusal::Gap { after, near },
            Refusal::OtherDigestVersion { version, .. } => {
                Refusal::OtherDigestVersion { version, near }
            }
            Refusal::Contradiction { what, .. } => Refusal::Contradiction { what, near },
            Refusal::NotProven { why, .. } => Refusal::NotProven { why, near },
            Refusal::None | Refusal::Foundings(_) | Refusal::BetweenGroups(_) => why,
        }
    }

    /// Whether the app ran in another log before and after.
    fn moved(&self, near: Near) -> bool {
        let group = |m: Option<u64>| Some(self.end_of(m?).ok()?.of.group);
        group(near.before)
            .zip(group(near.after))
            .is_some_and(|(b, a)| b != a)
    }
}

/// Refuses rows of one minute that contradict themselves or each other about where a log ended.
fn one_end(rows: &[&RowAt]) -> Result<(), Refusal> {
    let mut found = BTreeMap::<&History, LogId>::new();
    for r in rows.iter().filter(|r| r.row.complete) {
        let Some(committed) = r.row.committed else {
            return Err(contradiction("a complete log without an end"));
        };
        if r.row.pieces.last().is_some_and(|p| p.last != committed) {
            return Err(contradiction("a complete log whose piece ends elsewhere"));
        }
        let end = found.entry(&r.row.of).or_insert(committed);
        if !up_to(*end, committed) && !up_to(committed, *end) {
            return Err(contradiction("two ends of one log"));
        }
        *end = committed.max(*end);
    }
    Ok(())
}

fn contradiction(what: &'static str) -> Refusal {
    let near = Near::default();
    Refusal::Contradiction { what, near }
}

fn other_digest(version: u32) -> Refusal {
    let near = Near::default();
    Refusal::OtherDigestVersion { version, near }
}

#[cfg(test)]
mod tests;
