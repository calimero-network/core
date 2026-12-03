//! Run groups in a component app's state: a fixed policy the node enforces on every run started
//! inside one ([run groups](https://calimero-network.github.io/core/protocol/compute-actions/#run-groups)).
//!
//! A group is created by a logged run's outcome (`Outcome::group_changes`). Apply judges every
//! change again from the entry alone: the creator is the caller the entry records, never a field
//! of the change, so a leader cannot name another.

use calimero_app_host as host;
use calimero_log::StateTx;
use serde::{Deserialize, Serialize};

use super::budget::{Budget, Units};
use super::{get_row, put_row};
use crate::app::{rows, AppMachine};
use crate::types::Caller;

/// Where a group is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupState {
    Open,
}

/// The record of one run group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunGroup {
    pub id: String,
    /// Who created it, as the creating entry recorded its caller.
    pub principal: Caller,
    /// The app a person's call came through, when another app created it as them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub created_ts_ms: u64,
    pub state: GroupState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
}

/// What a group's creator fixes for its whole life, as the outcome carries it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_usage: Option<Units>,
}

/// A change a logged run made to the app's groups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GroupChange {
    Create { group: String, policy: GroupPolicy },
}

impl From<host::GroupChange> for GroupChange {
    fn from(change: host::GroupChange) -> Self {
        match change {
            host::GroupChange::Create { group, policy } => Self::Create {
                group,
                policy: GroupPolicy {
                    max_usage: policy.max_usage.map(|u| Units {
                        fuel: u.fuel,
                        wall_ms: u.wall_ms,
                    }),
                },
            },
        }
    }
}

/// Who a logged run acted for, as its entry records it.
#[derive(Clone, Copy, Debug)]
pub struct Acting<'a> {
    pub caller: &'a Caller,
    /// The app a person's call came through.
    pub via: Option<&'a str>,
    /// The run is a compute run's result method.
    pub result_method: bool,
}

impl Acting<'static> {
    /// The platform's own runs: timers, `init` and upgrades.
    pub const SYSTEM: Self = Self {
        caller: &Caller::System,
        via: None,
        result_method: false,
    };

    /// A compute run's result method.
    pub const RESULT_METHOD: Self = Self {
        caller: &Caller::System,
        via: None,
        result_method: true,
    };
}

impl Acting<'_> {
    /// Whether a person called the app directly: the one creator that may leave out a budget.
    fn is_direct_person(&self) -> bool {
        matches!(self.caller, Caller::Account { .. }) && self.via.is_none()
    }
}

impl AppMachine {
    /// The record of group `id`.
    #[must_use]
    pub fn run_group(&self, id: &str) -> Option<RunGroup> {
        let raw = self
            .state
            .kv
            .group()?
            .get_hidden(rows::CGROUP, id.as_bytes())?;
        crate::stored::read(&raw).ok()
    }

    /// Applies the group changes of a run that ended `Ok`; a change that breaks a rule is dropped.
    pub(super) fn apply_group_changes(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        acting: Acting<'_>,
        changes: &[GroupChange],
    ) {
        for change in changes {
            match change {
                GroupChange::Create { group, policy } => {
                    if Self::may_create(
                        tx,
                        &self.state.component.head.open_groups,
                        acting,
                        group,
                        policy,
                    ) {
                        let record = RunGroup {
                            id: group.clone(),
                            principal: acting.caller.clone(),
                            via: acting.via.map(str::to_owned),
                            created_ts_ms: ts_ms,
                            state: GroupState::Open,
                            budget: policy.max_usage.map(Budget::new),
                        };
                        put_row(tx, rows::CGROUP, group, &record);
                        let _new = self.state.component.head.open_groups.insert(group.clone());
                    }
                }
            }
        }
    }

    /// The host core's create rules, judged again on the entry and the app's records.
    fn may_create(
        tx: &StateTx<'_>,
        open: &std::collections::BTreeSet<String>,
        acting: Acting<'_>,
        group: &str,
        policy: &GroupPolicy,
    ) -> bool {
        let budget_ok = match policy.max_usage {
            Some(u) => u.fuel > 0 && u.wall_ms > 0,
            None => acting.is_direct_person(),
        };
        budget_ok
            && !acting.result_method
            && group.starts_with('g')
            && open.len() < host::MAX_OPEN_GROUPS
            && get_row::<RunGroup>(tx, rows::CGROUP, group).is_none()
    }
}
