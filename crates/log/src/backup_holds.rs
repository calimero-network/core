//! The log this node keeps for a backup that reads it ([`crate::Engine::hold_log`]): from which
//! entry on, per group, and when the node lets go of it. In memory only.
//!
//! Spec: [State, restarts and snapshots](https://calimero-network.github.io/core/protocol/replication/#state-restarts-and-snapshots)

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::cut::{Hold, Reason};
use crate::types::{GroupId, StorageError};

/// The log kept for a backup in one group, unless its followers may have more, until the node says.
pub const GROUP_MOST: u64 = 256 << 20;
/// The log kept for backups alone in all groups together, or `1 / NODE_DISK_PARTS` of the disk
/// if that is less, until the node says.
pub const NODE_MOST: u64 = 4 << 30;
const NODE_DISK_PARTS: u64 = 20;
/// Percent of the disk free: under the first nothing is kept, from the second on it is again.
const FREE_LOW: u64 = 15;
const FREE_ENOUGH: u64 = 20;

/// The bytes of the disk a directory is on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Space {
    pub free: u64,
    pub total: u64,
}

impl Space {
    /// `None` when the disk does not say. Blocks on it.
    pub(crate) fn of(dir: &Path) -> Option<Self> {
        let disk = rustix::fs::statvfs(dir).ok()?;
        let bytes = |blocks: u64| blocks.saturating_mul(disk.f_frsize);
        Some(Self {
            free: bytes(disk.f_bavail),
            total: bytes(disk.f_blocks),
        })
    }

    /// [`Space::of`] for what is kept for backups. In a test the disk does not say, so that no
    /// result depends on how full the machine's is.
    pub(crate) fn for_holds(dir: &Path) -> Option<Self> {
        if cfg!(feature = "testing") {
            return None;
        }
        Self::of(dir)
    }
}

/// Whether the disk is low, given whether it `was`: that stands while it does not answer.
fn low(was: bool, disk: Option<Space>) -> bool {
    disk.map_or(was, |d| {
        let below = if was { FREE_ENOUGH } else { FREE_LOW };
        u128::from(d.free) * 100 < u128::from(d.total) * u128::from(below)
    })
}

/// What all groups may keep for backups, of `most`.
fn node_most(most: u64, disk: Option<Space>) -> u64 {
    disk.map_or(most, |d| most.min(d.total / NODE_DISK_PARTS))
}

#[derive(Clone, Copy, Debug, Default)]
struct Held {
    after: u64,
    /// What the last check kept for this alone.
    bytes: u64,
    let_go: bool,
    counting: bool,
    /// Whether its reader was told that the log fills up, once for one place of the hold.
    told: bool,
    /// Told, and not taken yet ([`BackupHolds::take_filling`]).
    fills: bool,
    /// A cut went past it.
    broken: bool,
}

pub(crate) struct BackupHolds {
    groups: Mutex<HashMap<GroupId, Held>>,
    disk_low: AtomicBool,
    /// Held by the one count that runs ([`BackupHolds::count`]).
    turn: tokio::sync::Mutex<()>,
    filling: Arc<tokio::sync::Notify>,
    /// What one group may keep, and all together ([`BackupHolds::allow`]).
    group_most: AtomicU64,
    all_most: AtomicU64,
    /// What a test allows instead.
    #[cfg(feature = "testing")]
    test_group_most: std::sync::OnceLock<u64>,
    #[cfg(feature = "testing")]
    test_all_most: std::sync::OnceLock<u64>,
}

impl Default for BackupHolds {
    fn default() -> Self {
        Self {
            groups: Mutex::default(),
            disk_low: AtomicBool::default(),
            turn: tokio::sync::Mutex::default(),
            filling: Arc::default(),
            group_most: AtomicU64::new(GROUP_MOST),
            all_most: AtomicU64::new(NODE_MOST),
            #[cfg(feature = "testing")]
            test_group_most: std::sync::OnceLock::new(),
            #[cfg(feature = "testing")]
            test_all_most: std::sync::OnceLock::new(),
        }
    }
}

impl BackupHolds {
    fn groups(&self) -> MutexGuard<'_, HashMap<GroupId, Held>> {
        self.groups.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set(&self, group: GroupId, after: u64) {
        let mut groups = self.groups();
        // One let go stays so: a reader moves its hold faster than the cut check runs.
        let held = groups.entry(group).or_default();
        if held.after != after {
            held.after = after;
            (held.told, held.fills, held.broken) = (false, false, false);
        }
    }

    fn group_most(&self) -> u64 {
        #[cfg(feature = "testing")]
        if let Some(most) = self.test_group_most.get() {
            return *most;
        }
        self.group_most.load(Ordering::Relaxed)
    }

