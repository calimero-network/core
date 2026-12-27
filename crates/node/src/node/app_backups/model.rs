//! The backups of three replicas through many orders of events, without a cluster: a node's clean-up
//! keeps the newest backup it knows to be right, and a restore takes one without a name only there
//! ([what a node keeps](https://calimero-network.github.io/core/protocol/operator/#who-backs-an-app-up)).
//!
//! Every node writes a backup after every step, and the model knows of each whether the state in it is
//! the one the log makes. All those a node knows to be right have to be so, as a real node writes only
//! some of them. Nor does a restore take one while the node heard of a newer right one that is still there.
//! The model stops where a majority has one and the same other state: nothing tells
//! that from the right one. The rule has no clock, so no step moves one.
//!
//! What comparing digests cannot see, and the model therefore leaves out: a row that is wrong and right
//! again with no comparison between, in one copy of the state; and a row changed under a
//! running node, which shows only once an entry writes it again.

use std::collections::{BTreeMap, BTreeSet};

use calimero_log::{CopyMark, DigestAt, Digests, NodeId, StateDigest, Status, DIGEST_VERSION};

use super::{newer, Agreed, Answer, BackupAt, BackupNote, Known, Named};

const NODES: [NodeId; 3] = [1, 2, 3];
/// Every so many entries a node keeps its digest.
const RECORDED_EVERY: usize = 4;
/// Later than every backup was written.
const NOW: u64 = 1_000_000;

/// What becomes of a round's second notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Second {
    Heard,
    Lost,
    Late,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Write,
    /// An entry that this node applies otherwise than the others, or as they do again.
    Misapply(NodeId),
    /// The same outside the log, while the node is down.
    ChangeOnDisk(NodeId),
    Restart(NodeId),
    /// It starts again without the last entry it applied, which was not on the disk yet.
    LoseLast(NodeId),
    Round(Second),
    /// The first half of a round, in which the replicas answer, and the second.
    Ask,
    Judge,
    LateNotes,
    Elect(NodeId),
    /// This node gets no entry, or all of them again.
    Hold(NodeId),
    /// Nobody reaches this node, nor it another, or they do again.
    CutOff(NodeId),
    /// The leader's rounds do not reach this node, while the log does, or they do again.
    Unasked(NodeId),
    /// This node writes no backups, as a leader that another node spares them, or does again.
    Spare(NodeId),
    /// A node that is behind begins to install the leader's state, or ends it.
    Install(NodeId),
    Remove(NodeId),
    /// A node in place of one removed, with that one's backups in its directory, from the leader's
    /// state or the one before.
    Join(NodeId),
    JoinFromOlder(NodeId),
}

fn steps() -> Vec<Step> {
    let each = [
        Step::Misapply,
        Step::ChangeOnDisk,
        Step::Restart,
        Step::LoseLast,
        Step::Elect,
        Step::Hold,
        Step::CutOff,
        Step::Unasked,
        Step::Spare,
        Step::Install,
        Step::Remove,
        Step::Join,
        Step::JoinFromOlder,
    ];
    let rounds = [Second::Heard, Second::Lost, Second::Late].map(Step::Round);
    let of_nodes = each.iter().flat_map(|step| NODES.map(step));
    [Step::Write, Step::LateNotes, Step::Ask, Step::Judge]
        .into_iter()
        .chain(rounds)
        .chain(of_nodes)
        .collect()
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    applied: usize,
    /// The last entry that wrote a row.
    wrote: usize,
    /// 0: the rows are as the log says. Otherwise the node that has others, and since which entry.
    flaw: (NodeId, usize),
    /// Whether a comparison showed that.
    seen: bool,
}

