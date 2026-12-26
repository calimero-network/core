//! Which node backs an app up: a follower that is up to date, so that the leader's disk and CPU
//! serve the app, and the leader while no backup of that follower comes
//! ([operator](https://calimero-network.github.io/core/protocol/operator/#who-backs-an-app-up)).
//!
//! The leader learns of the follower's backups as it compares digests (`node/digests.rs`): each
//! replica answers the newest good backup in its own `--backup-dir`, and the leader's next ask
//! tells every replica the newest of all.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use calimero_log::{Group, GroupId, NodeId, Status};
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
/// How long an index a leader told counts: two rounds since it read it, which was at most
/// [`DIGEST_WAIT`] before it was heard.
const INDEX_FRESH_FOR: Duration = DIGEST_COMPARE_EVERY
    .saturating_mul(2)
    .saturating_sub(DIGEST_WAIT);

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

/// What an app group's leader tells its replicas of the app's backups.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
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
}

/// What this node knows of the backups of one app group.
#[derive(Debug, Default)]
struct Known {
    newest: Option<BackupAt>,
    /// When the node that has `newest`, or its leader, named it last.
    named_at: Option<Instant>,
    /// Who backs it up, as its leader said last.
    by: Option<NodeId>,
    /// Whether `newest` holds all of the app, as its leader said last.
    holds_all: bool,
    /// The index of the state on its leader, which node that was, and when it was heard.
    led_at: Option<(NodeId, u64, Instant)>,
    /// The last good backup in this node's own directory, whoever backs the app up now.
    own: Option<(BackupAt, FileStamps)>,
    /// As its leader: an index no backup of the writer covers, and the rounds since it was found.
    missing: Option<(u64, u32)>,
    /// As its leader: whether it backs the app up in the writer's place.
    stands_in: bool,
}

impl Known {
    /// Keeps the newest good backup `peer` has now, which may be none any more. The channel says
    /// which node answered, not the answer.
    fn found(&mut self, peer: NodeId, backup: Option<BackupAt>, now: u64) {
        let backup = backup.map(|b| self.dated(BackupAt { node: peer, ..b }, now));
        let others = self.newest.filter(|b| b.node != peer);
        self.newest = newer(others, backup);
        if self.newest.is_some_and(|b| b.node == peer) {
            self.named_at = Some(Instant::now());
        }
    }

