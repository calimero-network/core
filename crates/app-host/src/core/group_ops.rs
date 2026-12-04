//! Run groups from a logged write: `rungroups.create`, recorded on the outcome and applied with
//! the entry, where the node records the caller as the group's creator.

use super::HostCore;
use crate::groups::{
    GroupChange, GroupPolicy, BAD_MAX_USAGE, GROUP_CREATOR_UNKNOWN, GROUP_RECORDS_UNREADABLE,
    MAX_OPEN_GROUPS, MAX_OPEN_GROUPS_PER_CREATOR, MAX_USAGE_REQUIRED, NOT_IN_RESULT_METHOD,
    ONE_GROUP_PER_CALL, TOO_MANY_GROUPS,
};
use crate::types::{Caller, HostDenied, InvocationKind};

impl HostCore {
    /// Creates a run group under `policy` and answers its id; the node records the caller as its
    /// creator. A call creates at most one, under the budget its own caller stated, which the
    /// policy may only lower and no xcall carries on. Logged writes only.
    pub fn group_create(
        &mut self,
        policy: GroupPolicy,
    ) -> Result<Result<String, String>, HostDenied> {
        if !self.is_logged_write() {
            return Err(self.denied("rungroups.create"));
        }
        if self.inv.kind == InvocationKind::Call && self.inv.caller == Caller::System {
            return Ok(Err(NOT_IN_RESULT_METHOD.to_owned()));
        }
        if !self.group_changes.is_empty() {
            return Ok(Err(ONE_GROUP_PER_CALL.to_owned()));
        }
        if self.inv.caller.account().is_none() {
            return Ok(Err(GROUP_CREATOR_UNKNOWN.to_owned()));
        }
        if self.max_usage.is_none() {
            return Ok(Err(MAX_USAGE_REQUIRED.to_owned()));
        }
        if policy
            .max_usage
            .is_some_and(|u| u.fuel == 0 || u.wall_ms == 0)
        {
            return Ok(Err(BAD_MAX_USAGE.to_owned()));
        }
        let open = self
            .runs
            .open_groups(&self.inv.caller)
            .map_err(|_| HostDenied::new(GROUP_RECORDS_UNREADABLE))?;
        if open.all >= MAX_OPEN_GROUPS || open.by_creator >= MAX_OPEN_GROUPS_PER_CREATOR {
            return Ok(Err(TOO_MANY_GROUPS.to_owned()));
        }
        // The run ids of its runs are `<group>.<label>.<index>`, so a group id has no dot.
        let group = format!("g{}", self.unique_id()?.replace('.', "-"));
        self.group_changes.push(GroupChange::Create {
            group: group.clone(),
            policy,
        });
        Ok(Ok(group))
    }
}