#[derive(Clone, Debug, Default)]
struct Replica {
    known: Known,
    state: State,
    /// `state` before the last entry.
    earlier: State,
    /// The parts of its [`CopyMark`].
    copy: (u64, u64),
    recorded: Vec<DigestAt>,
    backups: Vec<Named>,
    /// The index of the newest right backup it heard each other node has, since it started.
    heard: BTreeMap<NodeId, u64>,
    /// What `known.agreed` was before this step, unless the node started again in it.
    before: Option<Agreed>,
    held: bool,
    cut_off: bool,
    unasked: bool,
    spared: bool,
    installing: bool,
    /// The leader, its term and the members, as this node knows.
    leader: Option<NodeId>,
    term: u64,
    members: Vec<NodeId>,
}

impl Replica {
    fn digest(&self) -> DigestAt {
        let (wrote, flaw) = (self.state.wrote as u64, self.state.flaw.0);
        DigestAt {
            index: self.state.applied as u64,
            digest: StateDigest::from_bytes(&[wrote.to_le_bytes(), flaw.to_le_bytes()].concat()),
        }
    }

    fn digests(&self) -> Digests {
        Digests {
            version: DIGEST_VERSION,
            applied: self.digest(),
            recorded: self.recorded.clone(),
            copy: Some(CopyMark {
                id: self.copy.0,
                same_from: self.copy.1,
            }),
        }
    }

    fn applies(&mut self, writes: bool, otherwise: Option<NodeId>) {
        self.earlier = self.state;
        self.state.applied += 1;
        let applied = self.state.applied;
        if let Some(node) = otherwise {
            self.changes(node);
        }
        if writes {
            self.state.wrote = applied;
            self.copy.1 = applied as u64;
        }
        if applied.is_multiple_of(RECORDED_EVERY) {
            self.recorded.push(self.digest());
        }
    }

    fn changes(&mut self, node: NodeId) {
        let flaw = if self.state.flaw.0 == 0 { node } else { 0 };
        (self.state.flaw, self.state.seen) = ((flaw, self.state.applied), false);
    }

    fn begins_copy(&mut self, id: u64) {
        self.recorded.clear();
        self.copy = (id, self.state.applied as u64);
    }

    fn gets_entries(&self) -> bool {
        !self.held && !self.installing
    }

    fn status(&self, me: NodeId, last: usize) -> Status {
        Status {
            group: 5,
            leader: self.leader,
            is_leader: self.leader == Some(me),
            term: self.term,
            last_log: Some(last as u64),
            applied: self.state.applied as u64,
            voters: self.members.clone(),
            learners: Vec::new(),
            stopped: None,
            restarts: 0,
            holds_broken: 0,
        }
    }
}

/// What a round collected before it is judged.
#[derive(Clone, Debug)]
struct Pending {
    leader: NodeId,
    term: u64,
    ours: Digests,
    told: BTreeMap<NodeId, (BackupNote, Option<Named>)>,
    theirs: BTreeMap<NodeId, (Option<Digests>, Option<Option<Named>>)>,
}

#[derive(Clone, Debug)]
struct Cluster {
    /// Of each entry whether it writes a row.
    log: Vec<bool>,
    term: u64,
    leader: Option<NodeId>,
    members: Vec<NodeId>,
    replicas: BTreeMap<NodeId, Replica>,
    pending: Option<Pending>,
    late: Vec<(NodeId, NodeId, BackupNote)>,
    copies: u64,
    written: u64,
    /// When the backups were written that hold another state than the log makes.
    wrong: BTreeSet<u64>,
}

impl Cluster {
    /// Three nodes with the same state, which the first leads and compared.
    fn new() -> Self {
        let mut c = Self {
            log: Vec::new(),
            term: 0,
            leader: None,
            members: NODES.to_vec(),
            replicas: NODES.map(|n| (n, Replica::default())).into(),
            pending: None,
            late: Vec::new(),
            copies: 0,
            written: 0,
            wrong: BTreeSet::new(),
        };
        for node in NODES {
            c.begins_copy(node);
        }
        for step in [Step::Elect(1), Step::Write, Step::Round(Second::Heard)] {
            assert!(c.take(step));
        }
        c
    }

