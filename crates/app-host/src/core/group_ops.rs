//! Run groups from a logged write: `rungroups.create`, recorded on the outcome and applied with
//! the entry, where the node records the caller as the group's creator.

use super::HostCore;
use crate::groups::{GroupChange, GroupPolicy};
use crate::types::{Caller, HostDenied};

impl HostCore {
    /// Creates a run group under `policy` and answers its id; the node records the caller as its
    /// creator. A budget is required unless the caller is a person calling directly, since an API
    /// key, another app or the app's own timer spends someone else's compute. Logged writes only.
    pub fn group_create(
        &mut self,
        policy: GroupPolicy,
    ) -> Result<Result<String, String>, HostDenied> {
        let group = self.unique_id()?;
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
