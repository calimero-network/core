//! Run groups from a logged write: `rungroups.create`, recorded on the outcome and applied with
//! the entry, where the node records the caller as the group's creator.

use super::HostCore;
use crate::groups::{
    GroupChange, GroupPolicy, BAD_MAX_USAGE, GROUP_RECORDS_UNREADABLE, MAX_OPEN_GROUPS,
    MAX_USAGE_REQUIRED, NOT_IN_RESULT_METHOD, TOO_MANY_GROUPS,
};
use crate::types::{Caller, HostDenied, InvocationKind};

impl HostCore {
    /// Creates a run group under `policy` and answers its id; the node records the caller as its
    /// creator. A budget is required unless the caller is a person calling directly, since an API
    /// key, another app or the app's own timer spends someone else's compute. Logged writes only.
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
        match policy.max_usage {
            Some(u) if u.fuel == 0 || u.wall_ms == 0 => {
                return Ok(Err(BAD_MAX_USAGE.to_owned()));
            }
            None if !self.is_direct_person() => return Ok(Err(MAX_USAGE_REQUIRED.to_owned())),
            _ => {}
        }
        let open = self
            .runs
            .open_groups()
            .map_err(|_| HostDenied::new(GROUP_RECORDS_UNREADABLE))?;
        if open + self.group_changes.len() >= MAX_OPEN_GROUPS {
            return Ok(Err(TOO_MANY_GROUPS.to_owned()));
        }
        let group = format!("g{}", self.unique_id()?);
        self.group_changes.push(GroupChange::Create {
            group: group.clone(),
            policy,
        });
        Ok(Ok(group))
    }

    /// Whether the run serves a person who called this app directly, not through another app.
    fn is_direct_person(&self) -> bool {
        matches!(self.inv.caller, Caller::Account(_)) && self.via.is_none()
    }
}