    fn at(&mut self, node: NodeId) -> &mut Replica {
        self.replicas.get_mut(&node).unwrap()
    }

    fn begins_copy(&mut self, node: NodeId) {
        self.copies += 1;
        let id = self.copies;
        self.at(node).begins_copy(id);
    }

    fn is_member(&self, node: NodeId) -> bool {
        self.members.contains(&node)
    }

    fn reached(&self, node: NodeId) -> bool {
        self.is_member(node) && !self.replicas[&node].cut_off
    }

    fn has_majority(&self, members: &[NodeId]) -> bool {
        let reached = members.iter().filter(|n| self.reached(**n));
        reached.count() * 2 > members.len()
    }

    /// A leader that commits an entry now.
    fn working_leader(&self) -> Option<NodeId> {
        let leader = self.leader.filter(|n| self.reached(*n))?;
        let gets_it = |n: &&NodeId| self.reached(**n) && self.replicas[n].gets_entries();
        let enough = self.members.iter().filter(gets_it).count() * 2 > self.members.len();
        enough.then_some(leader)
    }

    /// Whether a majority has the same state, and not the one the log makes.
    fn is_lost(&self) -> bool {
        NODES.iter().any(|flaw| {
            let has_it = |n: &&NodeId| self.replicas[n].state.flaw.0 == *flaw;
            self.members.iter().filter(has_it).count() * 2 > self.members.len()
        })
    }

    /// Every node that is reached learns of the leader, the members and the log.
    fn spread(&mut self) {
        let (leader, term, members) = (self.leader, self.term, self.members.clone());
        let leader = leader.filter(|n| self.reached(*n));
        for node in members.clone() {
            if !self.reached(node) {
                continue;
            }
            let log = self.log.clone();
            let r = self.at(node);
            (r.leader, r.term, r.members) = (leader, term, members.clone());
            if r.gets_entries() {
                for writes in &log[r.state.applied..] {
                    r.applies(*writes, None);
                }
            }
        }
    }

    fn restarts(&mut self, node: NodeId) {
        self.leader = self.leader.filter(|n| *n != node);
        let _ended = self.pending.take_if(|p| p.leader == node);
        let r = self.at(node);
        (r.known, r.before, r.leader) = (Known::default(), None, None);
        r.installing = false;
        r.heard.clear();
        self.begins_copy(node);
    }

    /// Puts `state`, one of the leader's, in place of that of `node`.
    fn fills(&mut self, node: NodeId, state: State) {
        let r = self.at(node);
        (r.state, r.earlier) = (state, state);
        (r.installing, r.held) = (false, false);
        self.begins_copy(node);
    }

    fn joins(&mut self, node: NodeId, state: State) {
        let gone = self.replicas.remove(&node);
        let joined = Replica {
            backups: gone.map_or_else(Vec::new, |r| r.backups),
            ..Replica::default()
        };
        let _none = self.replicas.insert(node, joined);
        self.fills(node, state);
        self.log.push(false);
        self.members.push(node);
        self.members.sort_unstable();
    }

    fn tell(&mut self, (from, to): (NodeId, NodeId), note: BackupNote) {
        let last = self.log.len();
        let r = self.at(to);
        let status = r.status(to, last);
        r.known.told((to, r.copy.0), &status, from, note, NOW);
    }

    /// `Node::backup_notes`.
    fn note(&mut self, leader: NodeId) -> BackupNote {
        let last = self.log.len();
        let r = self.at(leader);
        let status = r.status(leader, last);
        let others = r.known.newest_of_others(leader, &status);
        let newest = newer(others, r.known.own_counted());
        let (states, agreed, named, sent) = r.known.tells(leader, &status);
        BackupNote {
            by: leader,
            newest,
            index: None,
            holds_all: false,
            named,
            states,
            agreed,
            sent,
        }
    }

