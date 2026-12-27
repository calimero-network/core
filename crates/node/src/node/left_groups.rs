//! The group an app left by a restore or an undo of an upgrade, kept in memory for a moment: the
//! seed reads the app's present secret values there once more before it fills the new group
//! ([Secrets](https://calimero-network.github.io/core/protocol/secrets/#a-restore-keeps-the-present-values)).
//! It is out of the node's app groups, so nothing runs, streams, backs up or answers from it, and
//! this node writes nothing to it; its Raft group goes on, for its leader to confirm that read.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use calimero_log::{Group, GroupId, NodeId, RpcRequest};
use tokio::time::Instant;

use super::Node;
use crate::app::AppMachine;
use crate::types::AppId;

/// How long a group its app left waits for the seed at most.
const LEFT_FOR: Duration = Duration::from_secs(10);

pub(super) type LeftGroups = Mutex<AllLeft>;

#[derive(Default)]
pub(super) struct AllLeft {
    /// One per app: the newest it left.
    waiting: HashMap<AppId, Left>,
    /// When a voter first asked for a group its app left that is still among the app groups here.
    asked: HashMap<GroupId, Instant>,
}

pub(super) struct Left {
    group: Arc<Group<AppMachine>>,
    since: Instant,
}

impl Node {
    fn left(&self) -> MutexGuard<'_, AllLeft> {
        (self.left_groups.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `app_id` is under a restore from a backup, whose seed may still read the group left.
    fn under_restore(&self, app_id: &str) -> bool {
        self.sys(|s| {
            let app = s.apps.records.get(app_id);
            let restore = app.and_then(|a| a.restore.as_ref());
            restore.is_some_and(|r| r.source.is_some())
        })
    }

    /// Take `group`, which its app left, out of the app groups and let it wait for the seed of the
    /// restore the app is under. `false`: there is none; stop it.
    pub(super) async fn leave_to_its_seed(&self, group: GroupId) -> bool {
        let of_app = self.sys_machine(|m| m.app_of_group(group).is_some());
        let Some(g) = self.app_group(group).filter(|_| !of_app) else {
            return false;
        };
        let app_id = g.read_local(|m, _| m.app_id.clone());
        if !self.under_restore(&app_id) {
            return false;
        }
        g.end_proposals();
        // In here before it is out of there: the seed may ask in between.
        let earlier = {
            let mut left = self.left();
            let since = left.asked.remove(&group).unwrap_or_else(Instant::now);
            let group = Arc::clone(&g);
            left.waiting.insert(app_id.clone(), Left { group, since })
        };
        let _out = self.apps.write().ok().and_then(|mut a| a.remove(&group));
        g.read_local(|m, _| m.wake_streams());
        if let Some(earlier) = earlier {
            self.stop_app_group(earlier.group.id(), Some(earlier.group))
                .await;
        }
        true
    }

    /// Stop the groups left whose app's restore ended, or that waited for [`LEFT_FOR`].
    pub(super) async fn stop_read_groups(&self) {
        let waiting: Vec<_> = {
            let mut left = self.left();
            left.asked.retain(|g, _| self.app_group(*g).is_some());
            let of = |(app_id, left): (&AppId, &Left)| (app_id.clone(), left.since);
            left.waiting.iter().map(of).collect()
        };
        for (app_id, since) in waiting {
            if since.elapsed() < LEFT_FOR && self.under_restore(&app_id) {
                continue;
            }
            let left = self.left().waiting.remove(&app_id);
            if let Some(left) = left {
                self.stop_app_group(left.group.id(), Some(left.group)).await;
            }
        }
    }

    /// Group `group` of `app_id`, where it is the app's here or the one it left.
    pub(super) fn group_to_read(
        &self,
        app_id: &str,
        group: GroupId,
    ) -> Option<Arc<Group<AppMachine>>> {
        let of_app = |g: &Arc<Group<AppMachine>>| g.read_local(|m, _| m.app_id == app_id);
        let left = || {
            let left = self.left();
            let g = left.waiting.get(app_id).map(|l| &l.group);
            g.filter(|g| g.id() == group).cloned()
        };
        self.app_group(group).or_else(left).filter(of_app)
    }

    /// Whether `caller`, on `release`, may hold the data of the app that left `group`, and votes in
    /// that group; `None` where it does not wait here for a seed, or `rpc` is not what its leader's
    /// confirmed read and an election need: a leader that has yet to learn of the restore gets no
    /// new call confirmed here. A new leader's blank entry also commits a call already in this
    /// node's log, which began before the restore.
    pub(crate) fn left_group_admits(
        &self,
        group: GroupId,
        (caller, release): (NodeId, Option<&str>),
        rpc: &RpcRequest,
    ) -> Option<(bool, bool)> {
        let needed = matches!(rpc, RpcRequest::Append(_) | RpcRequest::Vote(_));
        if !(needed && rpc.asks_for_no_change()) {
            return None;
        }
        let (g, app_id) = self.waiting(group)?;
        let approved = self.sys(|s| {
            let app = s.apps.records.get(&app_id)?;
            Some(s.release_may_hold(app, release))
        })?;
        Some((approved, g.status().voters.contains(&caller)))
    }

    /// Group `group` and its app, while it waits here for a seed or is about to: this node may not
    /// have taken it out of the app groups yet. Never one that another took the place of.
    fn waiting(&self, group: GroupId) -> Option<(Arc<Group<AppMachine>>, AppId)> {
        let of = |g: &Group<AppMachine>| g.read_local(|m, _| m.app_id.clone());
        let soon = self.app_group(group).map(|g| (of(&g), g));
        let soon = soon.filter(|(app_id, _)| self.under_restore(app_id));
        let (g, since) = {
            let mut left = self.left();
            let here = left.waiting.values().find(|l| l.group.id() == group);
            match (here.map(|l| (Arc::clone(&l.group), l.since)), soon) {
                (Some(here), _) => here,
                (None, Some((app_id, g))) if !left.waiting.contains_key(&app_id) => {
                    let since = left.asked.entry(group).or_insert_with(Instant::now);
                    (g, *since)
                }
                _ => return None,
            }
        };
        let app_id = of(&g);
        let waits = since.elapsed() < LEFT_FOR && self.under_restore(&app_id);
        waits.then_some((g, app_id))
    }

    /// The group `app_id` left, while it waits here. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn left_group(&self, app_id: &str) -> Option<Arc<Group<AppMachine>>> {
        self.left()
            .waiting
            .get(app_id)
            .map(|l| Arc::clone(&l.group))
    }
}
