//! Which full copy and which pieces bring an app back to a minute, and whether they may.
//!
//! Each file is authentic by itself; this judges whether they belong together. It reads no file:
//! what replaying finds (the digest, the entry at the end) is checked against [`Plan`] there.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};
use std::ops::RangeInclusive;

use calimero_log::types::LogId;
use calimero_log::{DigestAt, NodeId, StateDigest};
use tokio_util::sync::CancellationToken;

use super::build::PIECES;
use super::copy::CopyManifest;
use super::pack::{Doubt, History, Piece, Proof, Row, PACK_SUFFIX};
use crate::node::proof::majority;

/// How far a copy's proof may stand after it: replicas record a digest every 16 entries.
const PROOF_WITHIN: u64 = calimero_log::digest::DIGEST_EVERY;
/// How many minutes on each side are tried for the nearest that can be had: two weeks of them.
const NEAR_TRIED: usize = 14 * 24 * 60;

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
    /// The entry, up to `end`, at which they prove the copy it starts from.
    pub proven_at: Option<u64>,
    /// What every pack at hand with a piece that ends at `end` says the state is there.
    pub at_end: Vec<(String, StateDigest)>,
    /// When the entry at `end` was applied, Unix seconds, if a file at hand says it.
    pub end_at: Option<u64>,
    /// The nodes whose packs of the minute are at hand and name the app.
    pub packs_of: BTreeSet<NodeId>,
    /// The voters named by the proof that `end` is judged by, if there is one.
    pub voters: BTreeSet<NodeId>,
    /// The newest minute at hand of the app in that founding.
    pub newest: u64,
    /// Whether anything at hand is of the log after `end` and no piece goes on from it: entries
    /// between are missing, and may be of this minute.
    pub hole_after: bool,
}

/// Why an app cannot be brought back to a minute from what is at hand.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("there is nothing to build from: no full copy and no pack of the app is at hand")]
    None,
    #[error("backups of the app from the foundings {0:?} are at hand: name one of them")]
    Foundings(BTreeSet<String>),
    #[error("no pack at hand says where the app's log ended in that minute; {0}")]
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
    #[error("nothing proves the state of that minute; {0}")]
    NotProven(Near),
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
            Self::NotProven(_) => "NOT_PROVEN",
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
            | Self::NotProven(near)
            | Self::FurtherBefore { near, .. }
            | Self::Gap { near, .. }
            | Self::OtherDigestVersion { near, .. }
            | Self::Contradiction { near, .. } => Some(*near),
        }
    }
}

/// The nearest minutes the app can be brought back to instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Near {
    pub before: Option<u64>,
    pub after: Option<u64>,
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

/// The backups of one app that are at hand.
pub struct Backups {
    copies: Vec<CopyAt>,
    rows: Vec<RowAt>,
    digest_version: u32,
    /// The packs whose pieces are left out.
    aside: BTreeSet<String>,
}

impl Backups {
    /// `known`: what is known of differences beside the rows; the latest word on a log takes away the
    /// proofs that no longer count. `digest_version`: the one this release takes.
    #[must_use]
    pub fn new(
        mut copies: Vec<CopyAt>,
        mut rows: Vec<RowAt>,
        known: &[(History, Doubt)],
        digest_version: u32,
    ) -> Self {
        let mut doubts = BTreeMap::<History, Doubt>::new();
        let said = rows.iter().filter_map(|r| Some((&r.row.of, r.row.doubt?)));
        for (of, doubt) in said.chain(known.iter().map(|(of, d)| (of, *d))) {
            let latest = doubts.entry(of.clone()).or_insert(doubt);
            *latest = latest.and(doubt);
        }
        let voided =
            |of: &History, proof: &mut Proof| doubts.get(of).is_some_and(|d| d.voids(proof));
        for c in &mut copies {
            let _voided = c.proof.take_if(|p| voided(&c.manifest.of, p));
        }
        for RowAt { row, .. } in &mut rows {
            let _voided = row.proof.take_if(|p| voided(&row.of, p));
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
        let (last, digest) = (copy.manifest.last.index, copy.manifest.digest);
        let proof = copy.proof.as_ref().filter(|p| {
            let here = p.at.index == last && p.at.digest == digest;
            let after = p.at.index > last && p.at.index - last <= PROOF_WITHIN;
            (here || after)
                && p.digest_version == self.digest_version
                && majority(&p.voters, &p.agreed)
        });
        proof.map(|p| p.at.index)
    }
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
    pieces: usize,
    proof: Option<u64>,
    from_proven: bool,
    proven: bool,
}

/// A group of the app and the last entry known in it, if any.
type Reached = (u64, Option<LogId>);
/// Which log ended in a minute, its last entry then, and the pack that says so.
type Ended<'a> = (&'a History, LogId, &'a str);
/// What a file names: its minute, a group, whether that may go on, its last entry, and the file.
type Named<'a> = (u64, u64, bool, Option<LogId>, &'a str);

