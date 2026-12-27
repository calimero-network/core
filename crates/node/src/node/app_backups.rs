//! Which node backs an app up: a follower that is up to date, so that the leader's disk and CPU
//! serve the app, and the leader while no backup of that follower comes
//! ([operator](https://calimero-network.github.io/core/protocol/operator/#who-backs-an-app-up)).
//!
//! The leader learns of the follower's backups as it compares digests (`node/digests.rs`): each
//! replica answers the newest good backup in its own `--backup-dir`, and the leader's next ask
//! tells every replica the newest of all.
//!
//! A backup counts where it is known to be right: written at one of the entries between which the copy of
//! the node's state it is of was the same as a majority's ([`Agreed`]). That stays true whoever leads
//! later and whatever a node does not hear, so it alone says what the clean-up may delete and what a
//! restore takes without a name.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use calimero_log::{Comparison, Digests, Group, GroupId, NodeId, StateDigest, Status};
use serde::{Deserialize, Serialize};

use super::digests::{DIGEST_COMPARE_EVERY, DIGEST_WAIT};
use super::{off_workers, Node};
use crate::app::AppMachine;
use crate::backup::{self, Checked, CheckedGroup, FileStamps};
use crate::system::cluster_version::Feature;
use crate::types::now_secs;

/// How many rounds of digests ([`DIGEST_COMPARE_EVERY`] apart) after the one that found an entry in
/// no backup of the writer the leader waits for one: two minutes.
const ROUNDS_WITHOUT_A_BACKUP: u32 = 2;
/// How long a node that does not answer goes on backing up an app its last backup holds all of.
const SILENT_FOR: Duration = Duration::from_secs(60 * 60);
/// How long one backup pass waits, in all, for apps it cannot bring up to their leaders.
const CATCH_UP_PER_PASS: Duration = Duration::from_secs(20);
/// How long an entry is in no good backup before [`Node::apps_without_backup`] counts its app.
const UNSAVED_FOR: Duration = Duration::from_secs(5 * 60);
/// How long an index a leader told counts: two rounds since it read it, which was at most
/// [`DIGEST_WAIT`] before it was heard.
const INDEX_FRESH_FOR: Duration = DIGEST_COMPARE_EVERY
    .saturating_mul(2)
    .saturating_sub(DIGEST_WAIT);
/// How long what a node heard of the app's backups on other nodes lets it take its own without a name:
/// three rounds, so that one that is lost does no harm.
const HEARD_COUNTS_FOR: Duration = DIGEST_COMPARE_EVERY.saturating_mul(3);
/// Of how many of its last backups of an app a node knows the copy of the state they are of: the
/// clean-up deletes none by the word of an earlier one.
const COPIES_KNOWN: usize = 1024;

/// A good backup of an app's group, in the backup directory of `node`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupAt {
    pub node: NodeId,
    /// The log index it is at.
    pub index: u64,
    /// When its manifest says it was written, Unix seconds.
    pub written_at: u64,
}

impl BackupAt {
    /// Where to restore it, of `group`, for one who asked another node.
    pub(crate) fn elsewhere(&self, group: GroupId) -> String {
        let (node, index, at) = (self.node, self.index, self.written_at);
        format!("one on node {node}, written at {at}, whose name begins with {index:020}.{group}.; it has to be restored there")
    }
}

/// A backup in a node's own directory, as it names it to the leader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Named {
    #[serde(flatten)]
    at: BackupAt,
    /// The [`calimero_log::CopyMark::id`] of the state it was written from; `None`: not known, as of
    /// one from before the node started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    copy: Option<u64>,
}

/// What an app group's leader tells its replicas of the app's backups.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupNote {
    /// The node that backs the app up now.
    by: NodeId,
    /// The newest backup the leader knows of.
    newest: Option<BackupAt>,
    /// The index of the app's state on the leader ([`state_index`]); `None`: it does not tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    index: Option<u64>,
    /// Whether `newest` holds all of the app, so that no other node need write one.
    #[serde(default)]
    holds_all: bool,
    #[serde(default)]
    named: LastNamed,
    #[serde(default)]
    states: States,
    /// Of each replica, as far as the leader's own rounds found.
    #[serde(default)]
    agreed: BTreeMap<NodeId, Agreed>,
    /// The leader's term and its count of notes: of two notes the one sent later has the higher.
    #[serde(default)]
    sent: (u64, u64),
}

/// The newest good backup each node named, known to be right or not: a restore from an older one needs
/// that one named.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct LastNamed {
    newest: BTreeMap<NodeId, BackupAt>,
    /// Those that named it to the present leader itself: of the others an earlier one may know more.
    in_this_lead: BTreeSet<NodeId>,
}

/// The replicas of an app group by how their state compared with that of the leader that compared
/// them, when a comparison last could tell. One in neither was not compared yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct States {
    /// Those with the same state, and that leader itself.
    agree: BTreeSet<NodeId>,
    differ: BTreeSet<NodeId>,
    /// Whether a majority had the leader's state in the last round of its present lead.
    confirmed: bool,
}

impl States {
    /// What these say under `leader`, which did not compare yet, so that nobody confirms it: the same
    /// when its own state agreed. Otherwise it stands alone, against those that agreed with each other
    /// if it differed from them.
    fn under(&self, leader: NodeId) -> Self {
        let (agree, differ) = if self.agree.contains(&leader) {
            (self.agree.clone(), &self.differ)
        } else if self.differ.contains(&leader) {
            (BTreeSet::from([leader]), &self.agree)
        } else {
            (BTreeSet::from([leader]), &self.differ)
        };
        Self {
            agree,
            differ: differ.clone(),
            confirmed: false,
        }
    }
}

/// The entries, from the first to the last, at which one copy of a replica's state was the same as a
/// majority's of the group's voters, with no difference found between: a backup of that copy at one of
/// them is right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Agreed {
    /// [`calimero_log::CopyMark::id`]: a state read again or installed may be another at the same entry.
    copy: u64,
    from: u64,
    to: u64,
    /// The latest entry the lead that found this was in doubt at, 0 for none: nothing an earlier one
    /// found reaches over it.
    #[serde(default)]
    doubt: u64,
}

impl Agreed {
    const fn covers(&self, index: u64) -> bool {
        self.from <= index && index <= self.to
    }

    /// Whether `backup` is known to be right.
    fn proves(&self, backup: &Named) -> bool {
        backup.copy == Some(self.copy) && self.covers(backup.at.index)
    }

    const fn meets(&self, other: &Self) -> bool {
        self.copy == other.copy && self.from <= other.to && other.from <= self.to
    }

    /// What is left of this once `found`, which another lead may have found: a doubt within it leaves
    /// only what comes after.
    fn without_doubt(self, found: &Self) -> Self {
        let is_within = self.from < found.doubt && found.doubt < self.to;
        if self.copy != found.copy || !is_within {
            return self;
        }
        Self {
            from: found.doubt + 1,
            ..self
        }
    }

    /// `known` with `found`, which another lead may have found: one where they meet, else the later.
    fn joined(known: Option<Self>, found: Self) -> Self {
        match known.map(|k| k.without_doubt(&found)) {
            Some(known) if known.meets(&found) => Self {
                from: if known.from < found.doubt {
                    found.from
                } else {
                    known.from.min(found.from)
                },
                to: known.to.max(found.to),
                ..found
            },
            Some(known) if found.to < known.to => known,
            _ => found,
        }
    }

    /// `before`, found earlier in the same lead, with what a round found of the replica whose digests
    /// are `digests`, and which `watched` is of. A doubt after `before` ends it, one within it leaves
    /// what comes after.
    fn after_round(
        before: Option<Self>,
        watched: &Watched,
        digests: &Digests,
        round: &Round,
    ) -> Option<Self> {
        let copy = digests.copy?;
        let doubt = round.doubt;
        let before = before.filter(|b| b.copy == copy.id && doubt.is_none_or(|d| d <= b.to));
        let before = before.map(|b| Self {
            // The last entry was found right by itself, whatever is in doubt there now.
            from: (doubt.filter(|d| *d < b.to)).map_or(b.from, |d| b.from.max(d + 1)),
            doubt: watched.doubt,
            ..b
        });
        let since = watched.first.max(watched.doubt);
        let mut right = round.right.iter().copied().filter(|index| *index >= since);
        let Some(first) = right.next() else {
            return before;
        };
        let to = right.next_back().unwrap_or(first);
        // Right at one of the entries since which it is the same, it is so at each of them.
        let same_from = copy.same_from.max(doubt.map_or(0, |d| d + 1));
        let from = if to >= same_from {
            first.min(same_from)
        } else {
            first
        };
        Some(Self {
            copy: copy.id,
            from: before.map_or(from, |b| b.from.min(from)),
            to: before.map_or(to, |b| b.to.max(to)),
            doubt: watched.doubt,
        })
    }
}

/// What the rounds of one lead saw of a replica's copy of the state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Watched {
    copy: u64,
    /// The entry it had applied when first compared: what came before, an earlier lead may have found.
    first: u64,
    /// The latest entry in doubt ([`Round::doubt`]), 0 for none.
    doubt: u64,
}

/// What one round found of a replica's state.
#[derive(Debug, Default, PartialEq, Eq)]
struct Round {
    /// The entries at which it was the same as a majority's.
    right: Vec<u64>,
    /// The latest at which it was not the leader's, or the leader's own was no majority's.
    doubt: Option<u64>,
}

impl Round {
    /// Of the leader `me` with `ours` and each replica that gave its digests. Votes are counted at each
    /// entry by itself: two replicas that agreed at different ones make no majority.
    fn of(
        me: NodeId,
        voters: &[NodeId],
        ours: &Digests,
        theirs: &BTreeMap<NodeId, &Digests>,
    ) -> BTreeMap<NodeId, Self> {
        let comparable = theirs.iter().filter(|(_, d)| d.version == ours.version);
        let all: BTreeMap<NodeId, BTreeMap<u64, StateDigest>> = (comparable.map(|(n, d)| (*n, *d)))
            .chain([(me, ours)])
            .map(|(node, digests)| (node, digests.at()))
            .collect();
        let mut found = BTreeMap::<NodeId, Self>::new();
        for (index, digest) in ours.at() {
            let at = |(node, at): (&NodeId, &BTreeMap<_, _>)| {
                Some((*node, at.get(&index).copied()? == digest))
            };
            let (same, others): (Vec<_>, Vec<_>) =
                all.iter().filter_map(at).partition(|(_, same)| *same);
            let votes = same.iter().filter(|(n, _)| voters.contains(n)).count();
            let right = votes * 2 > voters.len();
            for (node, same) in same.iter().chain(&others) {
                let round = found.entry(*node).or_default();
                if right && *same {
                    round.right.push(index);
                } else if !others.is_empty() {
                    round.doubt = Some(index);
                }
            }
        }
        found
    }
}

/// What a replica answered in a round.
#[derive(Debug, Default)]
pub(super) struct Answer {
    pub(super) digests: Option<Digests>,
    /// The newest good backup in its own directory, if any; `None`: it did not answer.
    pub(super) backup: Option<Option<Named>>,
}

/// The replicas of an app whose state differs from its leader's.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Differs {
    nodes: BTreeSet<NodeId>,
    /// Whether a majority has the leader's state; without one nobody can say which is right.
    leader_confirmed: bool,
}

/// A good backup in this node's own directory, with its files.
type Own = (Named, FileStamps);

/// The names of the last backups this process wrote of a group, from one copy of its state.
#[derive(Clone, Debug, Default)]
struct Written {
    copy: Option<u64>,
    names: VecDeque<String>,
}

