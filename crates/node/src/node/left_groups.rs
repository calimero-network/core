//! The group an app left by a restore or an undo of an upgrade, kept in memory for a moment: the
//! seed reads the app's present secret values there once more before it fills the new group
//! ([Secrets](https://calimero-network.github.io/core/protocol/secrets/#a-restore-keeps-the-present-values)).
//! It is out of the node's app groups, so nothing runs, streams, backs up or answers from it, and
//! this node writes nothing to it; its Raft group goes on, for its leader to confirm that read.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use calimero_log::{Group, GroupId, NodeId, RpcRequest};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::Node;
use crate::app::AppMachine;
use crate::system::shard::is_app_group;
use crate::types::AppId;

/// How long a group its app left waits for the seed at most.
const LEFT_FOR: Duration = Duration::from_secs(10);
const NOTED: &str = "left-groups"; // the row of this node's store

/// The groups this node took out as no app uses them, each with its app, until their data is gone.
type Noted = BTreeMap<GroupId, AppId>;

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
    /// restore the app is under. `false`: there is none; stop it. Noted first either way, as this
    /// node may stop before its data is gone ([`Self::drop_noted_groups`]).
    pub(super) async fn leave_to_its_seed(&self, group: GroupId) -> bool {
        let of_app = self.sys_machine(|m| m.app_of_group(group).is_some());
        let Some(g) = self.app_group(group).filter(|_| !of_app) else {
            return false;
        };
        let app_id = g.read_local(|m, _| m.app_id.clone());
        if let Err(e) = self.edit_noted(|noted| drop(noted.insert(group, app_id.clone()))) {
            let error_kind = crate::log_safe::kind(e.as_ref());
            warn!(group, error_kind = %error_kind, "a group an app left stays: that it was left is not recorded");
            return true;
        }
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
            let earlier = earlier.group;
            self.write_last_pieces(&[Arc::clone(&earlier)], self.last_pieces_within())
                .await;
            self.drop_left(earlier.id(), Some(earlier)).await;
        }
        true
    }

    /// Whether `group` is one its app left that waits here for the seed.
    pub(super) fn waits_for_seed(&self, group: GroupId) -> bool {
        (self.left().waiting.values()).any(|l| l.group.id() == group)
    }

    /// Stop `group` and delete its data, then its note. What fails is done again by a later pass.
    pub(super) async fn drop_left(&self, group: GroupId, left: Option<Arc<Group<AppMachine>>>) {
        if self.stop_app_group(group, left).await {
            self.forget_noted(group);
        }
    }

    fn noted(&self) -> eyre::Result<Noted> {
        Ok(self.engine.get_node_meta(NOTED)?.unwrap_or_default())
    }

    fn edit_noted(&self, edit: impl FnOnce(&mut Noted)) -> eyre::Result<()> {
        let before = self.noted()?;
        let mut noted = before.clone();
        edit(&mut noted);
        if noted == before {
            return Ok(());
        }
        self.disk().put_node_meta(NOTED, &noted)
    }

    fn forget_noted(&self, group: GroupId) {
        if let Err(e) = self.edit_noted(|noted| drop(noted.remove(&group))) {
            debug!(group, error = %e, "the note of a group an app left stays for now");
        }
    }

    /// Delete the groups this node noted as left and does not run: it stopped before they were gone.
    /// Only once [`Self::out_of_use`] confirms it; the later passes ask again.
    pub(super) async fn drop_noted_groups(&self) {
        let noted = match self.noted() {
            Ok(noted) => noted,
            Err(e) => {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(error_kind = %error_kind, "the groups noted as left do not read, and stay");
                return;
            }
        };
        for (group, app_id) in noted {
            if self.engine.hosts(group) {
                continue;
            }
            match self.out_of_use(group, &app_id).await {
                Some(true) => match self.engine.remove_group(group).await {
                    Ok(()) => {
                        info!(group, app = %app_id, "deleted a group its app left");
                        self.forget_noted(group);
                    }
                    Err(e) => {
                        let error_kind = crate::log_safe::kind(e.as_ref());
                        warn!(group, error_kind = %error_kind, "a group an app left stays for now");
                    }
                },
                Some(false) => self.forget_noted(group),
                None => return,
            }
        }
    }

    /// Whether no app uses `group`, which `app_id` left, by a confirmed read of root and of the
    /// app's organization; `None` where they do not answer within `Config::read_wait`.
    async fn out_of_use(&self, group: GroupId, app_id: &str) -> Option<bool> {
        if !is_app_group(group) {
            return Some(false);
        }
        let now = Box::pin(self.app_now(app_id, &[]));
        let now = tokio::time::timeout(self.config.read_wait, now).await;
        let left = match now.ok()? {
            Ok((app, _org)) => app.group != group,
            Err(e) if e.status == 404 => true,
            Err(_) => return None,
        };
        // Root's records as that read confirmed them: another app's may name it.
        Some(left && self.sys_machine(|m| m.app_of_group(group).is_none()))
    }

    /// Stop the groups left whose app's restore ended, or that waited for [`LEFT_FOR`].
    pub(super) async fn stop_read_groups(&self) {
        let waiting: Vec<_> = {
            let mut left = self.left();
            left.asked.retain(|g, _| self.app_group(*g).is_some());
            let of = |(app_id, left): (&AppId, &Left)| (app_id.clone(), left.since);
            left.waiting.iter().map(of).collect()
        };
        let ends = |(app_id, since): &(AppId, Instant)| {
            since.elapsed() >= LEFT_FOR || !self.under_restore(app_id)
        };
        let gone = (waiting.into_iter().filter(ends)).map(|(app, _)| app);
        self.stop_waiting(gone.collect()).await;
    }

    /// Stop the group `app_id` left, if it waits here for a seed.
    pub(super) async fn stop_read_group(&self, app_id: &str) {
        self.stop_waiting(vec![app_id.to_owned()]).await;
    }

    async fn stop_waiting(&self, gone: Vec<AppId>) {
        let groups: Vec<_> = {
            let left = self.left();
            let group = |app: &AppId| Some(Arc::clone(&left.waiting.get(app)?.group));
            gone.iter().filter_map(group).collect()
        };
        // While they still wait here: a backup pass keeps the log of such a group.
        self.write_last_pieces(&groups, self.last_pieces_within())
            .await;
        for g in groups {
            let id = g.id();
            // Only itself: the app may have left another group here meanwhile.
            let itself = |_: &AppId, l: &mut Left| l.group.id() == id;
            let left = self.left().waiting.extract_if(itself).next();
            if let Some((_, left)) = left {
                self.drop_left(id, Some(left.group)).await;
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

    /// [`Self::stop_read_group`]. Tests only.
    #[cfg(feature = "testing")]
    pub async fn stop_left_group(&self, app_id: &str) {
        self.stop_read_group(app_id).await;
    }

    /// [`Self::out_of_use`]. Tests only.
    #[cfg(feature = "testing")]
    pub async fn group_out_of_use(&self, group: GroupId, app_id: &str) -> Option<bool> {
        self.out_of_use(group, app_id).await
    }

    /// Note `group` as one `app_id` left. Tests only.
    #[cfg(feature = "testing")]
    pub fn note_left_group(&self, group: GroupId, app_id: &str) {
        self.edit_noted(|noted| drop(noted.insert(group, app_id.to_owned())))
            .expect("the note is written");
    }

    /// The groups noted as left. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn noted_groups(&self) -> Vec<GroupId> {
        self.noted().expect("the note reads").into_keys().collect()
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
