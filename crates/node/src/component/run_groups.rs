//! Run groups in a component app's state: a fixed policy the node enforces on every run started
//! inside one ([run groups](https://calimero-network.github.io/core/protocol/compute-actions/#run-groups)).
//!
//! A group is created by a logged run's outcome (`Outcome::group_changes`). Apply judges every
//! change again from the entry alone: the creator is the caller the entry records, never a field
//! of the change, so a leader cannot name another.

use calimero_app_host as host;
use serde::{Deserialize, Serialize};

use super::budget::{Budget, Units};
use super::tables::AppTables;
use crate::app::AppMachine;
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
    /// The budget its caller stated, lowered by its policy.
    pub budget: Budget,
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
    /// The budget the caller stated (`CallEntry::max_usage`); a timer's or result method's none.
    pub max_usage: Option<Units>,
    /// The run is a compute run's result method.
    pub result_method: bool,
}

impl Acting<'static> {
    /// The platform's own runs: timers, `init` and upgrades.
    pub const SYSTEM: Self = Self {
        caller: &Caller::System,
        via: None,
        max_usage: None,
        result_method: false,
    };

    /// A compute run's result method.
    pub const RESULT_METHOD: Self = Self {
        caller: &Caller::System,
        via: None,
        max_usage: None,
        result_method: true,
    };
}

impl AppMachine {
    /// The record of group `id`.
    #[must_use]
    pub fn run_group(&self, id: &str) -> Option<RunGroup> {
        self.state.component.tables.run_groups().get(id)
    }

    /// Applies the group changes of a run that ended `Ok`; a change that breaks a rule is dropped.
    pub(super) fn apply_group_changes(
        &mut self,
        ts_ms: u64,
        acting: Acting<'_>,
        changes: &[GroupChange],
    ) {
        // A call creates at most one group; any further create in the outcome is dropped.
        let mut created = false;
        for change in changes {
            match change {
                GroupChange::Create { .. } if created => {}
                GroupChange::Create { group, policy } => {
                    created = true;
                    if let Some(max) = Self::create_budget(
                        &self.state.component.tables,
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
                            budget: Budget::new(max),
                        };
                        let _new = (self.state.component.tables.run_groups())
                            .insert(group.clone(), record);
                        let _new = self.state.component.head.open_groups.insert(group.clone());
                    }
                }
            }
        }
    }

    /// The budget a create gets: what its caller stated, lowered by the policy. None when it
    /// breaks a host core rule, judged again on the entry and the app's records.
    fn create_budget(
        tables: &AppTables,
        open: &std::collections::BTreeSet<String>,
        acting: Acting<'_>,
        group: &str,
        policy: &GroupPolicy,
    ) -> Option<Units> {
        let stated = acting.max_usage?;
        let account = acting.caller.account()?;
        let max = policy.max_usage.map_or(stated, |p| p.min(stated));
        let fits = max.fuel > 0
            && max.wall_ms > 0
            && !acting.result_method
            && group_id_fits(group)
            && open.len() < host::MAX_OPEN_GROUPS
            && opened_by(tables, open, account)? < host::MAX_OPEN_GROUPS_PER_CREATOR
            && !tables.run_groups().contains_key(group);
        fits.then_some(max)
    }
}

/// Whether `id` may name a group: `g`, then at most its byte limit with no `.` or `/`, which a
/// group run's id and item key use.
fn group_id_fits(id: &str) -> bool {
    id.starts_with('g') && id.len() <= host::MAX_GROUP_ID_BYTES && !id.contains(['.', '/'])
}

/// How many of the `open` groups were opened for `account`; none when a record is missing,
/// which the host refuses too.
fn opened_by(
    tables: &AppTables,
    open: &std::collections::BTreeSet<String>,
    account: &str,
) -> Option<usize> {
    let groups = tables.run_groups();
    let mut count = 0;
    for id in open {
        let group = groups.get(id)?;
        count += usize::from(group.principal.account() == Some(account));
    }
    Some(count)
}