    /// The first half of `Node::compare_digests`.
    fn ask(&mut self, leader: NodeId) {
        let status = self.replicas[&leader].status(leader, self.log.len());
        let r = self.at(leader);
        r.known.newest = r.known.newest_of_others(leader, &status);
        r.known.retain(&status);
        let mut pending = Pending {
            leader,
            term: status.term,
            ours: r.digests(),
            told: BTreeMap::new(),
            theirs: BTreeMap::new(),
        };
        for peer in status.voters.into_iter().filter(|n| *n != leader) {
            let note = self.note(leader);
            let mut answer = (None, None);
            if self.reached(leader) && self.reached(peer) && !self.replicas[&peer].unasked {
                self.tell((leader, peer), note.clone());
                let theirs = &self.replicas[&peer];
                let named = theirs.known.own.as_ref().map(|(b, _)| *b);
                let digests = (!theirs.installing).then(|| theirs.digests());
                answer = (digests, Some(named));
                let _none = pending.told.insert(peer, (note, named));
            }
            let _none = pending.theirs.insert(peer, answer);
        }
        self.pending = Some(pending);
    }

    /// `Node::end_round`, and the second notes.
    fn judge(&mut self, second: Second, pending: Pending) {
        let (last, leader) = (self.log.len(), pending.leader);
        let r = self.at(leader);
        let status = r.status(leader, last);
        if !status.is_leader || status.term != pending.term {
            return;
        }
        let digests = (pending.theirs.iter()).filter_map(|(n, (d, _))| Some((*n, d.as_ref()?)));
        let digests: BTreeMap<NodeId, &Digests> = digests.collect();
        r.known.judge(leader, &status, &pending.ours, &digests);
        for (peer, (digests, backup)) in &pending.theirs {
            let answer = Answer {
                digests: digests.clone(),
                backup: *backup,
            };
            let _named = r.known.answered(*peer, last as u64, &answer, NOW);
        }
        let ours = pending.ours.at();
        for (peer, digests) in digests {
            let theirs = digests.at();
            for node in [leader, peer] {
                let state = &mut self.at(node).state;
                state.seen |= (ours.iter()).any(|(index, digest)| {
                    let other = theirs.get(index).is_some_and(|d| d != digest);
                    other && *index >= state.flaw.1 as u64
                });
            }
        }
        for (peer, (note, named)) in pending.told {
            if !(self.replicas[&leader].known).has_news_for(peer, &note, named) {
                continue;
            }
            let note = self.note(leader);
            match second {
                Second::Heard if self.reached(peer) => self.tell((leader, peer), note),
                Second::Heard | Second::Lost => {}
                Second::Late => self.late.push((leader, peer, note)),
            }
        }
    }

    /// Whether `step` can happen and changes anything.
    fn can(&self, step: Step) -> bool {
        let works = self.working_leader().is_some();
        match step {
            Step::Write => works,
            Step::Misapply(node) => {
                let r = &self.replicas[&node];
                let changes = r.state.flaw.0 == 0 || r.state.seen;
                works && self.reached(node) && r.gets_entries() && changes
            }
            Step::ChangeOnDisk(node)
            | Step::Restart(node)
            | Step::CutOff(node)
            | Step::Spare(node) => self.is_member(node),
            Step::LoseLast(node) => {
                let r = &self.replicas[&node];
                self.is_member(node) && r.earlier.applied < r.state.applied
            }
            Step::Round(_) => (self.leader)
                .is_some_and(|leader| self.pending.as_ref().is_none_or(|p| p.leader != leader)),
            Step::Ask => self.leader.is_some() && self.pending.is_none(),
            Step::Judge => self.pending.is_some(),
            Step::LateNotes => !self.late.is_empty(),
            Step::Elect(node) => {
                let whole = self.replicas[&node].gets_entries();
                self.reached(node) && whole && self.has_majority(&self.members)
            }
            Step::Hold(node) | Step::Unasked(node) => {
                self.reached(node) && self.leader != Some(node)
            }
            Step::Install(node) => {
                let r = &self.replicas[&node];
                let reached = self.leader.is_some_and(|n| self.reached(n) && n != node);
                let behind = r.state.applied < self.log.len();
                reached && self.reached(node) && (r.installing || behind)
            }
            Step::Remove(node) => {
                let left = self.members.iter().copied().filter(|n| *n != node);
                let left: Vec<_> = left.collect();
                self.is_member(node)
                    && self.leader != Some(node)
                    && works
                    && self.has_majority(&left)
            }
            Step::Join(node) | Step::JoinFromOlder(node) => !self.is_member(node) && works,
        }
    }