/// The backups of one founding in the order they are looked for, so that trying a minute costs a
/// few look-ups: a refusal tries many.
struct Founded<'a> {
    all: &'a Backups,
    stopping: &'a CancellationToken,
    logs: BTreeMap<&'a History, Log<'a>>,
    minutes: BTreeMap<u64, Vec<&'a RowAt>>,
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
        let proof = |p: &Proof| {
            (p.digest_version == all.digest_version && majority(&p.voters, &p.agreed))
                .then_some(p.at)
        };
        for row in all.rows.iter().filter(|r| r.row.of.founding == founding) {
            minutes.entry(row.minute).or_default().push(row);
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
            log.proofs.extend(copy.proof.as_ref().and_then(proof));
            log.chains.push(Chain {
                copy,
                proven_at: all.proven_at(copy),
                pieces: Vec::new(),
                other_digest: None,
            });
        }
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
            reached,
            ended,
            crossed,
        }
    }

    fn way_to(&self, minute: u64, unproven: bool) -> Result<Way<'_, 'a>, Refusal> {
        let (of, end) = self.end_of(minute)?;
        let chains = self.logs.get(of).into_iter().flat_map(|log| &log.chains);
        let mut best: Option<Result<Way<'_, 'a>, Refusal>> = None;
        // The newest copy that gives a proven state; without one, the newest proven copy, whose
        // replay shows which writer is wrong; then the newest that gives any.
        let rank = |way: &Result<Way<'_, 'a>, Refusal>| {
            way.as_ref().map_or(0, |w| 1 + u8::from(w.from_proven))
        };
        for chain in chains.filter(|c| up_to(c.copy.manifest.last, end)) {
            let way = self.way_from(of, chain, end);
            if way.as_ref().is_ok_and(|w| w.proven) {
                return way;
            }
            if best.as_ref().is_none_or(|b| rank(&way) > rank(b)) {
                best = Some(way);
            }
        }
        let way = best.unwrap_or(Err(Refusal::Gap {
            after: 0,
            near: Near::default(),
        }))?;
        if !unproven {
            return Err(Refusal::NotProven(Near::default()));
        }
        Ok(way)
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
        let copies = log.chains.iter().map(|c| &c.copy.manifest);
        let copied_at = copies.filter(|m| m.last == end).map(|m| m.at);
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
            proven_at: way.chain.proven_at.filter(|_| way.from_proven),
            at_end: ends_there()
                .filter(same)
                .map(|p| (p.row.pack.clone(), p.what.end.digest))
                .collect(),
            end_at: ends_there().map(|p| p.what.end.at).chain(copied_at).min(),
            newest: self.minutes.keys().next_back().copied().unwrap_or(minute),
            hole_after: log.last > end.index && log.next(end).is_none(),
        }
    }

    /// Where the app's log ended in `minute`, and which log that was: of an app that moved to
    /// another group, the newer one's.
    fn end_of(&self, minute: u64) -> Result<(&'a History, LogId), Refusal> {
        let (of, end, pack) = match self.minutes.get(&minute) {
            Some(rows) => Self::end_in(rows)?,
            None => self.end_around(minute)?,
        };
        let before = self.reached.range(..minute).next_back();
        let own = (of.group, Some(end));
        let before = before.filter(|(_, (at, _))| *at > own);
        // In the minute itself only a newer group counts: a copy may be of after the packs' end.
        let within = (self.reached.get(&minute)).filter(|(at, _)| at.0 > of.group);
        let after = self.ended.get(&of.group);
        let mut after = after
            .into_iter()
            .flat_map(|ends| ends.range((Excluded(minute), Unbounded)));
        let after = after.next().filter(|(_, (at, _))| *at < end);
        let mut crossed = self.crossed.iter();
        let crossed = crossed.find(|(minutes, ..)| minutes.contains(&minute));
        let further = before.map(|(_, by)| by).or(within);
        let further = further.map(|(_, file)| (*file, pack));
        let further = further.or(after.map(|(_, (_, file))| (pack, *file)));
        if let Some((file, than)) = further.or(crossed.map(|(_, new, old)| (*new, *old))) {
            let place = |name: &str| {
                let is_pack = name.ends_with(PACK_SUFFIX);
                format!("{}/{name}", if is_pack { PIECES } else { &of.app }).into()
            };
            return Err(Refusal::FurtherBefore {
                file: place(file),
                than: place(than),
                near: Near::default(),
            });
        }
        Ok((of, end))
    }

    /// Where the log ended in a `minute` no row is of: nothing happened in it when the nearest rows
    /// before and after it name one end. A log only grows, so the later one would show an entry in
    /// between, also when its pack was lost.
    fn end_around(&self, minute: u64) -> Result<Ended<'a>, Refusal> {
        let before = self.minutes.range(..minute).next_back();
        let after = self.minutes.range(minute..).next();
        let (Some((_, before)), Some((_, after))) = (before, after) else {
            return Err(Refusal::NotNamed(Near::default()));
        };
        match (Self::end_in(before), Self::end_in(after)) {
            (Ok(end), Ok(same)) if (end.0, end.1) == (same.0, same.1) => Ok(end),
            _ => Err(Refusal::NotNamed(Near::default())),
        }
    }

    /// Where the log ended in the minute all of `rows` are of.
    fn end_in(rows: &[&'a RowAt]) -> Result<Ended<'a>, Refusal> {
        let mut found: Option<Ended<'a>> = None;
        for r in rows.iter().filter(|r| r.row.complete) {
            let Some(committed) = r.row.committed else {
                return Err(contradiction("a complete log without an end"));
            };
            if r.row.pieces.last().is_some_and(|p| p.last != committed) {
                return Err(contradiction("a complete log whose piece ends elsewhere"));
            }
            found = match found {
                Some((of, ..)) if of.group > r.row.of.group => found,
                Some((of, end, pack)) if of.group == r.row.of.group => {
                    if !up_to(end, committed) && !up_to(committed, end) {
                        return Err(contradiction("two ends of one log"));
                    }
                    let (end, pack) = (end, pack).max((committed, &r.pack));
                    Some((of, end, pack))
                }
                _ => Some((&r.row.of, committed, &r.pack)),
            };
        }
        let (of, end, pack) = found.ok_or(Refusal::NotNamed(Near::default()))?;
        // Another node saw the app go on in that minute, and not where to.
        let goes_on = |r: &&RowAt| {
            let past = r.row.committed.is_some_and(|c| !up_to(c, end));
            r.row.of.group > of.group || (r.row.of.group == of.group && past)
        };
        if rows.iter().copied().any(|r| !r.row.complete && goes_on(&r)) {
            return Err(Refusal::NotNamed(Near::default()));
        }
        Ok((of, end, pack))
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
            Refusal::NotProven(_) => Refusal::NotProven(near),
            Refusal::None | Refusal::Foundings(_) | Refusal::BetweenGroups(_) => why,
        }
    }

    /// Whether the app ran in another log before and after.
    fn moved(&self, near: Near) -> bool {
        let group = |m: Option<u64>| Some(self.end_of(m?).ok()?.0.group);
        group(near.before)
            .zip(group(near.after))
            .is_some_and(|(b, a)| b != a)
    }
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