/// What this node knows of the backups of one app group.
#[derive(Clone, Debug, Default)]
struct Known {
    newest: Option<BackupAt>,
    named: LastNamed,
    /// When the node that has `newest`, or its leader, named it last.
    named_at: Option<Instant>,
    /// Who backs it up, as its leader said last.
    by: Option<NodeId>,
    /// Whether `newest` holds all of the app, as its leader said last.
    holds_all: bool,
    /// When it last heard of the other nodes' backups: by a leader's note, or a round of its own.
    heard_at: Option<Instant>,
    /// The index of the state on its leader, which node that was, and when it was heard.
    led_at: Option<(NodeId, u64, Instant)>,
    /// The last good backup in this node's own directory, whoever backs the app up now.
    own: Option<Own>,
    /// The last that [`Self::agreed`] covered, while it covers no later one.
    own_before: Option<Own>,
    written: Written,
    /// At which entries this node's own state is known to be right.
    agreed: Option<Agreed>,
    /// As its leader: the same of each replica, by the rounds of this lead alone.
    led: BTreeMap<NodeId, Agreed>,
    /// As its leader: what the rounds of this lead saw of each replica's copy.
    watched: BTreeMap<NodeId, Watched>,
    /// As its leader: an index no backup of the writer covers, and the rounds since it was found.
    missing: Option<(u64, u32)>,
    /// As its leader: whether it backs the app up in the writer's place.
    stands_in: bool,
    /// As its leader: an entry in no good backup it knows of, and since when.
    unsaved: Option<(u64, Instant)>,
    states: States,
    /// The leader that compared `states`.
    compared_by: Option<NodeId>,
    /// `sent` of the last note of a leader, one of this node's own too: `states` are of its term.
    noted: (u64, u64),
}

impl Known {
    /// Keeps the newest good backup `peer` has now, which may be none any more. The channel says
    /// which node answered, not the answer. One not known to be right leaves what `peer` had before.
    fn found(&mut self, peer: NodeId, backup: Option<Named>, now: u64) {
        let agreed = self.led.get(&peer);
        if backup.is_none_or(|b| agreed.is_some_and(|a| a.proves(&b))) {
            let backup = backup.map(|b| self.dated(BackupAt { node: peer, ..b.at }, now));
            let others = self.newest.filter(|b| b.node != peer);
            self.newest = newer(others, backup);
        }
        if self.newest.is_some_and(|b| b.node == peer) {
            self.named_at = Some(Instant::now());
        }
    }

    /// Keeps what `from` told, when it leads the group of `status`; `copy`: this node's copy of the state.
    fn told(
        &mut self,
        (me, copy): (NodeId, u64),
        status: &Status,
        from: NodeId,
        note: BackupNote,
        now: u64,
    ) {
        if status.leader == Some(from) && note.sent >= self.noted {
            self.noted = note.sent;
            self.heard_at = Some(Instant::now());
            // One of a copy that is gone may name an entry at which this one is another.
            if let Some(found) = note.agreed.get(&me).filter(|a| a.copy == copy) {
                self.agrees(*found);
            }
            for (node, backup) in note.named.newest {
                let known = self.named.newest.get(&node).copied();
                let known = known.filter(|_| !note.named.in_this_lead.contains(&node));
                if let Some(newest) = newer(known, Some(BackupAt { node, ..backup })) {
                    let _before = self.named.newest.insert(node, newest);
                }
            }
            self.states = note.states;
            self.compared_by = Some(from);
            self.by = Some(note.by);
            self.newest = note.newest.map(|b| self.dated(b, now));
            self.named_at = Some(Instant::now());
            self.holds_all = note.holds_all;
            self.led_at = note.index.map(|index| (from, index, Instant::now()));
        }
    }

    /// Notes at `now` that this node, the leader `me`, ended a round, if a majority of the voters answered.
    fn ended_round(
        &mut self,
        me: NodeId,
        status: &Status,
        answers: &BTreeMap<NodeId, Answer>,
        now: Instant,
    ) {
        let answered =
            |v: &&NodeId| **v == me || answers.get(v).is_some_and(|a| a.backup.is_some());
        if status.voters.iter().filter(answered).count() * 2 > status.voters.len() {
            self.heard_at = Some(now);
        }
    }

    /// Whether this node would know at `now` of a newer backup on another node.
    fn hears(&self, status: &Status, now: Instant) -> bool {
        let is_recent = |at| now.saturating_duration_since(at) <= HEARD_COUNTS_FOR;
        status.leader.is_some() && self.heard_at.is_some_and(is_recent)
    }

    /// Whether `states` are of the leader of `status` in its present term.
    fn is_current(&self, status: &Status) -> bool {
        self.compared_by == status.leader && self.noted.0 == status.term
    }

    /// Takes over what an earlier lead compared, when this node `me` leads the group of `status` anew.
    fn leads(&mut self, me: NodeId, status: &Status) {
        if self.compared_by == Some(me) && self.noted.0 == status.term {
            return;
        }
        self.states = self.states.under(me);
        self.compared_by = Some(me);
        self.noted = (status.term, 0);
        self.led.clear();
        self.watched.clear();
        self.named.in_this_lead.clear();
        (self.missing, self.stands_in) = (None, false);
    }

    /// What this node, as the leader `me`, tells a replica next: the states, at which entries each is
    /// right, the backup each node named last, and its count of notes.
    fn tells(
        &mut self,
        me: NodeId,
        status: &Status,
    ) -> (States, BTreeMap<NodeId, Agreed>, LastNamed, (u64, u64)) {
        self.leads(me, status);
        self.noted.1 += 1;
        if let Some((own, _)) = &self.own {
            let _before = self.named.newest.insert(me, own.at);
            let _new = self.named.in_this_lead.insert(me);
        }
        let (states, led) = (self.states.clone(), self.led.clone());
        (states, led, self.named.clone(), self.noted)
    }

    /// Notes, as the leader `me` with `ours`, what a round found of the replicas that gave their digests.
    fn judge(
        &mut self,
        me: NodeId,
        status: &Status,
        ours: &Digests,
        theirs: &BTreeMap<NodeId, &Digests>,
    ) {
        self.leads(me, status);
        for (peer, digests) in theirs {
            match ours.compare(digests) {
                Comparison::Agree { .. } => {
                    let _new = self.states.agree.insert(*peer);
                    let _was = self.states.differ.remove(peer);
                }
                Comparison::Differ { .. } => {
                    let _was = self.states.agree.remove(peer);
                    let _new = self.states.differ.insert(*peer);
                }
                Comparison::Unknown => {}
            }
        }
        let mut found = Round::of(me, &status.voters, ours, theirs);
        self.states.confirmed =
            (found.get(&me)).is_some_and(|round| round.right.last().copied() > round.doubt);
        // Also of one compared at no entry: its copy may be another now.
        for (node, digests) in theirs.iter().map(|(n, d)| (*n, *d)).chain([(me, ours)]) {
            let round = found.remove(&node).unwrap_or_default();
            let before = self.led.remove(&node);
            let copy = digests.copy.map_or(0, |c| c.id);
            let first_looked = Watched {
                copy,
                first: digests.applied.index,
                doubt: 0,
            };
            let watched = self.watched.entry(node).or_insert(first_looked);
            if watched.copy != copy {
                *watched = first_looked;
            }
            // That entry itself may be found right yet, once a majority has the same.
            watched.doubt = watched.doubt.max(round.doubt.unwrap_or(0));
            if let Some(agreed) = Agreed::after_round(before, watched, digests, &round) {
                let _none = self.led.insert(node, agreed);
            }
        }
        if let Some(own) = self.led.get(&me).copied() {
            self.agrees(own);
        }
    }

    /// Forgets how the replicas compared that are no more in the group of `status`.
    fn retain(&mut self, status: &Status) {
        let stays = |n: &NodeId| status.voters.contains(n) || status.learners.contains(n);
        self.states.agree.retain(stays);
        self.states.differ.retain(stays);
        self.named.newest.retain(|n, _| stays(n));
        self.led.retain(|n, _| stays(n));
        self.watched.retain(|n, _| stays(n));
    }

    /// What the last comparisons say under the leader of `status`: for `ops status`, and for who writes.
    fn states_under(&self, status: &Status) -> States {
        match status.leader {
            Some(leader) if !self.is_current(status) => self.states.under(leader),
            Some(_) => self.states.clone(),
            None => States {
                confirmed: false,
                ..self.states.clone()
            },
        }
    }

    /// Keeps where this node's own state was `found` to be right, and the backup known to be so before,
    /// unless that is from before a doubt now found within what was known.
    fn agrees(&mut self, found: Agreed) {
        let (before, now) = (self.agreed, Agreed::joined(self.agreed, found));
        let left = before.map(|b| b.without_doubt(&found));
        let left = left.filter(|b| !b.meets(&now) || b.from >= now.from);
        let stays = |b: &Named| now.proves(b) || left.is_some_and(|l| l.proves(b));
        let doubted = |(b, _): &mut Own| before.is_some_and(|k| k.proves(b)) && !stays(b);
        let _doubted = self.own_before.take_if(doubted);
        let counted = (self.own.clone()).filter(|(b, _)| stays(b) && !now.proves(b));
        self.agreed = Some(now);
        if counted.is_some() {
            self.own_before = counted;
        }
    }

    /// Whether `backup`, in this node's own directory, is known to be right by its present range.
    fn proves(&self, backup: &Named) -> bool {
        self.agreed.is_some_and(|a| a.proves(backup))
    }

    /// The names of the backups in this node's own directory that are known to be right.
    fn right_names(&self) -> BTreeSet<String> {
        let agreed = self.agreed.filter(|a| self.written.copy == Some(a.copy));
        let right = |name: &&String| {
            let parts = agreed.zip(backup::parse_name(name));
            parts.is_some_and(|(a, (index, ..))| a.covers(index))
        };
        let before = (self.own_before.as_ref()).and_then(|(_, files)| name_of(files));
        let names = self.written.names.iter().filter(right).cloned();
        names.chain(before.map(str::to_owned)).collect()
    }

    /// Notes which `copy` of the state this process wrote the backup file `name` from.
    fn note_copy(&mut self, name: &str, copy: Option<u64>) {
        if self.written.copy != copy {
            self.written = Written {
                copy,
                names: VecDeque::new(),
            };
        }
        let names = &mut self.written.names;
        if !names.iter().any(|n| n == name) {
            names.push_back(name.to_owned());
        }
        while names.len() > COPIES_KNOWN {
            let _oldest = names.pop_front();
        }
    }

    /// Whether replica `peer`, which `note` was told, is to hear more: the states compared otherwise
    /// since, its present copy is known to be right only now, or so is the backup it `named`.
    fn has_news_for(&self, peer: NodeId, note: &BackupNote, named: Option<Named>) -> bool {
        let is_new = |now: &Agreed| {
            let told = note.agreed.get(&peer).filter(|told| told.copy == now.copy);
            let counts = |a: &Agreed| named.is_some_and(|b| a.proves(&b));
            told.is_none_or(|told| counts(now) && !counts(told))
        };
        self.states != note.states || self.led.get(&peer).is_some_and(is_new)
    }

    /// Keeps the good backup in this node's own directory, unless it knows a newer one of that copy of
    /// the state: a pass that began before may end later.
    fn wrote(&mut self, backup: Named, files: FileStamps) {
        let is_of_the_last = |b: &Named| b.copy.is_some() && b.copy == self.written.copy;
        let rank = |b: &Named| (is_of_the_last(b), b.at.index, b.at.written_at);
        if (self.own.as_ref()).is_none_or(|(own, _)| rank(own) <= rank(&backup)) {
            let before = self.own.replace((backup, files));
            if let Some(before) = before.filter(|(b, _)| self.proves(b)) {
                self.own_before = Some(before);
            }
        }
    }

    /// The last backup in this node's own directory that is known to be right.
    fn own_counted(&self) -> Option<BackupAt> {
        let own = (self.own.as_ref()).filter(|(b, _)| self.proves(b));
        own.or(self.own_before.as_ref()).map(|(b, _)| b.at)
    }

    /// The index up to which a backup in this node's own directory spares it a new one of its state at
    /// index `state`, of copy `copy`: at least where that is known to be right from, as one from before
    /// may not be. None does where the last is of another copy and none known to be right holds it.
    fn to_back_up(&self, copy: u64, state: u64) -> u64 {
        let is_held = self.own_counted().is_some_and(|b| b.index >= state);
        if self.written.copy != Some(copy) && !is_held {
            return u64::MAX;
        }
        let agreed = self.agreed.filter(|a| a.copy == copy);
        state.max(agreed.map_or(0, |a| a.from))
    }