    /// Takes `step`; `false` where it cannot happen.
    fn take(&mut self, step: Step) -> bool {
        if !self.can(step) {
            return false;
        }
        for r in self.replicas.values_mut() {
            r.before = r.known.agreed;
        }
        match step {
            Step::Write => self.log.push(true),
            Step::Misapply(node) => {
                self.log.push(true);
                self.at(node).applies(true, Some(node));
            }
            Step::ChangeOnDisk(node) => {
                self.at(node).changes(node);
                self.restarts(node);
            }
            Step::Restart(node) => self.restarts(node),
            Step::LoseLast(node) => {
                let r = self.at(node);
                r.state = r.earlier;
                self.restarts(node);
            }
            Step::Round(second) => {
                let of_another = self.pending.take();
                self.ask(self.leader.unwrap());
                let pending = self.pending.take().unwrap();
                self.judge(second, pending);
                self.pending = of_another;
            }
            Step::Ask => self.ask(self.leader.unwrap()),
            Step::Judge => {
                let pending = self.pending.take().unwrap();
                self.judge(Second::Heard, pending);
            }
            Step::LateNotes => {
                for (from, to, note) in std::mem::take(&mut self.late) {
                    if self.reached(to) {
                        self.tell((from, to), note);
                    }
                }
            }
            Step::Elect(node) => {
                self.term += 1;
                self.log.push(false);
                self.leader = Some(node);
            }
            Step::Hold(node) => self.at(node).held ^= true,
            Step::CutOff(node) => self.at(node).cut_off ^= true,
            Step::Unasked(node) => self.at(node).unasked ^= true,
            Step::Spare(node) => self.at(node).spared ^= true,
            Step::Install(node) if self.replicas[&node].installing => {
                self.fills(node, self.replicas[&self.leader.unwrap()].state);
            }
            Step::Install(node) => self.at(node).installing = true,
            Step::Remove(node) => {
                self.log.push(false);
                self.members.retain(|n| *n != node);
            }
            Step::Join(node) => {
                self.joins(node, self.replicas[&self.leader.unwrap()].state);
            }
            Step::JoinFromOlder(node) => {
                self.joins(node, self.replicas[&self.leader.unwrap()].earlier);
            }
        }
        self.spread();
        self.hear();
        self.back_up();
        self.check();
        if step == Step::Round(Second::Heard) {
            self.check_all_is_well();
        }
        true
    }

    fn hear(&mut self) {
        for r in self.replicas.values_mut() {
            r.heard.retain(|n, _| self.members.contains(n));
            if let Some(b) = r.known.newest.filter(|b| self.members.contains(&b.node)) {
                let index = r.heard.entry(b.node).or_default();
                *index = b.index.max(*index);
            }
        }
    }

    /// Whether another member still has a newer backup than `newest`, by what `node` heard.
    fn heard_of_newer(&self, node: NodeId, newest: &Named) -> bool {
        self.replicas[&node].heard.iter().any(|(n, index)| {
            let own = self.replicas[n].known.own.as_ref();
            let has_it = own.is_some_and(|(b, _)| b.at.index >= *index);
            *n != node && has_it && *index > newest.at.index
        })
    }