    /// Keeps what `from` told, when it leads the group of `status`.
    fn told(&mut self, status: &Status, from: NodeId, note: BackupNote, now: u64) {
        if status.leader == Some(from) {
            self.by = Some(note.by);
            self.newest = note.newest.map(|b| self.dated(b, now));
            self.named_at = Some(Instant::now());
            self.holds_all = note.holds_all;
            self.led_at = note.index.map(|index| (from, index, Instant::now()));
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
        answer: Option<Option<BackupAt>>,
        now: u64,
    ) -> Option<Option<BackupAt>> {
        let backup = answer?.filter(|b| b.index <= last);
        self.found(peer, backup, now);
        Some(backup)
    }

    /// One round's answer of the writer, asked with the state at index `state` here: its newest
    /// good backup, or `None` when it did not answer; `held`: some node's backup holds that state.
    /// Decides whether this leader backs the app up itself.
    fn heard(&mut self, state: u64, answer: Option<Option<BackupAt>>, held: bool) {
        let Some(backup) = answer else {
            self.stands_in |= !held;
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

/// The log index of the last entry that `g`'s app applied: one of the group alone, as a new leader
/// begins with, moves nothing a backup is for. An app being filled names the group it came from, at
/// indexes of that one's log.
pub(super) fn state_index(g: &Group<AppMachine>) -> u64 {
    g.read_local(|m, applied| m.state.last_index.min(applied))
}

/// The newer of two backups of one group: at the higher index, then the one written last.
fn newer(a: Option<BackupAt>, b: Option<BackupAt>) -> Option<BackupAt> {
    a.into_iter()
        .chain(b)
        .max_by_key(|b| (b.index, b.written_at))
}

/// The voter that backs up the group of `status`: the first that does not lead, in an order every
/// node computes alike and that differs from group to group. The leader when no other votes.
fn writer(status: &Status) -> Option<NodeId> {
    let leader = status.leader?;
    let place = |node: &NodeId| {
        let of = [status.group.to_be_bytes(), node.to_be_bytes()].concat();
        let hash = ring::digest::digest(&ring::digest::SHA256, &of);
        hash.as_ref().to_vec()
    };
    let others = status.voters.iter().copied().filter(|v| *v != leader);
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
            status.is_some()
        });
        for (_, k) in known.iter_mut().filter(|(id, _)| !writers.contains_key(id)) {
            (k.missing, k.stands_in) = (None, false);
        }
    }

    /// Whether this node leads the group of `status` and backs it up in its writer's place.
    fn stands_in(&self, status: &Status) -> bool {
        status.is_leader && (self.known().get(&status.group)).is_some_and(|k| k.stands_in)
    }

    /// Keeps the good backup of `group` in this node's own directory, unless it knows a newer one:
    /// a pass that began before may end later.
    fn wrote(&self, group: GroupId, backup: BackupAt, files: FileStamps) {
        let mut known = self.known();
        let own = &mut known.entry(group).or_default().own;
        let at = |b: &BackupAt| (b.index, b.written_at);
        if (own.as_ref()).is_none_or(|(known, _)| at(known) <= at(&backup)) {
            *own = Some((backup, files));
        }
    }

    /// Forgets the own backups whose files changed, and those `is_wrong` names. Looks at the files
    /// without the lock, which requests wait for: the disk may hang.
    fn forget_own(&self, is_wrong: impl Fn(GroupId, &BackupAt) -> bool) {
        let own = |(group, k): (&GroupId, &Known)| Some((*group, k.own.clone()?));
        let all: Vec<_> = self.known().iter().filter_map(own).collect();
        for (group, looked_at) in all {
            let (backup, files) = &looked_at;
            if !is_wrong(group, backup) && backup::are_unchanged(files) {
                continue;
            }
            if let Some(k) = self.known().get_mut(&group) {
                let _gone = k.own.take_if(|own| *own == looked_at);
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
            writer(status)
        } else {
            status.leader
        }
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
        let own = self.own_backup(g).filter(|b| b.index <= g.applied());
        let (me, state) = (self.config.node_id, state_index(g));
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
        off_workers(|| self.backups_written.holds(at, g.id(), state_index(g)))
    }

    /// Whether this node asks how far `g` is before it backs its app up. Its leader asks unless it is
    /// the writer, as the others may have replaced one cut off, or when asked for `everything`.
    pub(super) fn asks_before_backup(&self, g: &Group<AppMachine>, everything: bool) -> bool {
        let status = g.status();
        everything || !status.is_leader || self.backup_writer(&status) != Some(self.config.node_id)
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
    pub(super) fn own_backup(&self, g: &Group<AppMachine>) -> Option<BackupAt> {
        let opens = self.backups_checked().is_none_or(|c| c.key_copy.good);
        let known = self.app_backups.known();
        let own = known.get(&g.id()).and_then(|k| k.own.as_ref());
        own.filter(|_| opens).map(|(backup, _)| *backup)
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
        let own = self.own_backup(g);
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
            let (by, newest) = self.app_backup(&g);
            let status = g.status();
            let holds_all =
                !self.app_backups.stands_in(&status) && self.holding_backup(&g, &status).is_some();
            // Its own word counts too, once another node leads and has not told anything yet.
            if let Some(k) = self.app_backups.known().get_mut(id) {
                k.holds_all = holds_all;
            }
            Some((
                *id,
                BackupNote {
                    by: by?,
                    newest,
                    index: Some(state_index(&g)),
                    holds_all,
                },
            ))
        };
        groups.iter().filter_map(note).collect()
    }

    /// Keeps what `leader` told of the app groups it leads.
    pub(crate) fn note_backups(&self, leader: NodeId, ask: &super::digests::DigestsAsk) {
        for id in &ask.groups {
            if let (Some(note), Some(g)) = (ask.backups.get(id), self.app_group(*id)) {
                let mut known = self.app_backups.known();
                known
                    .entry(*id)
                    .or_default()
                    .told(&g.status(), leader, *note, now_secs());
            }
        }
    }

    /// Notes what replica `peer` answered ([`Known::answered`]), asked with `applied` applied here.
    pub(super) fn heard_of_backup(
        &self,
        (group, applied): (GroupId, u64),
        peer: NodeId,
        writer: Option<NodeId>,
        answer: Option<Option<BackupAt>>,
    ) {
        let Some(g) = self.app_group(group) else {
            return;
        };
        let status = g.status();
        let last = status.last_log.unwrap_or(applied);
        let answer = {
            let mut known = self.app_backups.known();
            let known = known.entry(group).or_default();
            known.answered(peer, last, answer, now_secs())
        };
        if writer == Some(peer) {
            let held = self.holding_backup(&g, &status).is_some();
            let mut known = self.app_backups.known();
            let known = known.entry(group).or_default();
            known.heard(state_index(&g).min(applied), answer, held);
        }
    }

    /// How many apps this node leads and backs up in their writer's place.
    pub(crate) fn backups_stood_in(&self) -> u64 {
        let known = self.app_backups.known();
        known.values().filter(|k| k.stands_in).count() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn the_writers_are_spread_over_the_voters_that_do_not_lead() {
        let mut writes = BTreeMap::<NodeId, u32>::new();
        for group in 1..=300 {
            let by = writer(&status(group, Some(1), &[1, 2, 3])).unwrap();
            assert_eq!(writer(&status(group, Some(1), &[3, 2, 1])), Some(by));
            *writes.entry(by).or_default() += 1;
            // The one after it takes over while it leads itself, and hands back after.
            let next = writer(&status(group, Some(by), &[1, 2, 3])).unwrap();
            assert_ne!(next, by);
        }
        assert_eq!(writes.keys().copied().collect::<Vec<_>>(), [2, 3]);
        assert!(writes.values().all(|n| *n > 100), "{writes:?}");
    }

    #[test]
    fn a_lone_voter_backs_its_group_up_and_nobody_one_without_a_leader() {
        assert_eq!(writer(&status(5, Some(1), &[1])), Some(1));
        assert_eq!(writer(&status(5, None, &[1, 2, 3])), None);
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
        let mut k = Known::default();
        k.found(2, at(10), 100);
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
            };
            k.told(&status, 1, note, 100);
            let holding = k.holding((3, &status), 7, None, Instant::now());
            assert_eq!(holding.is_some(), holds_all);
        }
    }

    #[test]
    fn a_backup_of_an_entry_the_log_does_not_have_does_not_count() {
        let mut k = Known::default();
        assert_eq!(k.answered(2, 12, Some(at(13)), 100), Some(None));
        assert_eq!(k.newest, None);
        assert_eq!(k.answered(2, 12, Some(at(12)), 100), Some(at(12)));
        assert_eq!(k.newest, at(12));
        assert_eq!(k.answered(2, 12, None, 100), None);
        assert_eq!(k.newest, at(12));
    }

    #[test]
    fn a_node_names_no_backup_of_its_own_from_hearsay_nor_one_of_a_node_that_left() {
        let mut k = Known::default();
        k.found(2, at(7), 100);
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
            let k = known.entry(1).or_default();
            k.found(node, at(index).map(|b| BackupAt { node, ..b }), 100);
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
        let own = |group| own(group).map(|(b, _)| b.index);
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
        };
        let status = status(5, Some(1), &[1, 2, 3]);
        let mut k = Known::default();
        k.told(&status, 3, note, 100);
        assert_eq!((k.by, k.newest), (None, None));
        k.told(&status, 1, note, 100);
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
        };
        let mut k = Known::default();
        assert_eq!(k.leader_index(&led_by(1), Instant::now()), None);
        k.told(&led_by(1), 1, note(Some(9)), 100);
        let heard = k.led_at.unwrap().2;
        let two_rounds = 2 * DIGEST_COMPARE_EVERY;
        let fresh = heard + two_rounds - DIGEST_WAIT;
        assert_eq!(k.leader_index(&led_by(1), fresh), Some(9));
        assert_eq!(k.leader_index(&led_by(1), heard + two_rounds), None);
        assert_eq!(k.leader_index(&led_by(3), heard), None);
        // A leader on a release that does not tell it.
        k.told(&led_by(1), 1, note(None), 100);
        assert_eq!(k.leader_index(&led_by(1), heard), None);
    }

    #[test]
    fn a_backup_a_node_has_no_more_is_not_the_newest() {
        let mut k = Known::default();
        let claimed = at(7).map(|b| BackupAt { node: 9, ..b });
        k.found(2, claimed, 100);
        k.found(3, None, 100);
        assert_eq!(k.newest, at(7));
        k.found(2, at(5), 100);
        assert_eq!(k.newest, at(5));
        k.found(2, None, 100);
        assert_eq!(k.newest, None);

        let status = status(5, Some(1), &[1, 2, 3]);
        for newest in [at(7), None] {
            k.told(
                &status,
                1,
                BackupNote {
                    by: 2,
                    newest,
                    index: None,
                    holds_all: false,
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
        let (mut leader, mut other) = (Known::default(), Known::default());
        for now in [100, 160, 220] {
            leader.found(2, ahead(7), now);
            let newest = ahead(7);
            other.told(
                &status,
                1,
                BackupNote {
                    by: 2,
                    newest,
                    index: None,
                    holds_all: false,
                },
                now,
            );
            assert_eq!((written(&leader), written(&other)), (100, 100));
        }
        leader.found(2, ahead(8), 280);
        assert_eq!(written(&leader), 280);
    }

    #[test]
    fn a_node_forgets_groups_it_dropped_and_its_standing_in_where_it_leads_no_more() {
        let backups = AppBackups::default();
        for group in [1, 2, 3] {
            let mut known = backups.known();
            let k = known.entry(group).or_default();
            k.found(2, at(7), 100);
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
}