    /// Notes at `now` whether the state at index `state` is in a backup up to index `saved`.
    fn is_saved(&mut self, state: u64, saved: Option<u64>, now: Instant) {
        let covers = |index: u64| saved.is_some_and(|s| s >= index);
        let _covered = self.unsaved.take_if(|(index, _)| covers(*index));
        if !covers(state) {
            let _since = self.unsaved.get_or_insert((state, now));
        }
    }

    /// The index the leader of the group of `status` told, while it is fresh at `now`.
    fn leader_index(&self, status: &Status, now: Instant) -> Option<u64> {
        let (leader, index, heard) = self.led_at?;
        let fresh = now.saturating_duration_since(heard) <= INDEX_FRESH_FOR;
        (fresh && status.leader == Some(leader)).then_some(index)
    }

    /// The newest backup of a node other than `me` that is still in the group of `status`: `me`
    /// knows its own, and nothing asks a node that left.
    fn newest_of_others(&self, me: NodeId, status: &Status) -> Option<BackupAt> {
        let mut others = status.voters.iter().chain(&status.learners);
        self.newest
            .filter(|b| b.node != me && others.any(|n| *n == b.node))
    }

    /// The newest backup of an entry after `index` that a node other than `me` in the group of `status`
    /// is known to have, and whether it is known to be right.
    fn newer_elsewhere(&self, me: NodeId, status: &Status, index: u64) -> Option<(BackupAt, bool)> {
        let right = self.newest_of_others(me, status);
        let is_other =
            |n: &NodeId| *n != me && status.voters.iter().chain(&status.learners).any(|m| m == n);
        let named = (self.named.newest.iter()).filter(|(n, _)| is_other(n));
        let newest = named.fold(right, |newest, (_, b)| newer(newest, Some(*b)))?;
        let is_right = right.is_some_and(|b| (b.node, b.index) == (newest.node, newest.index));
        (newest.index > index).then_some((newest, is_right))
    }

    /// The newest backup that holds the app's state at index `state`, which spares any other node to
    /// write one: `own`, or one of a node the leader heard of within [`SILENT_FOR`] of `now`.
    fn holding(
        &self,
        (me, status): (NodeId, &Status),
        state: u64,
        own: Option<BackupAt>,
        now: Instant,
    ) -> Option<BackupAt> {
        let heard = |at| now.saturating_duration_since(at) < SILENT_FOR;
        let counts = if status.is_leader {
            self.named_at.is_some_and(heard)
        } else {
            self.holds_all
        };
        let others = self.newest_of_others(me, status).filter(|_| counts);
        newer(others, own).filter(|b| b.index >= state)
    }

    /// `backup`, written when this node first heard of it if its time is ahead of the clock here:
    /// the clock of the node that wrote it cannot keep it new.
    fn dated(&self, backup: BackupAt, now: u64) -> BackupAt {
        if backup.written_at <= now {
            return backup;
        }
        let same = |b: &BackupAt| (b.node, b.index) == (backup.node, backup.index);
        let first = self.newest.filter(same).map_or(now, |b| b.written_at);
        BackupAt {
            written_at: first.min(now),
            ..backup
        }
    }

    /// Keeps what replica `peer` answered (`None`: nothing) at `now`, and gives it back without a
    /// backup of an entry after `last`, the end of the log: that one is of another log.
    fn answered(
        &mut self,
        peer: NodeId,
        last: u64,
        answer: &Answer,
        now: u64,
    ) -> Option<Option<BackupAt>> {
        let backup = answer.backup?.filter(|b| b.at.index <= last);
        self.found(peer, backup, now);
        // One that names none may only have started again: what it named before may still be there.
        if let Some(named) = backup {
            let at = BackupAt {
                node: peer,
                ..named.at
            };
            let _before = self.named.newest.insert(peer, at);
            let _new = self.named.in_this_lead.insert(peer);
        }
        Some(backup.map(|b| b.at))
    }

    /// One round's answer of the writer, asked with the state at index `state` here: its newest
    /// good backup, or `None` when it did not answer; `held`: some node's backup holds that state.
    /// Decides whether this leader backs the app up itself.
    fn heard(&mut self, state: u64, answer: Option<Option<BackupAt>>, held: bool) {
        let Some(backup) = answer else {
            if !held {
                self.stands_in = true;
                let _first = self.missing.get_or_insert((state, 0));
            }
            return;
        };
        let covers = |index: u64| backup.is_some_and(|b| b.index >= index);
        if covers(state) || self.missing.is_some_and(|(index, _)| covers(index)) {
            self.missing = None;
            self.stands_in = false;
        }
        if held || covers(state) {
            // While this leader stands in, the writer still has that entry to back up.
            let _found = self.missing.take_if(|_| !self.stands_in);
            return;
        }
        let (_, rounds) = self
            .missing
            .insert(self.missing.map_or((state, 0), |(i, n)| (i, n + 1)));
        self.stands_in |= *rounds >= ROUNDS_WITHOUT_A_BACKUP;
    }
}

/// The name of the backup file of `files`.
fn name_of(files: &FileStamps) -> Option<&str> {
    files[0].as_ref()?.0.file_name()?.to_str()
}

/// The log index of the last entry that `g`'s app applied: one of the group alone, as a new leader
/// begins with, moves nothing a backup is for. An app being filled names the group it came from, at
/// indexes of that one's log. `None` while an install holds the state, which a read would wait for.
pub(super) fn state_index(g: &Group<AppMachine>) -> Option<u64> {
    g.read_unless_installing(|m, applied| m.state.last_index.min(applied))
}

/// Which backups of `group` to name for a restore on this node, first the newest known to be right:
/// `own` is the newest here, `right_own` those here that are right, `right` the newest right one of
/// another node, and `in_doubt` one of another node at a later entry.
pub(crate) fn backup_choice(
    group: GroupId,
    own: &str,
    right_own: &BTreeSet<String>,
    right: Option<BackupAt>,
    in_doubt: Option<BackupAt>,
) -> String {
    // Two may be of one entry. The names begin with the index, in as many digits each.
    let right_own = (right_own.get(own).or(right_own.last())).map(String::as_str);
    let own_index = right_own
        .and_then(backup::parse_name)
        .map(|(index, ..)| index);
    let right = right.filter(|b| own_index.is_none_or(|index| b.index > index));
    let first = match (right, right_own) {
        (Some(right), _) => right.elsewhere(group),
        (None, Some(name)) => format!("{name} on this node"),
        (None, None) => "none".into(),
    };
    let mut said = format!("name the backup to restore. Known to be right: {first}.");
    if let Some(b) = in_doubt {
        let there = b.elsewhere(group);
        said.push_str(&format!(" At a later log entry but not known to be right: {there}. An election adds log entries too, so a later entry does not mean newer data."));
    }
    if right_own != Some(own) {
        said.push_str(&format!(" Not known to be right: {own} on this node."));
    } else if right.is_some() {
        said.push_str(&format!(" Older, and right too: {own} on this node."));
    }
    said
}

/// The newer of two backups of one group: at the higher index, then the one written last. Of two of
/// the same second every node takes the same.
fn newer(a: Option<BackupAt>, b: Option<BackupAt>) -> Option<BackupAt> {
    a.into_iter()
        .chain(b)
        .max_by_key(|b| (b.index, b.written_at, b.node))
}

/// The voter that backs up the group of `status`: the first that does not lead and whose state does
/// not `differ` from the leader's, in an order every node computes alike and that differs from group
/// to group. The leader when there is none.
fn writer(status: &Status, differ: &BTreeSet<NodeId>) -> Option<NodeId> {
    let leader = status.leader?;
    let place = |node: &NodeId| {
        let of = [status.group.to_be_bytes(), node.to_be_bytes()].concat();
        let hash = ring::digest::digest(&ring::digest::SHA256, &of);
        hash.as_ref().to_vec()
    };
    let counts = |v: &NodeId| *v != leader && !differ.contains(v);
    let others = status.voters.iter().copied().filter(counts);
    others.min_by_key(place).or(Some(leader))
}

/// What this node knows of the backups of the app groups it holds.
#[derive(Default)]
pub(super) struct AppBackups(Mutex<BTreeMap<GroupId, Known>>);

impl AppBackups {
    fn known(&self) -> MutexGuard<'_, BTreeMap<GroupId, Known>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forgets the groups not in `hosted`, the backups said to be on node `me` itself or on one that
    /// left, and what this node found as the leader of those that `writers`, the ones it leads and
    /// another node backs up, does not name.
    fn keep(
        &self,
        me: NodeId,
        hosted: &BTreeMap<GroupId, Status>,
        writers: &BTreeMap<GroupId, NodeId>,
    ) {
        let mut known = self.known();
        known.retain(|id, k| {
            let status = hosted.get(id);
            k.newest = status.and_then(|s| k.newest_of_others(me, s));
            if let Some(s) = status {
                k.retain(s);
            }
            if !status.is_some_and(|s| s.is_leader) {
                k.unsaved = None;
            }
            status.is_some()
        });
        for (_, k) in known.iter_mut().filter(|(id, _)| !writers.contains_key(id)) {
            (k.missing, k.stands_in) = (None, false);
        }
    }

    /// [`Known::states_under`] the leader of `status`.
    fn states(&self, status: &Status) -> States {
        let known = self.known();
        let known = known.get(&status.group);
        known.map_or_else(States::default, |k| k.states_under(status))
    }

    /// Whether this node leads the group of `status` and backs it up in its writer's place.
    fn stands_in(&self, status: &Status) -> bool {
        status.is_leader && (self.known().get(&status.group)).is_some_and(|k| k.stands_in)
    }

    /// [`Known::wrote`] of `group`, from the copy its file is noted with.
    fn wrote(&self, group: GroupId, at: BackupAt, files: FileStamps) {
        let mut known = self.known();
        let known = known.entry(group).or_default();
        let is_noted =
            name_of(&files).is_some_and(|name| known.written.names.iter().any(|n| n == name));
        let copy = known.written.copy.filter(|_| is_noted);
        known.wrote(Named { at, copy }, files);
    }

    /// [`Known::note_copy`] of `group`.
    pub(super) fn note_copy(&self, group: GroupId, name: &str, copy: Option<u64>) {
        (self.known().entry(group).or_default()).note_copy(name, copy);
    }

    /// Forgets the own backups whose files changed, and those `is_wrong` names. Looks at the files
    /// without the lock, which requests wait for: the disk may hang.
    fn forget_own(&self, is_wrong: impl Fn(GroupId, &BackupAt) -> bool) {
        let own = |(group, k): (&GroupId, &Known)| {
            let group = *group;
            let own = [k.own.clone(), k.own_before.clone()];
            own.into_iter().flatten().map(move |own| (group, own))
        };
        let all: Vec<_> = self.known().iter().flat_map(own).collect();
        for (group, looked_at) in all {
            let (backup, files) = &looked_at;
            if !is_wrong(group, &backup.at) && backup::are_unchanged(files) {
                continue;
            }
            if let Some(k) = self.known().get_mut(&group) {
                for own in [&mut k.own, &mut k.own_before] {
                    let _gone = own.take_if(|own| *own == looked_at);
                }
            }
        }
    }
}

/// What is left to one backup pass of [`CATCH_UP_PER_PASS`]: for the apps this node follows, and
/// for those it leads, whose turn others that are stuck must not take.
pub(super) struct CatchUp([Duration; 2]);

impl Default for CatchUp {
    fn default() -> Self {
        Self([CATCH_UP_PER_PASS; 2])
    }
}