    /// From the next cut check on one group keeps at most `group` bytes, and all together `all`.
    pub(crate) fn allow(&self, group: u64, all: u64) {
        self.group_most.store(group, Ordering::Relaxed);
        self.all_most.store(all, Ordering::Relaxed);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn allowed(&self) -> (u64, u64) {
        let [group, all] = [&self.group_most, &self.all_most].map(|n| n.load(Ordering::Relaxed));
        (group, all)
    }

    /// [`Self::limit`] by what all groups may keep on a node with that `disk`.
    pub(crate) fn limit_on(&self, disk: Option<Space>) {
        self.limit(node_most(self.all_most.load(Ordering::Relaxed), disk));
    }

    #[cfg(feature = "testing")]
    pub(crate) fn keep_at_most(&self, bytes: u64) {
        let _first = self.test_group_most.set(bytes);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn keep_all_at_most(&self, bytes: u64) {
        let _first = self.test_all_most.set(bytes);
    }

    /// `bytes` of `group`'s log lie after `hold`: past half of what it may keep, the reader is told.
    pub(crate) fn grew(&self, group: GroupId, hold: Hold, bytes: u64) {
        if hold.most == 0 || bytes <= hold.most / 2 {
            return;
        }
        let mut groups = self.groups();
        if let Some(held) =
            (groups.get_mut(&group)).filter(|held| held.after == hold.after && !held.told)
        {
            (held.told, held.fills) = (true, true);
            self.filling.notify_one();
        }
    }

    pub(crate) fn filling(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.filling)
    }

    pub(crate) fn take_filling(&self) -> Vec<GroupId> {
        let mut groups = self.groups();
        let filling = groups
            .iter_mut()
            .filter_map(|(group, held)| std::mem::take(&mut held.fills).then_some(*group));
        filling.collect()
    }

    pub(crate) fn broke(&self, group: GroupId, hold: Hold) {
        if let Some(held) = self.groups().get_mut(&group) {
            held.broken |= held.after == hold.after;
        }
    }

    pub(crate) fn is_broken(&self, group: GroupId) -> bool {
        self.groups().get(&group).is_some_and(|held| held.broken)
    }

    /// [`Self::set`], also of one that was let go or broken, with no moment between without it.
    pub(crate) fn set_anew(&self, group: GroupId, after: u64) {
        let held = Held {
            after,
            ..Held::default()
        };
        let _before = self.groups().insert(group, held);
    }

    pub(crate) fn release(&self, group: GroupId) {
        let _held = self.groups().remove(&group);
    }

    /// A low disk is asked until it has enough again, whether or not a hold is left.
    pub(crate) fn needs_disk(&self) -> bool {
        self.disk_low.load(Ordering::Relaxed) || !self.groups().is_empty()
    }

    /// The hold on `group`'s log, whose followers may hold `followers` bytes of it.
    pub(crate) fn of(&self, group: GroupId, followers: u64) -> Option<Hold> {
        let held = self.groups().get(&group).copied()?;
        let off = held.let_go || self.disk_low.load(Ordering::Relaxed);
        Some(Hold {
            after: held.after,
            fixed: false,
            most: if off {
                0
            } else {
                followers.max(self.group_most())
            },
            reason: Reason::Backup,
        })
    }

    /// Whether `group`'s log is kept for a backup now, so that its size has to be known.
    pub(crate) fn holds(&self, group: GroupId) -> bool {
        self.of(group, 0).is_some_and(|hold| hold.most > 0)
    }

    /// Whether `group`'s log, of no known size, is kept and no count of it was asked for yet: the
    /// caller then runs [`BackupHolds::count`].
    pub(crate) fn needs_count(&self, group: GroupId) -> bool {
        let kept = self.holds(group);
        let mut groups = self.groups();
        let held = groups.get_mut(&group).filter(|_| kept);
        held.is_some_and(|held| !std::mem::replace(&mut held.counting, true))
    }

    /// `count` the log of `group`, one group of the node at a time.
    pub(crate) async fn count(
        &self,
        group: GroupId,
        count: impl Future<Output = Result<(), StorageError>>,
    ) {
        let _turn = self.turn.lock().await;
        self.counted(group, count.await);
    }

    /// How the count of `group`'s log went: one of no known size is not kept, since no limit
    /// would hold it.
    fn counted(&self, group: GroupId, count: Result<(), StorageError>) {
        let mut groups = self.groups();
        let Some(held) = groups.get_mut(&group) else {
            return;
        };
        held.counting = false;
        if let Err(error) = count {
            tracing::warn!(group, %error, "the log kept for a backup could not be counted: it is let go");
            (held.bytes, held.let_go) = (0, true);
        }
    }

    pub(crate) fn note(&self, group: GroupId, bytes: u64) {
        if let Some(held) = self.groups().get_mut(&group) {
            held.bytes = bytes;
        }
    }

    #[cfg(all(test, feature = "testing"))]
    pub(crate) fn kept(&self, group: GroupId) -> u64 {
        self.groups().get(&group).map_or(0, |held| held.bytes)
    }

    pub(crate) fn check_disk(&self, disk: Option<Space>) {
        let was = self.disk_low.load(Ordering::Relaxed);
        let now = low(was, disk);
        self.disk_low.store(now, Ordering::Relaxed);
        if now && !was {
            tracing::warn!(?disk, "the disk is low: no log is kept for backups");
        }
    }

    /// Let go of the largest until all groups together keep under three quarters of `most`, once
    /// they keep more than it.
    pub(crate) fn limit(&self, most: u64) {
        #[cfg(feature = "testing")]
        let most = self.test_all_most.get().copied().unwrap_or(most);
        let mut groups = self.groups();
        let mut sum = groups.values().map(|h| h.bytes).sum::<u64>();
        if sum <= most {
            return;
        }
        let mut largest: Vec<_> = groups.iter_mut().collect();
        largest.sort_by_key(|(_, h)| std::cmp::Reverse(h.bytes));
        for (group, held) in largest {
            if sum < most / 4 * 3 {
                break;
            }
            sum -= held.bytes;
            tracing::warn!(
                group,
                bytes = held.bytes,
                most,
                "too much log is kept for backups"
            );
            (held.bytes, held.let_go) = (0, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    const GIB: u64 = 1 << 30;

    fn most(holds: &BackupHolds, group: GroupId) -> u64 {
        holds.of(group, 0).unwrap().most
    }

    #[test]
    fn all_groups_keep_4_gib_or_a_twentieth_of_the_disk() {
        let disk = |total| Some(Space { free: 0, total });
        assert_eq!(node_most(NODE_MOST, None), 4 * GIB);
        assert_eq!(node_most(NODE_MOST, disk(1000 * GIB)), 4 * GIB);
        assert_eq!(node_most(NODE_MOST, disk(40 * GIB)), 2 * GIB);
        assert_eq!(node_most(64 * GIB, disk(1000 * GIB)), 50 * GIB);
    }

    #[test]
    fn what_may_be_kept_changes_while_logs_are_held() {
        let holds = BackupHolds::default();
        for group in [1, 2] {
            holds.set(group, 7);
            holds.note(group, GIB);
        }
        assert_eq!(most(&holds, 1), GROUP_MOST);
        holds.allow(2 * GIB, 2 * GIB);
        assert_eq!(most(&holds, 1), 2 * GIB);
        holds.limit_on(None);
        assert_eq!([1, 2].map(|g| most(&holds, g) > 0), [true, true]);
        holds.allow(64 << 20, 2 * GIB - 1);
        assert_eq!(most(&holds, 1), 64 << 20);
        holds.limit_on(None);
        assert_eq!(
            [1, 2]
                .map(|g| most(&holds, g) > 0)
                .iter()
                .filter(|on| **on)
                .count(),
            1
        );
    }

    #[test]
    fn the_groups_that_keep_the_most_let_go_first() {
        let holds = BackupHolds::default();
        for (group, bytes) in [(1, 30), (2, 50), (3, 20)] {
            holds.set(group, 7);
            holds.note(group, bytes);
        }
        holds.limit(100);
        assert!((1..=3).all(|g| most(&holds, g) > 0), "at the limit");
        // 95 is under it and not under three quarters: 45 is.
        holds.note(3, 25);
        holds.limit(100);
        assert_eq!([1, 2, 3].map(|g| most(&holds, g) > 0), [true, false, true]);
        holds.set(2, 9);
        assert_eq!(most(&holds, 2), 0, "moved, it is still let go");
        holds.set_anew(2, 9);
        assert!(most(&holds, 2) > 0, "kept again");
        holds.set(2, 3);
        assert_eq!(holds.of(2, 0).unwrap().after, 3, "moved backwards");
        // Exactly three quarters are too many still.
        for (group, bytes) in [(1, 75), (2, 76), (3, 0)] {
            holds.note(group, bytes);
        }
        holds.limit(100);
        assert_eq!([1, 2, 3].map(|g| most(&holds, g) > 0), [false, false, true]);
    }

    #[test]
    fn one_group_keeps_256_mib_or_what_its_followers_may() {
        let holds = BackupHolds::default();
        holds.set(1, 7);
        assert_eq!(most(&holds, 1), 256 << 20);
        assert_eq!(holds.of(1, 512 << 20).unwrap().most, 512 << 20);
    }

    #[tokio::test]
    async fn a_reader_is_told_once_that_the_log_it_keeps_fills_up() {
        let holds = BackupHolds::default();
        let grew = |bytes| holds.grew(1, holds.of(1, 0).unwrap(), bytes);
        let told = || async {
            let within = Duration::from_millis(20);
            (tokio::time::timeout(within, holds.filling().notified()).await).is_ok()
        };
        holds.set(1, 7);
        grew(GROUP_MOST / 2);
        assert!(!told().await, "half is not over it");
        grew(GROUP_MOST / 2 + 1);
        assert!(told().await);
        assert_eq!(holds.take_filling(), [1]);
        // It is being read: not again, however much comes.
        grew(GROUP_MOST);
        holds.set(1, 7);
        grew(GROUP_MOST);
        assert!(!told().await);
        assert!(holds.take_filling().is_empty());
        holds.set(1, 9);
        grew(GROUP_MOST);
        let judged = holds.of(1, 0).unwrap();
        holds.broke(1, judged);
        assert!(holds.is_broken(1));
        holds.set(1, 11);
        assert!(
            !holds.is_broken(1) && holds.take_filling().is_empty(),
            "moved since"
        );
        // What was found of the place before says nothing of this one.
        holds.broke(1, judged);
        holds.grew(1, judged, GROUP_MOST);
        assert!(!holds.is_broken(1) && holds.take_filling().is_empty());
        // One that was let go keeps nothing that could fill up.
        holds.limit(0);
        holds.note(1, 5);
        holds.limit(1);
        grew(GROUP_MOST);
        assert!(holds.take_filling().is_empty());
    }

    /// What the last checks kept is over any disk's limit here.
    #[tokio::test]
    async fn the_supervisor_applies_the_nodes_limits() {
        let dir = tempfile::tempdir().unwrap();
        let holds = Arc::new(BackupHolds::default());
        holds.set(1, 7);
        holds.note(1, 5 * GIB);
        holds.disk_low.store(true, Ordering::Relaxed);
        let groups = Arc::default();
        let checks = crate::snapshot_supervisor(
            Arc::downgrade(&groups),
            1,
            None,
            crate::LogBudget::default(),
            Arc::clone(&holds),
            dir.path().to_owned(),
        );
        let ended = tokio::time::timeout(Duration::from_millis(500), checks).await;
        assert!(ended.is_err());
        assert!(holds.groups()[&1].let_go);
        let still = low(true, Space::for_holds(dir.path()));
        assert_eq!(holds.disk_low.load(Ordering::Relaxed), still);
    }

    #[test]
    fn a_log_that_cannot_be_counted_is_let_go_until_it_is_held_again() {
        let holds = BackupHolds::default();
        assert!(!holds.needs_count(1));
        holds.set(1, 7);
        holds.set(2, 7);
        assert!(holds.needs_count(1));
        assert!(!holds.needs_count(1), "asked for already");
        holds.counted(1, Ok(()));
        assert!(holds.needs_count(1), "it was set anew meanwhile");
        holds.counted(1, Err(crate::store::io("EIO")));
        assert_eq!([1, 2].map(|g| holds.needs_count(g)), [false, true]);
        holds.set(1, 7);
        assert!(!holds.needs_count(1), "only moved");
        holds.release(1);
        holds.set(1, 7);
        assert!(holds.needs_count(1));
    }

    #[test]
    fn a_low_disk_keeps_nothing_until_it_has_enough_again() {
        let holds = BackupHolds::default();
        holds.set(1, 7);
        let free = |percent| {
            Some(Space {
                free: percent,
                total: 100,
            })
        };
        let kept = |disk| {
            holds.check_disk(disk);
            most(&holds, 1) > 0
        };
        assert!(kept(free(15)));
        assert!(kept(free(19)), "between the marks, coming down");
        assert!(!kept(free(14)));
        assert!(!kept(free(19)), "between the marks, going up");
        holds.set(1, 8);
        assert_eq!(most(&holds, 1), 0, "none is taken");
        holds.release(1);
        assert!(holds.needs_disk(), "low with no hold left");
        holds.set(1, 8);
        assert!(kept(free(20)));
        assert!(kept(None), "it had enough when it last answered");
        assert!(!kept(free(14)));
        assert!(!kept(None), "it was low when it last answered");
    }

    #[test]
    fn the_disk_says_what_it_has() {
        let disk = Space::of(&std::env::temp_dir()).unwrap();
        assert!(0 < disk.free && disk.free <= disk.total, "{disk:?}");
        assert!(Space::of(Path::new("/nowhere/at/all")).is_none());
    }
}