    /// Every node not spared it writes a backup of a state it has none of, from the copy it holds.
    fn back_up(&mut self) {
        for node in self.members.clone() {
            let r = &self.replicas[&node];
            let (index, wrong) = (r.state.applied as u64, r.state.flaw.0 != 0);
            let last = r.backups.last().copied();
            let copy = Some(r.copy.0);
            let has_it = last.is_some_and(|b| {
                let same = self.wrong.contains(&b.at.written_at) == wrong;
                b.at.index == index && b.copy == copy && same
            });
            if r.installing {
                continue;
            }
            if !has_it && !r.spared {
                self.written += 1;
                let written_at = self.written;
                if wrong {
                    let _new = self.wrong.insert(written_at);
                }
                let at = BackupAt {
                    node,
                    index,
                    written_at,
                };
                let r = self.at(node);
                r.known.written.copy = copy;
                r.backups.push(Named { at, copy });
            }
            let r = self.at(node);
            if let Some(newest) = r.backups.last() {
                r.known.wrote(*newest, [None, None]);
            }
        }
    }

    fn check(&self) {
        let is_right = |b: &BackupAt| !self.wrong.contains(&b.written_at);
        for (node, r) in &self.replicas {
            // A pass that looked at the range before this step deletes after it.
            for range in [r.known.agreed, r.before].into_iter().flatten() {
                let mut known = r.backups.iter().filter(|b| range.proves(b));
                assert!(
                    known.all(|b| is_right(&b.at)),
                    "node {node} keeps a wrong one, of {range:?}"
                );
            }
            let own = r.known.own_counted();
            assert!(own.as_ref().is_none_or(is_right), "node {node} counts one");
            assert!(
                r.known.newest.as_ref().is_none_or(is_right),
                "node {node} names one"
            );
            if let Some(newest) = r.backups.last() {
                assert!(
                    !self.takes(*node, newest) || is_right(&newest.at),
                    "node {node} restores one"
                );
                let is_older = self.is_member(*node) && self.heard_of_newer(*node, newest);
                assert!(
                    !self.takes(*node, newest) || !is_older,
                    "node {node} restores an older one"
                );
            }
        }
    }

    /// Whether a restore on `node` takes `newest`, its own newest backup, without a name.
    fn takes(&self, node: NodeId, newest: &Named) -> bool {
        let r = &self.replicas[&node];
        let status = r.status(node, self.log.len());
        let newer = r.known.newer_elsewhere(node, &status, newest.at.index);
        let counts = r.known.proves(newest) || r.known.own_counted() == Some(newest.at);
        newer.is_none() && counts
    }

    /// After a round that heard of every node, all with the right state, each one's newest backup is
    /// the one its clean-up keeps, and the one a restore takes.
    fn check_all_is_well(&self) {
        let is_well = |n: &NodeId| {
            let r = &self.replicas[n];
            let whole = r.gets_entries() && r.state.applied == self.log.len();
            self.reached(*n) && !r.unasked && !r.spared && whole && r.state.flaw.0 == 0
        };
        if !self.members.iter().all(is_well) {
            return;
        }
        for node in &self.members {
            let r = &self.replicas[node];
            let newest = r.backups.last().unwrap();
            let agreed = r.known.agreed;
            assert!(
                r.known.proves(newest),
                "node {node}: {agreed:?} not {newest:?}"
            );
            assert!(self.takes(*node, newest), "node {node}");
        }
    }
}

/// Says which steps led to a failure.
struct Says<'a>(&'a [Step]);

impl Drop for Says<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("after {:?}", self.0);
        }
    }
}

fn every_order_of(depth: usize, steps: &[Step], c: &Cluster, taken: &mut Vec<Step>) -> u64 {
    let mut count = 0;
    for step in steps.iter().filter(|step| c.can(**step)) {
        let mut next = c.clone();
        taken.push(*step);
        {
            let _says = Says(taken);
            let _taken = next.take(*step);
        }
        count += 1;
        if depth > 1 && !next.is_lost() {
            count += every_order_of(depth - 1, steps, &next, taken);
        }
        let _last = taken.pop();
    }
    count
}