impl CatchUp {
    /// Whether `caught_up` came true in the time left, which only one that did not uses up.
    async fn wait(&mut self, leads: bool, caught_up: impl Future<Output = bool>) -> bool {
        let began = Instant::now();
        let left = &mut self.0[usize::from(leads)];
        let caught_up = tokio::time::timeout(*left, caught_up)
            .await
            .unwrap_or(false);
        if !caught_up {
            *left = left.saturating_sub(began.elapsed());
        }
        caught_up
    }
}

impl Node {
    /// The node that backs up the app group of `status` while its backups come in time: its leader
    /// below [`Feature::FollowerBackups`].
    fn backup_writer(&self, status: &Status) -> Option<NodeId> {
        if self.feature_logged(Feature::FollowerBackups) {
            writer(status, &self.app_backups.states(status).differ)
        } else {
            status.leader
        }
    }

    /// The names of the backups of `app`'s group `group` here that are known to be right: the clean-up
    /// keeps the newest of them.
    pub(super) fn right_backups(&self, app: &str, group: GroupId) -> BTreeSet<String> {
        let hosted = self.hosted_even_empty(app).filter(|g| g.id() == group);
        let known = self.app_backups.known();
        let known = hosted.and_then(|g| known.get(&g.id()));
        known.map_or_else(BTreeSet::new, Known::right_names)
    }

    /// The replicas of `g` whose state differs from its leader's, as far as this node knows.
    pub(crate) fn states_differ(&self, g: &Group<AppMachine>) -> Option<Differs> {
        let states = self.app_backups.states(&g.status());
        (!states.differ.is_empty()).then_some(Differs {
            leader_confirmed: states.confirmed,
            nodes: states.differ,
        })
    }

    /// Why a restore of `g` from the newest backup in this node's own directory, `name` at `index`,
    /// needs that one named, and which there are: another may be the one to take.
    pub(crate) fn restore_needs_a_name(
        &self,
        g: &Group<AppMachine>,
        (index, name): (u64, &str),
    ) -> Option<String> {
        let (me, status) = (self.config.node_id, g.status());
        let (newer, hears, right, right_own) = {
            let known = self.app_backups.known();
            let known = known.get(&g.id());
            (
                known.and_then(|k| k.newer_elsewhere(me, &status, index)),
                known.is_some_and(|k| k.hears(&status, Instant::now())),
                known.and_then(|k| k.newest_of_others(me, &status)),
                known.map_or_else(BTreeSet::new, Known::right_names),
            )
        };
        let in_doubt = newer.and_then(|(b, is_right)| (!is_right).then_some(b));
        let why = match newer {
            Some((newer, true)) => format!("node {} has a newer one; ", newer.node),
            _ if !hears => "this node heard nothing lately of the app's backups on other nodes, or the app has no leader; ".into(),
            Some(_) => String::new(),
            None if right_own.contains(name) => return None,
            None => {
                let differs = self.states_differ(g).map_or_else(String::new, |d| {
                    format!(
                        "; the replicas' states differ (nodes {:?} from the leader's)",
                        d.nodes
                    )
                });
                format!("no majority of the replicas is known yet to have had the state this node's newest holds{differs}; ")
            }
        };
        let choice = backup_choice(g.id(), name, &right_own, right, in_doubt);
        Some(format!("{why}{choice}"))
    }

    /// [`Known::to_back_up`] of `g`.
    pub(super) fn state_to_back_up(&self, g: &Group<AppMachine>) -> u64 {
        let (copy, state) = (g.copy_mark(), state_index(g));
        let known = self.app_backups.known();
        (known.get(&g.id()).zip(state)).map_or(u64::MAX, |(k, state)| k.to_back_up(copy, state))
    }

    /// The node that backs up app group `g` now: its leader in the writer's place, else the one
    /// whose backup holds all of the app until that changes, else its writer ([`writer`]).
    fn backs_up_now(&self, g: &Group<AppMachine>) -> Option<NodeId> {
        let status = g.status();
        let writer = self.backup_writer(&status)?;
        if self.app_backups.stands_in(&status) {
            return Some(self.config.node_id);
        }
        if !self.feature_logged(Feature::FollowerBackups) {
            return Some(writer);
        }
        Some(self.holding_backup(g, &status).map_or(writer, |b| b.node))
    }

    /// The backup of `g` that spares every other node to write one, as far as this node knows.
    fn holding_backup(&self, g: &Group<AppMachine>, status: &Status) -> Option<BackupAt> {
        let own = (self.own_counted(g)).filter(|b| b.index <= g.applied());
        let (me, state) = (self.config.node_id, state_index(g)?);
        let known = self.app_backups.known();
        let known = known.get(&g.id())?;
        known.holding((me, status), state, own, Instant::now())
    }

    /// Whether this node backs up app group `g`.
    pub(super) fn backs_app_up(&self, g: &Group<AppMachine>) -> bool {
        self.backs_up_now(g) == Some(self.config.node_id)
    }

    /// The index of `g`'s backup at `at`, if it holds the app's state here, and this node leads or
    /// the leader told of nothing later. A new state needs the leader asked: it may have backed up a
    /// later one since.
    pub(super) fn idle_since_backup(&self, at: &Path, g: &Group<AppMachine>) -> Option<u64> {
        let status = g.status();
        let told = |k: &Known| k.leader_index(&status, Instant::now());
        let applied = g.applied();
        let led_at = if status.is_leader {
            applied
        } else {
            self.app_backups.known().get(&g.id()).and_then(told)?
        };
        if led_at > applied {
            return None;
        }
        let state = self.state_to_back_up(g);
        off_workers(|| self.backups_written.holds(at, g.id(), state))
    }

    /// Whether this node asks how far `g` is before it backs its app up. Its leader asks unless it is
    /// the writer, as the others may have replaced one cut off, or when asked for `everything`.
    pub(super) fn asks_before_backup(&self, g: &Group<AppMachine>, everything: bool) -> bool {
        let status = g.status();
        let others = status.voters.iter().any(|v| *v != self.config.node_id);
        everything || !status.is_leader || (others && self.feature_logged(Feature::FollowerBackups))
    }

    /// When a backup of `g` at `index`, begun at `began`, says it was written: not before one of an
    /// earlier entry this node knows of, so that it is the later one also where that began after it.
    pub(super) fn dated_backup(&self, group: GroupId, index: u64, began: u64) -> u64 {
        let known = self.app_backups.known();
        let newest = known.get(&group).and_then(|k| k.newest);
        let earlier = newest.filter(|b| b.index < index);
        earlier.map_or(began, |b| began.max(b.written_at))
    }

    /// Whether this node applied what the leader of `app`'s group `g` confirms now, waiting for it
    /// as long as `pass` has time left.
    pub(super) async fn caught_up_to_back_up(
        &self,
        app: &str,
        g: &Group<AppMachine>,
        pass: &mut CatchUp,
    ) -> bool {
        pass.wait(g.status().is_leader, async {
            let Some(index) = self.app_read_round(g, app).await else {
                return false;
            };
            g.wait_applied(index, self.config.read_wait).await
        })
        .await
    }

    /// The last good backup of app group `g` in this node's own directory, while the cluster key's
    /// copy there is good.
    pub(super) fn own_named(&self, g: &Group<AppMachine>) -> Option<Named> {
        let opens = self.backups_checked().is_none_or(|c| c.key_copy.good);
        let known = self.app_backups.known();
        let own = known.get(&g.id()).and_then(|k| k.own.as_ref());
        own.filter(|_| opens).map(|(backup, _)| *backup)
    }

    /// [`Self::own_named`], or the one before, that is known to be right. Below
    /// [`Feature::FollowerBackups`], where the leader alone writes, any.
    fn own_counted(&self, g: &Group<AppMachine>) -> Option<BackupAt> {
        let own = self.own_named(g)?;
        if !self.feature_logged(Feature::FollowerBackups) {
            return Some(own.at);
        }
        (self.app_backups.known().get(&g.id())).and_then(Known::own_counted)
    }

    /// Keeps the good backup of `app` that `checked` found, if any.
    pub(super) fn keep_own_backup(&self, app: &str, checked: &Checked) {
        let Some(found) = checked.groups.get(app) else {
            return;
        };
        let good = checked.good_backup(app, found.group());
        if let Some(((index, written_at), files)) = good.zip(found.files()) {
            let backup = BackupAt {
                node: self.config.node_id,
                index,
                written_at,
            };
            self.app_backups.wrote(found.group(), backup, files.clone());
        }
    }

    /// Keeps the good backups of apps that `checked` found, and forgets those that are good no more.
    /// One of an app the pass did not cover, or could not write another of, stays.
    pub(super) fn keep_own_backups(&self, checked: &Checked) {
        let of_group: HashMap<GroupId, &CheckedGroup> =
            checked.groups.values().map(|g| (g.group(), g)).collect();
        self.app_backups.forget_own(|group, own| {
            (of_group.get(&group)).is_some_and(|g| g.disproves(own.index, own.written_at))
        });
        for (app, found) in &checked.groups {
            if self.app_group(found.group()).is_some() {
                self.keep_own_backup(app, checked);
            }
        }
    }

    /// Who backs up app group `g`, and its newest good backup, as far as this node knows. Nothing of
    /// a copy the app's record does not name, which may not hear of newer ones.
    pub(crate) fn app_backup(&self, g: &Group<AppMachine>) -> (Option<NodeId>, Option<BackupAt>) {
        if !self.serves_app(g) {
            return (None, None);
        }
        let own = self.own_counted(g);
        let status = g.status();
        let now = self.backs_up_now(g);
        let known = self.app_backups.known();
        let known = known.get(&g.id());
        let told = known.and_then(|k| k.by).filter(|_| !status.is_leader);
        (
            told.or(now),
            newer(
                known.and_then(|k| k.newest_of_others(self.config.node_id, &status)),
                own,
            ),
        )
    }

    /// The app groups this node leads and another node backs up, each with that node. Forgets what
    /// it knows of groups it does not hold, and what it found as the leader of others.
    pub(super) fn other_backup_writers(&self) -> BTreeMap<GroupId, NodeId> {
        let me = self.config.node_id;
        let hosted: BTreeMap<GroupId, Status> = self
            .apps
            .read()
            .map(|a| a.iter().map(|(id, g)| (*id, g.status())).collect())
            .unwrap_or_default();
        let writers: BTreeMap<GroupId, NodeId> = (hosted.iter().filter(|(_, s)| s.is_leader))
            .filter_map(|(id, s)| Some((*id, self.backup_writer(s)?)))
            .filter(|(_, writer)| *writer != me)
            .collect();
        self.app_backups.keep(me, &hosted, &writers);
        writers
    }

    /// What this node, as their leader, tells the replicas of the app groups among `groups`.
    pub(super) fn backup_notes(&self, groups: &[GroupId]) -> BTreeMap<GroupId, BackupNote> {
        let note = |id: &GroupId| {
            let g = self.app_group(*id)?;
            // The lead may have gone since the round began.
            let status = Some(g.status()).filter(|s| s.is_leader)?;
            let (by, newest) = self.app_backup(&g);
            let holds_all =
                !self.app_backups.stands_in(&status) && self.holding_backup(&g, &status).is_some();
            let (states, agreed, named, sent) = {
                let mut known = self.app_backups.known();
                let known = known.entry(*id).or_default();
                known.holds_all = holds_all;
                known.tells(self.config.node_id, &status)
            };
            Some((
                *id,
                BackupNote {
                    by: by?,
                    newest,
                    index: state_index(&g),
                    holds_all,
                    named,
                    states,
                    agreed,
                    sent,
                },
            ))
        };
        groups.iter().filter_map(note).collect()
    }

    /// The groups of those `told` replica `peer` whose states compared otherwise since, or in which the
    /// backup it `named` is known to be right only now.
    pub(super) fn compared_since(
        &self,
        peer: NodeId,
        told: &BTreeMap<GroupId, BackupNote>,
        named: &BTreeMap<GroupId, Named>,
    ) -> Vec<GroupId> {
        let known = self.app_backups.known();
        let is_new = |(id, note): &(&GroupId, &BackupNote)| {
            let known = known.get(id);
            known.is_some_and(|k| k.has_news_for(peer, note, named.get(id).copied()))
        };
        (told.iter().filter(is_new)).map(|(id, _)| *id).collect()
    }

