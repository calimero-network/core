//! Run groups from a logged write: `rungroups.create`, recorded on the outcome and applied with
//! the entry, where the node records the caller as the group's creator.

use super::HostCore;
use crate::groups::{
    label_fits, GroupChange, GroupInfo, GroupLink, GroupPolicy, Limits, BAD_LABEL, BAD_MAX_USAGE,
    BUDGET_EXHAUSTED, GROUP_CREATOR_UNKNOWN, GROUP_RECORDS_UNREADABLE, GROUP_RUN_NO_ROOM,
    GROUP_RUN_TOO_MANY_STARTS, INDEX_TAKEN, MAX_GROUP_LABELS, MAX_OPEN_GROUPS,
    MAX_OPEN_GROUPS_PER_CREATOR, MAX_USAGE_REQUIRED, NOT_IN_RESULT_METHOD, NO_SUCH_GROUP,
    ONE_GROUP_PER_CALL, TOO_MANY_GROUPS, TOO_MANY_LABELS,
};
use crate::runs::{StartedRun, RUN_TOO_MANY_STARTS};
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

    /// Starts a compute run in group `link.group` under the id `link` fixes; `link.index` must be
    /// its label's next. Only the group's creator's calls, the group's own result method and the
    /// app's timers may; `limits` lower the method's caps, and the node grants them from the
    /// group's budget.
    pub fn compute_start_in(
        &mut self,
        link: GroupLink,
        method: &str,
        args: &[u8],
        inputs: &[String],
        limits: Option<Limits>,
    ) -> Result<Result<String, String>, HostDenied> {
        self.burn_bytes(link.group.len().saturating_add(link.label.len()));
        let (mut caps, files) = match self.run_spec("runs.start-in", method, args, inputs)? {
            Ok(spec) => spec,
            Err(e) => return Ok(Err(e.to_owned())),
        };
        if !label_fits(&link.label) {
            return Ok(Err(BAD_LABEL.to_owned()));
        }
        let group = self
            .runs
            .group(&link.group)
            .map_err(|_| HostDenied::new(GROUP_RECORDS_UNREADABLE))?
            .filter(|g| g.open && self.may_act_on(&link.group, g));
        let Some(group) = group else {
            return Ok(Err(NO_SUCH_GROUP.to_owned()));
        };
        let started_here = |s: &&StartedRun| {
            s.group
                .as_ref()
                .is_some_and(|l| l.group == link.group && l.label == link.label)
        };
        let here = self.starts.iter().filter(started_here).count();
        let before = group.next.get(&link.label).copied();
        if before.is_none() && here == 0 && group.next.len() >= MAX_GROUP_LABELS {
            return Ok(Err(TOO_MANY_LABELS.to_owned()));
        }
        let next = u64::from(before.unwrap_or(0)) + u64::try_from(here).unwrap_or(u64::MAX);
        if u64::from(link.index) != next {
            return Ok(Err(INDEX_TAKEN.to_owned()));
        }
        if group
            .left
            .is_some_and(|left| left.fuel == 0 || left.wall_ms < 1000)
        {
            return Ok(Err(BUDGET_EXHAUSTED.to_owned()));
        }
        match self.start_room()? {
            Some(RUN_TOO_MANY_STARTS) => return Ok(Err(GROUP_RUN_TOO_MANY_STARTS.to_owned())),
            Some(_) => return Ok(Err(GROUP_RUN_NO_ROOM.to_owned())),
            None => {}
        }
        if let Some(l) = limits {
            caps.fuel = caps.fuel.min(l.fuel);
            caps.memory_mib = caps.memory_mib.min(l.memory_mib);
            caps.wall_secs = caps.wall_secs.min(l.wall_secs);
        }
        let run = link.run_id();
        self.starts.push(StartedRun {
            run: run.clone(),
            method: method.to_owned(),
            args: args.to_vec(),
            inputs: files,
            caps,
            group: Some(link),
        });
        Ok(Ok(run))
    }

    /// Whether this invocation may act on group `id`: its creator's own call, the result method
    /// of one of its runs, or a timer of the app.
    fn may_act_on(&self, id: &str, group: &GroupInfo) -> bool {
        match self.inv.kind {
            InvocationKind::Timer => true,
            InvocationKind::Call if self.inv.caller == Caller::System => {
                self.runs.ending_group().as_deref() == Some(id)
            }
            _ => self.inv.caller == group.principal && self.via == group.via,
        }
    }
}