/// Every short order of events, a quarter of them by their first event: all in one test take too long.
fn only_right_backups_in_every_short_order(quarter: usize) {
    let (all, first) = (steps(), Cluster::new());
    let mut count = 0;
    for step in all.iter().skip(quarter).step_by(4) {
        if !first.can(*step) {
            continue;
        }
        let mut taken = vec![*step];
        let mut next = first.clone();
        {
            let _says = Says(&taken);
            let _taken = next.take(*step);
        }
        count += 1;
        if !next.is_lost() {
            count += every_order_of(3, &all, &next, &mut taken);
        }
    }
    assert!(count > 25_000, "{count}");
}

#[test]
fn a_node_keeps_and_restores_only_right_backups_in_every_short_order_of_events_1_of_4() {
    only_right_backups_in_every_short_order(0);
}

#[test]
fn a_node_keeps_and_restores_only_right_backups_in_every_short_order_of_events_2_of_4() {
    only_right_backups_in_every_short_order(1);
}

#[test]
fn a_node_keeps_and_restores_only_right_backups_in_every_short_order_of_events_3_of_4() {
    only_right_backups_in_every_short_order(2);
}

#[test]
fn a_node_keeps_and_restores_only_right_backups_in_every_short_order_of_events_4_of_4() {
    only_right_backups_in_every_short_order(3);
}

/// Node 3 is wrong at one entry, which a round shows, and right again before the next recorded one.
#[test]
fn a_difference_only_an_earlier_lead_found_is_bridged_by_no_later_one() {
    let round = Step::Round(Second::Heard);
    let (wrong, right) = (Step::Misapply(3), Step::Misapply(3));
    let orders: [&[Step]; 3] = [
        // The first leader leads again.
        &[
            Step::Elect(2),
            Step::Write,
            wrong,
            round,
            right,
            Step::Elect(1),
            round,
        ],
        // It also began a round before.
        &[
            Step::Ask,
            Step::Elect(2),
            Step::Write,
            wrong,
            round,
            right,
            Step::Elect(1),
            Step::Judge,
            round,
        ],
        // Node 3 is behind in the first round of the next lead.
        &[
            Step::Write,
            Step::Write,
            round,
            wrong,
            round,
            right,
            Step::Hold(3),
            Step::Write,
            Step::Elect(2),
            round,
            Step::Hold(3),
            round,
        ],
    ];
    for order in orders {
        let _says = Says(order);
        let mut c = Cluster::new();
        for step in order {
            assert!(c.take(*step), "{step:?}");
        }
    }
}

/// Node 3 is behind, and heard of node 2's newer backup. Node 1 starts again and leads again, and tells
/// before it heard of any.
#[test]
fn a_node_goes_on_knowing_of_a_newer_backup_the_next_lead_does_not_name() {
    let order = [
        Step::Spare(1),
        Step::Hold(3),
        Step::Write,
        Step::Round(Second::Heard),
        Step::Round(Second::Heard),
        Step::Restart(1),
        Step::Elect(1),
        Step::Ask,
    ];
    let mut c = Cluster::new();
    for step in order {
        assert!(c.take(step), "{step:?}");
    }
    let newest = *c.replicas[&3].backups.last().unwrap();
    assert!(c.heard_of_newer(3, &newest));
    assert!(c.replicas[&3].known.proves(&newest));
}

#[test]
fn a_node_keeps_and_restores_only_right_backups_in_long_orders_of_events() {
    let (all, mut seed) = (steps(), 1_u64);
    let mut any = |below: usize| {
        // The generator of Knuth's MMIX: its high bits are the random ones.
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(seed >> 33).unwrap() % below
    };
    for _ in 0..20_000 {
        let (mut c, mut taken) = (Cluster::new(), Vec::new());
        while taken.len() < 14 && !c.is_lost() {
            // Rounds as often as all else, as what they find is what counts.
            let step = match any(3) {
                0 => Step::Round(Second::Heard),
                _ => all[any(all.len())],
            };
            taken.push(step);
            let _says = Says(&taken);
            let _happened = c.take(step);
        }
    }
}