    /// Keeps what `leader` told of the app groups it leads.
    pub(crate) fn note_backups(&self, leader: NodeId, ask: &super::digests::DigestsAsk) {
        for id in &ask.groups {
            if let (Some(note), Some(g)) = (ask.backups.get(id), self.app_group(*id)) {
                let mut known = self.app_backups.known();
                known.entry(*id).or_default().told(
                    (self.config.node_id, g.copy_mark()),
                    &g.status(),
                    leader,
                    note.clone(),
                    now_secs(),
                );
            }
        }
    }

    /// Ends a round of app group `group` with `ours` and what each replica answered, which `writer`
    /// backs up: how their states compare, and with that which of their backups count. Nothing of one
    /// begun in another `term`: a lead between may have found what this one does not know.
    pub(super) fn end_round(
        &self,
        (group, term): (GroupId, u64),
        writer: Option<NodeId>,
        ours: &Digests,
        answers: &BTreeMap<NodeId, Answer>,
    ) {
        let Some(g) = self.app_group(group) else {
            return;
        };
        let status = g.status();
        if !status.is_leader || status.term != term {
            return;
        }
        let theirs = (answers.iter()).filter_map(|(peer, a)| Some((*peer, a.digests.as_ref()?)));
        let last = status.last_log.unwrap_or(ours.applied.index);
        let writers = {
            let mut known = self.app_backups.known();
            let known = known.entry(group).or_default();
            known.judge(self.config.node_id, &status, ours, &theirs.collect());
            known.ended_round(self.config.node_id, &status, answers, Instant::now());
            let mut writers = None;
            for (peer, answer) in answers {
                let named = known.answered(*peer, last, answer, now_secs());
                // Another writes from now on in place of one that differs.
                if writer == Some(*peer) && !known.states.differ.contains(peer) {
                    writers = Some(named);
                }
            }
            writers
        };
        // Whether it writes is judged by what it names, before that is known to be right.
        if let Some((state, named)) = state_index(&g).zip(writers) {
            let held = self.holding_backup(&g, &status).is_some();
            let mut known = self.app_backups.known();
            let known = known.entry(group).or_default();
            known.heard(state.min(ours.applied.index), named, held);
        }
    }

    /// Notes of every app this node leads whether a good backup it knows of holds its state.
    pub(super) fn note_unsaved(&self) {
        let led: Vec<_> = (self.apps.read())
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default();
        // One without an entry of its own has nothing to back up.
        for g in led.iter().filter(|g| g.status().is_leader) {
            let Some(state) = state_index(g).filter(|state| *state > 0) else {
                continue;
            };
            let saved = self.app_backup(g).1;
            let mut known = self.app_backups.known();
            let known = known.entry(g.id()).or_default();
            known.is_saved(state, saved.map(|b| b.index), Instant::now());
        }
    }

    /// How many apps this node leads whose state was in no good backup for [`UNSAVED_FOR`].
    pub(crate) fn apps_without_backup(&self) -> u64 {
        let known = self.app_backups.known();
        let long = |k: &&Known| k.unsaved.is_some_and(|(_, at)| at.elapsed() >= UNSAVED_FOR);
        known.values().filter(long).count() as u64
    }

    /// How many apps this node leads and backs up in their writer's place.
    pub(crate) fn backups_stood_in(&self) -> u64 {
        let known = self.app_backups.known();
        known.values().filter(|k| k.stands_in).count() as u64
    }
}

#[cfg(test)]
mod model;

#[cfg(test)]
mod tests {
    use calimero_log::{CopyMark, DigestAt, DIGEST_VERSION};

    use super::*;

    /// The copy of its state a node holds in these tests.
    const COPY: u64 = 7;

    fn agreed(from: u64, to: u64) -> Agreed {
        Agreed {
            copy: COPY,
            from,
            to,
            doubt: 0,
        }
    }

    /// `backup` as its node names it, written from [`COPY`].
    fn of_copy(backup: Option<BackupAt>) -> Option<Named> {
        backup.map(|at| Named {
            at,
            copy: Some(COPY),
        })
    }

    /// The answer of a replica that names `backup`.
    fn named(backup: Option<BackupAt>) -> Answer {
        Answer {
            digests: Some(digests(COPY, 16, &[])),
            backup: Some(of_copy(backup)),
        }
    }

    /// A leader that found nodes 1 to 3 right at every entry up to 200.
    fn all_right() -> Known {
        Known {
            led: [1, 2, 3].map(|n| (n, agreed(0, 200))).into(),
            ..Known::default()
        }
    }

    fn at(index: u64) -> Option<BackupAt> {
        Some(BackupAt {
            node: 2,
            index,
            written_at: index,
        })
    }

    fn status(group: GroupId, leader: Option<NodeId>, voters: &[NodeId]) -> Status {
        Status {
            group,
            leader,
            is_leader: false,
            term: 1,
            last_log: None,
            applied: 0,
            voters: voters.to_vec(),
            learners: vec![9],
            stopped: None,
            restarts: 0,
            holds_broken: 0,
        }
    }

    fn led(leader: Option<NodeId>) -> Status {
        status(5, leader, &[1, 2, 3])
    }

    #[test]
    fn the_writers_are_spread_over_the_voters_that_do_not_lead() {
        let mut writes = BTreeMap::<NodeId, u32>::new();
        for group in 1..=300 {
            let by = writer(&status(group, Some(1), &[1, 2, 3]), &BTreeSet::new()).unwrap();
            assert_eq!(
                writer(&status(group, Some(1), &[3, 2, 1]), &BTreeSet::new()),
                Some(by)
            );
            *writes.entry(by).or_default() += 1;
            // The one after it takes over while it leads itself, and hands back after.
            let next = writer(&status(group, Some(by), &[1, 2, 3]), &BTreeSet::new()).unwrap();
            assert_ne!(next, by);
        }
        assert_eq!(writes.keys().copied().collect::<Vec<_>>(), [2, 3]);
        assert!(writes.values().all(|n| *n > 100), "{writes:?}");
    }

    #[test]
    fn a_lone_voter_backs_its_group_up_and_nobody_one_without_a_leader() {
        assert_eq!(writer(&status(5, Some(1), &[1]), &BTreeSet::new()), Some(1));
        assert_eq!(writer(&status(5, None, &[1, 2, 3]), &BTreeSet::new()), None);
    }

    #[test]
    fn the_leader_stands_in_two_rounds_after_an_entry_no_backup_covers() {
        let mut k = Known::default();
        for (applied, backup, stands_in) in [
            (10, at(10), false),
            (20, at(10), false),
            (30, at(19), false),
            (40, at(19), true),
            (50, at(19), true),
            // The entry it waited for is covered, a newer one not yet.
            (60, at(20), false),
            (70, at(60), false),
            (70, None, false),
            (70, None, true),
            (70, at(70), false),
        ] {
            k.heard(applied, Some(backup), false);
            assert_eq!(k.stands_in, stands_in, "applied {applied}, {backup:?}");
        }
    }

    #[test]
    fn the_leader_stands_in_for_a_writer_that_does_not_answer_until_its_backup_is_there() {
        let mut k = Known::default();
        k.heard(10, None, false);
        assert!(k.stands_in);
        k.heard(10, Some(at(9)), false);
        assert!(k.stands_in);
        k.heard(10, Some(at(9)), true);
        assert!(k.stands_in, "its own backup holds all by now");
        k.heard(12, Some(at(10)), false);
        assert!(!k.stands_in);
    }

    #[test]
    fn a_writer_that_is_back_ends_the_standing_in_with_the_first_entry_it_owed() {
        let mut k = Known::default();
        k.heard(10, None, false);
        k.heard(11, Some(at(9)), true);
        assert!(k.stands_in);
        k.heard(12, Some(at(10)), true);
        assert!(!k.stands_in, "though the leader's own backup is newer");
    }

    /// The writer is silent for three minutes of a write a minute; each node's pass and the write come
    /// at any second between two rounds of the leader.
    #[test]
    fn a_leader_soon_stands_in_no_longer_however_the_passes_and_rounds_fall() {
        let seconds = || (1..60).step_by(4);
        for (leads, follows, writes) in
            seconds().flat_map(|a| seconds().flat_map(move |b| seconds().map(move |c| (a, b, c))))
        {
            let (mut k, mut stood_in) = (Known::default(), false);
            let (mut state, mut leaders, mut writers) = (10, 0, 10);
            for now in 0..20 * 60 {
                let silent = now < 3 * 60;
                state += u64::from(now % 60 == writes);
                if now % 60 == leads && k.stands_in {
                    leaders = state;
                }
                if now % 60 == follows && !silent {
                    writers = state;
                }
                if now % 60 == 0 {
                    k.heard(state, (!silent).then(|| at(writers)), leaders >= state);
                    stood_in |= k.stands_in;
                    let timing = (leads, follows, writes);
                    assert!(now < 6 * 60 || !k.stands_in, "{timing:?} at {now} s");
                }
            }
            assert!(stood_in);
        }
    }

    #[test]
    fn the_leader_waits_for_no_writer_while_another_nodes_backup_holds_all() {
        let mut k = Known::default();
        for _ in 0..4 {
            k.heard(10, Some(None), true);
            k.heard(10, None, true);
        }
        assert!(!k.stands_in);
        // Counted from the first state that none holds.
        for stands_in in [false, false, true] {
            k.heard(11, Some(None), false);
            assert_eq!(k.stands_in, stands_in);
        }
    }

    #[test]
    fn a_backup_that_holds_all_spares_the_others_one_for_an_hour_of_silence() {
        let leads = |is_leader| Status {
            is_leader,
            ..status(1, Some(1), &[1, 2, 3])
        };
        let mut k = all_right();
        k.found(2, of_copy(at(10)), 100);
        let named_at = k.named_at.unwrap();
        let by = |k: &Known, own, state, silent| {
            let holding = k.holding((1, &leads(true)), state, own, named_at + silent);
            holding.map(|b| b.node)
        };
        let minute = Duration::from_secs(60);
        assert_eq!(by(&k, None, 10, 59 * minute), Some(2));
        assert_eq!(by(&k, None, 10, 60 * minute), None);
        assert_eq!(by(&k, None, 11, minute), None, "an entry it does not hold");
        let own = at(10).map(|b| BackupAt { node: 1, ..b });
        assert_eq!(by(&k, own, 10, 60 * minute), Some(1));
        k.found(3, None, 100);
        assert_eq!(k.named_at, Some(named_at), "another node's word");
        k.found(2, None, 100);
        assert_eq!(by(&k, None, 10, minute), None, "it has none any more");
    }

    #[test]
    fn a_follower_is_spared_a_backup_only_on_the_leaders_word() {
        let status = status(5, Some(1), &[1, 2, 3]);
        let mut k = Known::default();
        for holds_all in [true, false] {
            let note = BackupNote {
                by: 2,
                newest: at(7),
                index: Some(7),
                holds_all,
                named: LastNamed::default(),
                states: States::default(),
                agreed: BTreeMap::new(),
                sent: (1, 1),
            };
            k.told((9, COPY), &status, 1, note, 100);
            let holding = k.holding((3, &status), 7, None, Instant::now());
            assert_eq!(holding.is_some(), holds_all);
        }
    }

    #[test]
    fn a_backup_of_an_entry_the_log_does_not_have_does_not_count() {
        let mut k = all_right();
        assert_eq!(k.answered(2, 12, &named(at(13)), 100), Some(None));
        assert_eq!(k.newest, None);
        assert_eq!(k.answered(2, 12, &named(at(12)), 100), Some(at(12)));
        assert_eq!(k.newest, at(12));
        assert_eq!(k.answered(2, 12, &Answer::default(), 100), None);
        assert_eq!(k.newest, at(12));
    }

    #[test]
    fn a_node_names_no_backup_of_its_own_from_hearsay_nor_one_of_a_node_that_left() {
        let mut k = all_right();
        k.found(2, of_copy(at(7)), 100);
        let of = |me, voters: &[NodeId]| k.newest_of_others(me, &status(5, Some(1), voters));
        assert_eq!(of(1, &[1, 2, 3]), at(7));
        assert_eq!(of(2, &[1, 2, 3]), None);
        assert_eq!(of(1, &[1, 3]), None);
    }

    #[test]
    fn a_backup_said_to_be_this_nodes_own_hides_none_of_another_node() {
        let backups = AppBackups::default();
        let hosted = [(1, status(1, Some(1), &[1, 2, 3]))].into();
        let found = |node, index| {
            let mut known = backups.known();
            let k = known.entry(1).or_insert_with(all_right);
            k.found(node, of_copy(at(index)), 100);
            k.newest.map(|b| b.index)
        };
        assert_eq!(found(1, 110), Some(110));
        backups.keep(1, &hosted, &BTreeMap::new());
        assert_eq!(found(2, 100), Some(100));
    }

    #[test]
    fn an_own_backup_is_looked_at_without_the_lock_and_only_that_one_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let (backups, file) = (AppBackups::default(), dir.path().join("f"));
        std::fs::write(&file, b"x").unwrap();
        let files = || [backup::stamp(file.clone()), backup::stamp(file.clone())];
        let own = |group| backups.known().get(&group).unwrap().own.clone();
        let own = |group| own(group).map(|(b, _)| b.at.index);
        for group in [1, 2] {
            backups.wrote(group, at(7).unwrap(), files());
        }
        backups.forget_own(|group, _| {
            assert!(backups.0.try_lock().is_ok(), "requests wait for it");
            if group == 1 {
                backups.wrote(1, at(8).unwrap(), files());
            }
            true
        });
        assert_eq!((own(1), own(2)), (Some(8), None));
        // Nor does one that a pass from before found take its place.
        backups.wrote(1, at(7).unwrap(), files());
        assert_eq!(own(1), Some(8));
        std::fs::write(&file, b"changed").unwrap();
        backups.forget_own(|_, _| false);
        assert_eq!(own(1), None);
    }

    #[test]
    fn a_node_believes_only_the_groups_leader() {
        let note = BackupNote {
            by: 2,
            newest: at(7),
            index: Some(9),
            holds_all: false,
            named: LastNamed::default(),
            states: States::default(),
            agreed: BTreeMap::new(),
            sent: (1, 1),
        };
        let status = status(5, Some(1), &[1, 2, 3]);
        let mut k = Known::default();
        k.told((9, COPY), &status, 3, note.clone(), 100);
        assert_eq!((k.by, k.newest), (None, None));
        k.told((9, COPY), &status, 1, note, 100);
        assert_eq!((k.by, k.newest), (Some(2), at(7)));
    }

    #[test]
    fn a_leaders_index_counts_for_two_rounds_and_only_while_it_leads() {
        let led_by = |leader| status(5, Some(leader), &[1, 2, 3]);
        let note = |index| BackupNote {
            by: 2,
            newest: None,
            index,
            holds_all: false,
            named: LastNamed::default(),
            states: States::default(),
            agreed: BTreeMap::new(),
            sent: (1, 1),
        };
        let mut k = Known::default();
        assert_eq!(k.leader_index(&led_by(1), Instant::now()), None);
        k.told((9, COPY), &led_by(1), 1, note(Some(9)), 100);
        let heard = k.led_at.unwrap().2;
        let two_rounds = 2 * DIGEST_COMPARE_EVERY;
        let fresh = heard + two_rounds - DIGEST_WAIT;
        assert_eq!(k.leader_index(&led_by(1), fresh), Some(9));
        assert_eq!(k.leader_index(&led_by(1), heard + two_rounds), None);
        assert_eq!(k.leader_index(&led_by(3), heard), None);
        // A leader on a release that does not tell it.
        k.told((9, COPY), &led_by(1), 1, note(None), 100);
        assert_eq!(k.leader_index(&led_by(1), heard), None);
    }

    #[test]
    fn a_backup_a_node_has_no_more_is_not_the_newest() {
        let mut k = all_right();
        let claimed = at(7).map(|b| BackupAt { node: 9, ..b });
        k.found(2, of_copy(claimed), 100);
        k.found(3, None, 100);
        assert_eq!(k.newest, at(7));
        k.found(2, of_copy(at(5)), 100);
        assert_eq!(k.newest, at(5));
        k.found(2, None, 100);
        assert_eq!(k.newest, None);

        let status = status(5, Some(1), &[1, 2, 3]);
        for newest in [at(7), None] {
            k.told(
                (9, COPY),
                &status,
                1,
                BackupNote {
                    by: 2,
                    newest,
                    index: None,
                    holds_all: false,
                    named: LastNamed::default(),
                    states: States::default(),
                    agreed: BTreeMap::new(),
                    sent: (1, 1),
                },
                100,
            );
            assert_eq!(k.newest, newest);
        }
    }

    #[test]
    fn a_backup_from_a_clock_ahead_grows_old_from_when_it_was_first_heard_of() {
        let ahead = |index| {
            Some(BackupAt {
                node: 2,
                index,
                written_at: 9_000,
            })
        };
        let written = |k: &Known| k.newest.unwrap().written_at;
        let status = status(5, Some(1), &[1, 2, 3]);
        let (mut leader, mut other) = (all_right(), Known::default());
        for now in [100, 160, 220] {
            leader.found(2, of_copy(ahead(7)), now);
            let newest = ahead(7);
            other.told(
                (9, COPY),
                &status,
                1,
                BackupNote {
                    by: 2,
                    newest,
                    index: None,
                    holds_all: false,
                    named: LastNamed::default(),
                    states: States::default(),
                    agreed: BTreeMap::new(),
                    sent: (1, 1),
                },
                now,
            );
            assert_eq!((written(&leader), written(&other)), (100, 100));
        }
        leader.found(2, of_copy(ahead(8)), 280);
        assert_eq!(written(&leader), 280);
    }

    #[test]
    fn a_node_forgets_groups_it_dropped_and_its_standing_in_where_it_leads_no_more() {
        let backups = AppBackups::default();
        for group in [1, 2, 3] {
            let mut known = backups.known();
            let k = known.entry(group).or_default();
            k.led = all_right().led;
            k.found(2, of_copy(at(7)), 100);
            k.heard(10, None, false);
        }
        let hosted = [1, 2].map(|g| (g, status(g, Some(1), &[1, 2, 3])));
        let leads = Status {
            is_leader: true,
            ..hosted[0].1.clone()
        };
        assert!(backups.stands_in(&leads));
        assert!(!backups.stands_in(&hosted[0].1), "another node leads it");
        backups.keep(1, &hosted.into(), &[(1, 2)].into());
        let known = backups.known();
        let left = known.iter().map(|(g, k)| (*g, k.newest, k.stands_in));
        assert_eq!(
            left.collect::<Vec<_>>(),
            [(1, at(7), true), (2, at(7), false)]
        );
    }

    #[tokio::test]
    async fn the_apps_that_do_not_catch_up_share_one_wait() {
        let mut pass = CatchUp([Duration::from_millis(50); 2]);
        let slow = || async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            true
        };
        for _ in 0..4 {
            assert!(pass.wait(false, slow()).await);
        }
        assert!(!pass.wait(false, std::future::pending()).await);
        assert!(!pass.wait(false, slow()).await);
        // They leave those this node leads their time.
        assert!(pass.wait(true, slow()).await);
    }

    #[test]
    fn the_newest_backup_is_at_the_highest_index_and_of_those_the_last_written() {
        let later = |index, written_at| {
            Some(BackupAt {
                node: 3,
                index,
                written_at,
            })
        };
        assert_eq!(newer(at(5), later(4, 9)), at(5));
        assert_eq!(newer(at(5), later(5, 9)), later(5, 9));
        assert_eq!(newer(None, at(5)), at(5));
        assert_eq!(newer(at(5), None), at(5));
    }

    #[test]
    fn the_writer_is_a_voter_whose_state_does_not_differ() {
        let status = status(5, Some(1), &[1, 2, 3]);
        let first = writer(&status, &BTreeSet::new()).unwrap();
        assert_eq!(writer(&status, &BTreeSet::from([first])), Some(5 - first));
        assert_eq!(writer(&status, &BTreeSet::from([2, 3])), Some(1));
    }

    #[test]
    fn a_leader_waits_anew_for_the_writer_each_time_it_takes_the_lead() {
        let mut k = Known::default();
        k.leads(1, &led(Some(1)));
        k.heard(10, None, false);
        let after = Status {
            term: 3,
            ..led(Some(1))
        };
        k.leads(1, &after);
        k.heard(10, Some(None), false);
        assert!(!k.stands_in);
    }

    #[test]
    fn a_silent_writers_backup_ends_the_standing_in_though_the_leaders_own_held_all_meanwhile() {
        let mut k = Known::default();
        k.heard(10, None, false);
        k.heard(10, None, true);
        assert!(k.stands_in, "silent still");
        k.heard(10, Some(at(10)), true);
        assert!(!k.stands_in);
    }

    #[test]
    fn an_entry_is_unsaved_since_the_first_round_no_good_backup_held_it() {
        let (mut k, began) = (Known::default(), Instant::now());
        let at = |minute: u64| began + Duration::from_secs(60 * minute);
        for (minute, state, saved, since) in [
            (0, 5, None, Some(0)),
            (1, 6, None, Some(0)),
            (2, 7, Some(5), Some(2)),
            (3, 8, Some(6), Some(2)),
            (4, 8, Some(8), None),
        ] {
            k.is_saved(state, saved, at(minute));
            assert_eq!(k.unsaved.map(|(_, i)| i), since.map(at), "minute {minute}");
        }
    }

    /// Digests of copy `copy` at every sixteenth entry up to `applied`, another state's at those in `wrong`.
    fn digests(copy: u64, applied: u64, wrong: &[u64]) -> Digests {
        let at = |index: u64| {
            let state = if wrong.contains(&index) { copy } else { 0 };
            DigestAt {
                index,
                digest: StateDigest::from_bytes(
                    &[index.to_be_bytes(), state.to_be_bytes()].concat(),
                ),
            }
        };
        Digests {
            version: DIGEST_VERSION,
            applied: at(applied),
            recorded: (16..=applied).step_by(16).map(at).collect(),
            copy: Some(CopyMark {
                id: copy,
                same_from: applied,
            }),
        }
    }

    /// A round of node 1, which leads `voters`, with the digests of itself and the others that answer.
    fn round(k: &mut Known, voters: &[NodeId], ours: &Digests, theirs: &[(NodeId, &Digests)]) {
        let status = status(5, Some(1), voters);
        k.judge(1, &status, ours, &theirs.iter().copied().collect());
    }

    /// Where the rounds of this lead found `node` right.
    fn right(k: &Known, node: NodeId) -> Option<(u64, u64)> {
        k.led.get(&node).map(|a| (a.from, a.to))
    }

    #[test]
    fn a_range_grows_with_each_round_that_finds_no_difference() {
        let mut k = Known::default();
        let at = |copy, applied| digests(copy, applied, &[]);
        round(&mut k, &[1, 2, 3], &at(1, 20), &[(2, &at(2, 35))]);
        assert!(k.led.is_empty(), "nobody looked at entry 16 before");
        round(
            &mut k,
            &[1, 2, 3],
            &at(1, 50),
            &[(2, &at(2, 50)), (3, &at(3, 40))],
        );
        assert_eq!(
            (right(&k, 1), right(&k, 2)),
            (Some((32, 50)), Some((48, 50)))
        );
        assert_eq!(right(&k, 3), None);
        assert_eq!(k.agreed.map(|a| (a.from, a.to)), Some((32, 50)), "its own");
        assert!(k.states.confirmed);
        // Nobody answers: what was found stays.
        round(&mut k, &[1, 2, 3], &at(1, 90), &[]);
        assert_eq!(
            (right(&k, 1), right(&k, 2)),
            (Some((32, 50)), Some((48, 50)))
        );
        assert!(!k.states.confirmed);
    }

    /// Node 3 is wrong at entries 32 and 48, and right again at 64.
    #[test]
    fn a_difference_ends_a_range_and_the_next_begins_after_it() {
        let mut k = Known::default();
        let (right_at, wrong) = (|copy, applied| digests(copy, applied, &[]), &[32, 48][..]);
        let three = |applied| digests(3, applied, wrong);
        round(
            &mut k,
            &[1, 2, 3],
            &right_at(1, 16),
            &[(2, &right_at(2, 16)), (3, &three(16))],
        );
        assert_eq!(right(&k, 3), Some((16, 16)));
        round(
            &mut k,
            &[1, 2, 3],
            &right_at(1, 48),
            &[(2, &right_at(2, 48)), (3, &three(48))],
        );
        assert_eq!((right(&k, 2), right(&k, 3)), (Some((16, 48)), None));
        assert_eq!(k.states.differ, BTreeSet::from([3]));
        for applied in [64, 80] {
            let (one, two) = (right_at(1, applied), right_at(2, applied));
            round(&mut k, &[1, 2, 3], &one, &[(2, &two), (3, &three(applied))]);
            assert_eq!(right(&k, 3), Some((64, applied)));
        }
    }

    /// Node 3 is wrong at entry 20 alone, which no round after sees any more.
    #[test]
    fn a_difference_a_round_found_is_in_no_range_of_a_later_one() {
        let mut k = Known::default();
        for (applied, found) in [(18, Some((18, 18))), (20, None), (22, Some((22, 22)))] {
            let [one, two] = [1, 2].map(|n| digests(n, applied, &[]));
            let three = digests(3, applied, &[20]);
            round(&mut k, &[1, 2, 3], &one, &[(2, &two), (3, &three)]);
            assert_eq!(right(&k, 3), found);
        }
    }

    /// Node 2 had another state at the last entry of an idle app, and starts again with the right one.
    #[test]
    fn a_leader_in_doubt_at_an_entry_is_right_there_once_a_majority_agrees() {
        let mut k = Known::default();
        let one = digests(1, 16, &[]);
        round(&mut k, &[1, 2], &one, &[(2, &digests(2, 16, &[16]))]);
        assert_eq!(right(&k, 1), None);
        round(&mut k, &[1, 2], &one, &[(2, &digests(8, 16, &[]))]);
        assert_eq!(
            (right(&k, 1), right(&k, 2)),
            (Some((16, 16)), Some((16, 16)))
        );
    }

    /// Nobody can say which of the two is right, also while the third is silent.
    #[test]
    fn a_leader_one_replica_differs_from_is_right_only_where_a_majority_agrees() {
        let (one, two) = (digests(1, 32, &[]), digests(2, 32, &[]));
        let three = digests(3, 32, &[32]);
        for voters in [&[1, 3][..], &[1, 2, 3]] {
            let mut k = Known::default();
            round(&mut k, voters, &one, &[(3, &three)]);
            assert_eq!((right(&k, 1), right(&k, 3)), (None, None), "{voters:?}");
            assert!(!k.states.confirmed);
        }
        let mut k = Known::default();
        round(&mut k, &[1, 2, 3], &one, &[(2, &two), (3, &three)]);
        assert_eq!(
            (right(&k, 1), right(&k, 2)),
            (Some((32, 32)), Some((32, 32)))
        );
    }

    /// Of five voters the leader and one agree at entry 32, and it and another at 16.
    #[test]
    fn a_majority_agrees_at_one_and_the_same_entry() {
        let voters = [1, 2, 3, 4, 5];
        let one = digests(1, 32, &[]);
        let mut two = digests(2, 40, &[]);
        two.recorded.retain(|d| d.index == 32);
        let three = digests(3, 20, &[]);
        let mut k = Known::default();
        let early = [2, 3, 4].map(|n| (n, digests(n, n, &[])));
        round(
            &mut k,
            &voters,
            &digests(1, 1, &[]),
            &early.each_ref().map(|(n, d)| (*n, d)),
        );
        round(&mut k, &voters, &one, &[(2, &two), (3, &three)]);
        assert!(k.led.is_empty() && !k.states.confirmed, "{:?}", k.led);
        let four = digests(4, 40, &[]);
        round(&mut k, &voters, &one, &[(2, &two), (3, &three), (4, &four)]);
        let at = |index| Some((index, index));
        let found = [1, 2, 3, 4].map(|n| right(&k, n));
        assert_eq!(found, [Some((16, 32)), at(32), at(16), Some((16, 32))]);
    }

    /// Node 9 joins; it counts for no majority, but has one's state itself.
    #[test]
    fn a_learner_is_right_with_a_majority_and_makes_none() {
        let (one, nine) = (digests(1, 16, &[]), digests(9, 16, &[]));
        for (voters, found) in [(&[1, 2][..], None), (&[1], Some((16, 16)))] {
            let mut k = Known::default();
            round(&mut k, voters, &one, &[(9, &nine)]);
            assert_eq!((right(&k, 1), right(&k, 9)), (found, found));
        }
    }

    /// As one that started again or installed a state is, at the same entry too.
    #[test]
    fn another_copy_of_the_state_begins_a_range_of_its_own() {
        let mut k = Known::default();
        let one = digests(1, 16, &[]);
        round(&mut k, &[1, 2], &one, &[(2, &digests(2, 16, &[]))]);
        assert_eq!(k.led[&2].copy, 2);
        let mut again = digests(8, 40, &[]);
        again.recorded.clear();
        round(&mut k, &[1, 2], &digests(1, 40, &[]), &[(2, &again)]);
        let now = Agreed {
            copy: 8,
            ..agreed(40, 40)
        };
        assert_eq!(k.led[&2], now);
        again.copy = None;
        round(&mut k, &[1, 2], &digests(1, 40, &[]), &[(2, &again)]);
        assert_eq!(k.led.get(&2), None, "an older release does not say");
    }

    /// An election adds an entry that writes no row.
    #[test]
    fn an_unchanged_state_is_right_from_the_entry_that_wrote_it() {
        let idle = |copy, applied| Digests {
            recorded: Vec::new(),
            copy: Some(CopyMark {
                id: copy,
                same_from: 5,
            }),
            ..digests(copy, applied, &[])
        };
        let mut k = Known::default();
        round(&mut k, &[1, 2], &idle(1, 7), &[(2, &idle(2, 7))]);
        assert_eq!((right(&k, 1), right(&k, 2)), (Some((5, 7)), Some((5, 7))));
    }

    fn note(n: u64, agreed: Option<Agreed>) -> BackupNote {
        BackupNote {
            by: 1,
            newest: None,
            index: None,
            holds_all: false,
            named: LastNamed::default(),
            states: States::default(),
            agreed: agreed.map(|a| (2, a)).into_iter().collect(),
            sent: (1, n),
        }
    }

    #[test]
    fn a_node_joins_what_it_is_told_and_takes_nothing_of_another_copy() {
        let status = status(5, Some(1), &[1, 2, 3]);
        let mut k = Known::default();
        let mut tells = |n, found, want: Option<(u64, u64)>| {
            k.told((2, COPY), &status, 1, note(n, found), 100);
            assert_eq!(k.agreed.map(|a| (a.from, a.to)), want, "note {n}");
        };
        let other = Agreed {
            copy: COPY + 1,
            ..agreed(1, 99)
        };
        tells(1, Some(other), None);
        tells(2, Some(agreed(10, 20)), Some((10, 20)));
        tells(3, None, Some((10, 20)));
        tells(4, Some(other), Some((10, 20)));
        tells(5, Some(agreed(20, 30)), Some((10, 30)));
        tells(6, Some(agreed(12, 25)), Some((10, 30)));
        tells(7, Some(agreed(40, 50)), Some((40, 50)));
        tells(8, Some(agreed(10, 30)), Some((40, 50)));
    }

    #[test]
    fn the_last_own_backup_known_to_be_right_counts_until_a_later_one_is() {
        let app = AppBackups::default();
        let own = |index| {
            let mut known = app.known();
            let k = known.entry(5).or_default();
            k.wrote(of_copy(at(index)).unwrap(), [None, None]);
            k.own_counted().map(|b| b.index)
        };
        let told = |found| {
            let mut known = app.known();
            let k = known.entry(5).or_default();
            k.agrees(found);
            k.own_counted().map(|b| b.index)
        };
        assert_eq!(own(10), None);
        assert_eq!(told(agreed(5, 15)), Some(10));
        assert_eq!(own(20), Some(10));
        assert_eq!(own(30), Some(10));
        assert_eq!(told(agreed(15, 32)), Some(30));
        assert_eq!(told(agreed(300, 320)), Some(30), "it stays right");
        app.forget_own(|_, b| b.index == 30);
        assert_eq!(app.known()[&5].own_counted(), None);
    }

    #[test]
    fn a_named_backup_not_known_to_be_right_leaves_the_one_before() {
        let mut k = all_right();
        k.found(2, of_copy(at(150)), 1_000);
        k.found(2, of_copy(at(201)), 1_000);
        assert_eq!(k.newest, at(150));
        k.found(2, None, 1_000);
        assert_eq!(k.newest, None, "it has none any more");
        k.found(3, of_copy(at(201)), 1_000);
        assert_eq!(k.newest, None);
    }

    /// Node 2 names the backup it wrote at entry 48, from the copy compared or another, and may have
    /// another by now.
    #[test]
    fn a_backup_a_peer_names_is_judged_by_the_copy_it_was_written_from() {
        let again = Digests {
            recorded: Vec::new(),
            ..digests(8, 20, &[])
        };
        for (answered, copy, counts) in [
            (None, Some(2), true),
            (None, Some(8), false),
            (None, None, false),
            (Some(again), Some(2), false),
        ] {
            let backup = at(48).map(|at| Named { at, copy });
            let mut k = Known::default();
            round(
                &mut k,
                &[1, 2],
                &digests(1, 48, &[]),
                &[(2, &digests(2, 48, &[]))],
            );
            let theirs: Vec<_> = answered.iter().map(|d| (2, d)).collect();
            round(&mut k, &[1, 2], &digests(1, 48, &[]), &theirs);
            let answer = Answer {
                digests: answered,
                backup: Some(backup),
            };
            assert_eq!(k.answered(2, 48, &answer, 1_000), Some(at(48)));
            assert_eq!(k.newest, at(48).filter(|_| counts), "{copy:?}");
        }
    }

    #[test]
    fn a_replica_hears_more_once_of_a_backup_that_counts_now() {
        let mut k = all_right();
        let old = note(1, Some(agreed(0, 100)));
        assert!(k.has_news_for(2, &old, of_copy(at(150))));
        assert!(!k.has_news_for(2, &old, of_copy(at(201))));
        assert!(!k.has_news_for(2, &old, None));
        assert!(!k.has_news_for(2, &note(1, Some(agreed(0, 200))), of_copy(at(150))));
        let gone = Agreed {
            copy: COPY + 1,
            ..agreed(0, 200)
        };
        assert!(k.has_news_for(2, &note(1, Some(gone)), None));
        assert!(k.has_news_for(2, &note(1, None), None));
        let _new = k.states.differ.insert(3);
        assert!(k.has_news_for(2, &old, None));
    }

    /// Of five voters the leader and two agree up to entry 48. Then one is silent and another differs at 32,
    /// which those did not say before.
    #[test]
    fn a_doubt_within_a_range_leaves_what_comes_after_it() {
        let voters = [1, 2, 3, 4, 5];
        let all = |copy| digests(copy, 48, &[]);
        let lacks = |copy, index| {
            let mut d = all(copy);
            d.recorded.retain(|at| at.index != index);
            d
        };
        let mut k = Known::default();
        let first = [2, 3].map(|n| (n, digests(n, 16, &[])));
        let ours = digests(1, 16, &[]);
        round(
            &mut k,
            &voters,
            &ours,
            &first.each_ref().map(|(n, d)| (*n, d)),
        );
        let (two, three) = (lacks(2, 32), lacks(3, 32));
        round(&mut k, &voters, &all(1), &[(2, &two), (3, &three)]);
        assert_eq!(k.agreed.map(|a| (a.from, a.to)), Some((16, 48)));
        k.wrote(
            Named {
                at: at(20).unwrap(),
                copy: Some(1),
            },
            [None, None],
        );
        assert_eq!(k.own_counted(), at(20));

        let four = digests(4, 48, &[32]);
        round(&mut k, &voters, &all(1), &[(2, &two), (4, &four)]);
        assert_eq!(
            (right(&k, 1), right(&k, 2)),
            (Some((33, 48)), Some((16, 48)))
        );
        assert_eq!(k.agreed.map(|a| (a.from, a.to)), Some((33, 48)));
        assert_eq!(
            k.own_counted(),
            None,
            "it was right only by what lay around it"
        );
    }

    /// The last entry of an idle app, right by a majority of five, one of which differs from two now.
    #[test]
    fn a_doubt_at_the_entry_found_right_last_takes_nothing() {
        let voters = [1, 2, 3, 4, 5];
        let mut k = Known::default();
        let all = [1, 2, 3].map(|n| digests(n, 16, &[]));
        round(&mut k, &voters, &all[0], &[(2, &all[1]), (3, &all[2])]);
        let four = digests(4, 16, &[16]);
        round(&mut k, &voters, &all[0], &[(2, &all[1]), (4, &four)]);
        assert_eq!(
            (right(&k, 1), right(&k, 2)),
            (Some((16, 16)), Some((16, 16)))
        );
    }

    #[test]
    fn a_node_joins_nothing_over_a_doubt_another_lead_found() {
        let found = |from, to, doubt| Agreed {
            doubt,
            ..agreed(from, to)
        };
        let joined = |found| {
            let a = Agreed::joined(Some(agreed(10, 80)), found);
            (a.from, a.to)
        };
        assert_eq!(joined(found(61, 90, 60)), (61, 90));
        assert_eq!(joined(found(61, 70, 60)), (61, 80));
        assert_eq!(joined(found(61, 90, 0)), (10, 90));
        assert_eq!(joined(found(61, 90, 10)), (10, 90));
        // What was found ends at the doubt: it does not meet what is left.
        assert_eq!(joined(found(50, 60, 60)), (61, 80));

        let counted = |own: &[u64], found| {
            let mut k = Known::default();
            k.agrees(agreed(10, 80));
            for index in own {
                k.wrote(of_copy(at(*index)).unwrap(), [None, None]);
            }
            k.agrees(found);
            k.own_counted()
        };
        // The next agreement begins only after what was known.
        assert_eq!(counted(&[20], found(90, 95, 60)), None);
        assert_eq!(counted(&[20, 85], found(90, 95, 60)), None);
        assert_eq!(counted(&[70], found(90, 95, 60)), at(70));
        assert_eq!(counted(&[20], found(90, 95, 85)), at(20));
        // The doubt is at the last entry known, where the next agreement begins.
        assert_eq!(counted(&[20], found(80, 95, 80)), None);
    }

    /// Of the backups at entries 90 and 100, the later was written before the node got another copy.
    #[test]
    fn a_backup_of_another_copy_counts_nowhere() {
        let name = |index| backup::file_name(index, 5, "s");
        let files = |index| {
            let stamp = (name(index).into(), 1, std::time::UNIX_EPOCH);
            [Some(stamp), None]
        };
        let backups = AppBackups::default();
        backups.note_copy(5, &name(100), Some(COPY + 1));
        backups.wrote(5, at(100).unwrap(), files(100));
        backups.note_copy(5, &name(90), Some(COPY));
        backups.wrote(5, at(90).unwrap(), files(90));
        // Of a pass that began before.
        backups.wrote(5, at(100).unwrap(), files(100));
        let mut known = backups.known();
        let k = known.get_mut(&5).unwrap();
        k.agrees(agreed(80, 120));
        assert_eq!(k.own_counted(), at(90));
        assert_eq!(k.right_names(), BTreeSet::from([name(90)]));
        // It counts still once another range is known.
        k.agrees(agreed(200, 210));
        assert_eq!(k.right_names(), BTreeSet::from([name(90)]));

        let mut other = Known::default();
        other.note_copy(&name(100), Some(COPY + 1));
        other.agrees(agreed(80, 120));
        assert_eq!(other.right_names(), BTreeSet::new());
    }

    #[test]
    fn a_backup_of_another_copy_spares_a_new_one_only_where_it_is_known_to_be_right() {
        let mut k = Known::default();
        k.note_copy("a", Some(COPY));
        k.wrote(of_copy(at(10)).unwrap(), [None, None]);
        assert_eq!(k.to_back_up(COPY, 10), 10);
        assert_eq!(k.to_back_up(COPY + 1, 10), u64::MAX);
        k.agrees(agreed(8, 12));
        assert_eq!(k.to_back_up(COPY + 1, 10), 10);
        assert_eq!(k.to_back_up(COPY + 1, 11), u64::MAX);
        k.agrees(agreed(14, 16));
        assert_eq!(k.to_back_up(COPY, 10), 14, "right only from there");
    }

    #[test]
    fn a_node_knows_the_copy_of_so_many_backups() {
        let mut k = Known::default();
        k.agrees(agreed(0, u64::MAX));
        for index in 0..=COPIES_KNOWN as u64 {
            k.note_copy(&backup::file_name(index, 5, "s"), Some(COPY));
        }
        assert_eq!(k.right_names().len(), COPIES_KNOWN);
        assert!(!k.right_names().contains(&backup::file_name(0, 5, "s")));
    }

    #[test]
    fn a_node_knows_of_the_others_backups_for_three_rounds_and_while_there_is_a_leader() {
        let status = status(5, Some(1), &[1, 2, 3]);
        let mut follower = Known::default();
        assert!(!follower.hears(&status, Instant::now()));
        follower.told((2, COPY), &status, 1, note(1, None), 100);
        let mut leader = Known::default();
        leader.ended_round(1, &status, &[(2, named(None))].into(), Instant::now());
        for k in [follower, leader] {
            let at = k.heard_at.unwrap();
            assert!(k.hears(&status, at + HEARD_COUNTS_FOR));
            assert!(!k.hears(&status, at + HEARD_COUNTS_FOR + Duration::from_secs(1)));
            assert!(!k.hears(&led(None), at));
        }
        let mut cut_off = Known::default();
        let silent = [(2, Answer::default()), (3, Answer::default())];
        cut_off.ended_round(1, &status, &silent.into(), Instant::now());
        assert_eq!(cut_off.heard_at, None);
    }

    /// Node 3 leads, then node 1, which started again: node 2 goes on knowing what node 3 told it.
    #[test]
    fn a_newer_backup_is_known_of_until_its_node_names_another() {
        let voters = [1, 2, 3, 4];
        let told = |k: &mut Known, leader, term, named: &[(NodeId, u64)], heard: &[NodeId]| {
            let backup = |(node, index): &(NodeId, u64)| (*node, at(*index).unwrap());
            let note = BackupNote {
                named: LastNamed {
                    newest: named.iter().map(backup).collect(),
                    in_this_lead: heard.iter().copied().collect(),
                },
                sent: (term, 1),
                ..note(1, None)
            };
            k.told(
                (2, COPY),
                &status(5, Some(leader), &voters),
                leader,
                note,
                1_000,
            );
        };
        let newer = |k: &Known, voters: &[NodeId]| {
            let newer = k.newer_elsewhere(2, &status(5, Some(1), voters), 30);
            newer.map(|(b, is_right)| (b.node, b.index, is_right))
        };
        let mut k = Known::default();
        told(&mut k, 3, 1, &[(2, 50), (3, 20), (4, 40)], &[2, 3, 4]);
        assert_eq!(newer(&k, &voters), Some((4, 40, false)), "its own is none");
        told(&mut k, 1, 2, &[], &[]);
        assert_eq!(newer(&k, &voters), Some((4, 40, false)));
        told(&mut k, 1, 3, &[(4, 35)], &[]);
        assert_eq!(newer(&k, &voters), Some((4, 40, false)), "from hearsay");
        assert_eq!(newer(&k, &[1, 2, 3]), None, "it left");
        told(&mut k, 1, 4, &[(4, 35)], &[4]);
        assert_eq!(newer(&k, &voters), Some((4, 35, false)));
        k.newest = at(35).map(|b| BackupAt { node: 4, ..b });
        assert_eq!(newer(&k, &voters), Some((4, 35, true)));
        told(&mut k, 1, 5, &[(4, 30)], &[4]);
        assert_eq!(newer(&k, &voters), None);
    }

    #[test]
    fn a_refused_restore_names_first_what_is_known_to_be_right() {
        let of = |node, index| at(index).map(|b| BackupAt { node, ..b });
        let [older, own] = [30, 40].map(|index| backup::file_name(index, 5, "s"));
        let there = |node, index: u64| {
            format!("one on node {node}, written at {index}, whose name begins with {index:020}.5.; it has to be restored there.")
        };
        let doubted = format!(
            "At a later log entry but not known to be right: {} An election adds log entries too, so a later entry does not mean newer data.",
            there(3, 50)
        );
        let said = |right_own: &[&String], right, in_doubt| {
            let right_own = right_own.iter().copied().cloned().collect();
            backup_choice(5, &own, &right_own, right, in_doubt)
        };
        let known = "name the backup to restore. Known to be right:";
        for (answer, want) in [
            (
                said(&[&older, &own], of(4, 35), of(3, 50)),
                format!("{own} on this node. {doubted}"),
            ),
            (
                said(&[&older, &own], of(4, 45), of(3, 50)),
                format!(
                    "{} {doubted} Older, and right too: {own} on this node.",
                    there(4, 45)
                ),
            ),
            (
                said(&[&older], None, None),
                format!("{older} on this node. Not known to be right: {own} on this node."),
            ),
            (
                said(&[], None, of(3, 50)),
                format!("none. {doubted} Not known to be right: {own} on this node."),
            ),
            // Another right one is of the same entry, and its name comes after.
            (
                said(&[&own, &format!("{own}z")], None, None),
                format!("{own} on this node."),
            ),
        ] {
            assert_eq!(answer, format!("{known} {want}"));
        }
    }

    #[test]
    fn a_leader_tells_what_each_node_named_whether_or_not_it_is_right() {
        let (mut k, leads) = (Known::default(), led(Some(1)));
        let tells = |k: &mut Known, term| {
            let status = Status {
                term,
                ..leads.clone()
            };
            let (_, _, named, _) = k.tells(1, &status);
            let index = |(n, b): (&NodeId, &BackupAt)| (*n, b.index);
            let newest: Vec<_> = named.newest.iter().map(index).collect();
            (newest, named.in_this_lead.into_iter().collect::<Vec<_>>())
        };
        let _first = tells(&mut k, 1);
        assert_eq!(k.answered(2, 50, &named(at(40)), 1_000), Some(at(40)));
        k.wrote(of_copy(at(30)).unwrap(), [None, None]);
        assert_eq!(tells(&mut k, 1), (vec![(1, 30), (2, 40)], vec![1, 2]));
        assert_eq!(k.answered(2, 50, &named(None), 1_000), Some(None));
        assert_eq!(tells(&mut k, 1), (vec![(1, 30), (2, 40)], vec![1, 2]));
        assert_eq!(tells(&mut k, 2), (vec![(1, 30), (2, 40)], vec![1]));
    }

    #[test]
    fn a_node_that_names_no_copy_is_read() {
        let old = r#"{"node":2,"index":7,"writtenAt":7}"#;
        let named: Named = serde_json::from_str(old).unwrap();
        assert_eq!((Some(named.at), named.copy), (at(7), None));
        let again = serde_json::to_value(of_copy(at(7))).unwrap();
        assert_eq!(
            serde_json::from_value::<Option<Named>>(again).unwrap(),
            of_copy(at(7))
        );
    }
}
