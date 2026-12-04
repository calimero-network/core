//! Run groups from a logged write: `rungroups.create` and `runs.start-in`, recorded on the
//! outcome and judged again at apply, where the node records the caller as the group's creator.

use std::collections::BTreeSet;

use super::HostCore;
use crate::fuel::FUEL_STATE_ACCESS;
use crate::groups::{
    label_fits, GroupChange, GroupInfo, GroupInput, GroupLink, GroupPolicy, GroupSplice, Limits,
    BAD_FILE_BYTES, BAD_LABEL, BAD_MAX_USAGE, BAD_SPLICE, BUDGET_EXHAUSTED, GROUP_CREATOR_UNKNOWN,
    GROUP_RECORDS_UNREADABLE, GROUP_RUN_NO_ROOM, GROUP_RUN_TOO_MANY_STARTS, INDEX_TAKEN,
    INPUT_NOT_NAMEABLE, INPUT_TOO_LARGE, MAX_FINAL_LABELS, MAX_GROUP_INPUTS, MAX_GROUP_LABELS,
    MAX_GROUP_RUNS, MAX_GROUP_RUN_INPUTS, MAX_OPEN_GROUPS, MAX_OPEN_GROUPS_PER_CREATOR,
    MAX_SPLICES, MAX_USAGE_REQUIRED, NOT_IN_RESULT_METHOD, NO_SUCH_GROUP, ONE_GROUP_PER_CALL,
    TOO_MANY_FINAL_LABELS, TOO_MANY_GROUPS, TOO_MANY_GROUP_INPUTS, TOO_MANY_GROUP_RUNS,
    TOO_MANY_LABELS,
};
use crate::runs::{
    StartedRun, MAX_RUN_INPUTS, MAX_RUN_INPUT_BYTES, RUN_DUPLICATE_INPUT, RUN_INPUTS_TOO_LARGE,
    RUN_TOO_MANY_INPUTS, RUN_TOO_MANY_STARTS,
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
        if policy.max_file_bytes == 0 || policy.max_file_bytes > MAX_RUN_INPUT_BYTES {
            return Ok(Err(BAD_FILE_BYTES.to_owned()));
        }
        self.burn_bytes(policy.inputs.iter().map(String::len).sum());
        if policy.inputs.len() > MAX_GROUP_INPUTS {
            return Ok(Err(TOO_MANY_GROUP_INPUTS.to_owned()));
        }
        if !(policy.inputs.iter()).all(|id| self.provider.nameable(id, &self.inv.caller)) {
            return Ok(Err(INPUT_NOT_NAMEABLE.to_owned()));
        }
        let fits =
            |id: &String| (self.provider.info(id)).is_some_and(|i| i.size <= policy.max_file_bytes);
        if !policy.inputs.iter().all(fits) {
            return Ok(Err(INPUT_TOO_LARGE.to_owned()));
        }
        if policy.final_labels.len() > MAX_FINAL_LABELS {
            return Ok(Err(TOO_MANY_FINAL_LABELS.to_owned()));
        }
        if !policy.final_labels.iter().all(|l| label_fits(l)) {
            return Ok(Err(BAD_LABEL.to_owned()));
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

    /// Holds the later outputs of `label` in group `group`, though it is a final label.
    /// Logged writes only, by whoever may start runs in the group.
    pub fn group_close_label(
        &mut self,
        group: &str,
        label: &str,
    ) -> Result<Result<(), String>, HostDenied> {
        self.burn_bytes(group.len().saturating_add(label.len()));
        if !self.is_logged_write() {
            return Err(self.denied("rungroups.close-label"));
        }
        if !label_fits(label) {
            return Ok(Err(BAD_LABEL.to_owned()));
        }
        let acts = (self.runs.group(group))
            .map_err(|_| HostDenied::new(GROUP_RECORDS_UNREADABLE))?
            .is_some_and(|g| g.open && self.may_act_on(group, &g));
        if !acts {
            return Ok(Err(NO_SUCH_GROUP.to_owned()));
        }
        self.group_changes.push(GroupChange::CloseLabel {
            group: group.to_owned(),
            label: label.to_owned(),
        });
        Ok(Ok(()))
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
        inputs: &[GroupInput],
        splices: &[GroupSplice],
        limits: Option<Limits>,
    ) -> Result<Result<String, String>, HostDenied> {
        self.burn_bytes(link.group.len().saturating_add(link.label.len()));
        if inputs.len() > MAX_RUN_INPUTS {
            return Ok(Err(RUN_TOO_MANY_INPUTS.to_owned()));
        }
        if splices.len() > MAX_SPLICES {
            return Ok(Err(BAD_SPLICE.to_owned()));
        }
        let (mut caps, files) = match self.run_spec("runs.start-in", method, args, &[])? {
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
        if let Some(refused) = self.not_next_in(&link, &group) {
            return Ok(Err(refused.to_owned()));
        }
        if let Some(refused) =
            self.unfit_spec(&link.group, group.file_bytes, args, inputs, splices)?
        {
            return Ok(Err(refused.to_owned()));
        }
        if group.left.fuel == 0 || group.left.wall_ms < 1000 {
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
            group_inputs: inputs.to_vec(),
            splices: splices.to_vec(),
        });
        Ok(Ok(run))
    }

    /// Why `inputs` or `splices` cannot make a run now, judged on what the group's code already
    /// knows (positions, counts, its own args and the policy's bytes per file), never on an
    /// output's size or a result's content. Every item row the node read is charged.
    fn unfit_spec(
        &self,
        group: &str,
        file_bytes: u64,
        args: &[u8],
        inputs: &[GroupInput],
        splices: &[GroupSplice],
    ) -> Result<Option<&'static str>, HostDenied> {
        let files = (inputs.iter()).fold(0usize, |n, i| match i {
            GroupInput::Declared(_) => n.saturating_add(1),
            GroupInput::Outputs { count, .. } => n.saturating_add(*count as usize),
        });
        if files > MAX_GROUP_RUN_INPUTS {
            return Ok(Some(RUN_TOO_MANY_INPUTS));
        }
        if (files as u64).saturating_mul(file_bytes) > MAX_RUN_INPUT_BYTES {
            return Ok(Some(RUN_INPUTS_TOO_LARGE));
        }
        let declared: Vec<u32> = (inputs.iter())
            .filter_map(|i| match i {
                GroupInput::Declared(at) => Some(*at),
                GroupInput::Outputs { .. } => None,
            })
            .collect();
        if (1..declared.len()).any(|i| declared[..i].contains(&declared[i])) {
            return Ok(Some(RUN_DUPLICATE_INPUT));
        }
        let unreadable = |_| HostDenied::new(GROUP_RECORDS_UNREADABLE);
        let (rows, refused) = self.runs.inputs_ready(group, inputs).map_err(unreadable)?;
        // One row counter for the start: the splices read on from where the inputs stopped.
        let (rows, refused) = match refused {
            Some(code) => (rows, Some(code)),
            None => {
                (self.runs.splices_ready(group, args, splices, files, rows)).map_err(unreadable)?
            }
        };
        self.burn(u64::from(rows).saturating_mul(FUEL_STATE_ACCESS));
        Ok(refused)
    }

    /// Whether this invocation may act on group `id`: its creator's own call or xcall delivery,
    /// the result method of one of its runs, or a timer of the app. `init` and a migration never.
    pub(super) fn may_act_on(&self, id: &str, group: &GroupInfo) -> bool {
        match self.inv.kind {
            InvocationKind::Timer => true,
            InvocationKind::Call if self.inv.caller == Caller::System => {
                self.runs.ending_group().as_deref() == Some(id)
            }
            InvocationKind::Call | InvocationKind::XcallDeliver => {
                self.inv.caller == group.principal && self.via == group.via
            }
            _ => false,
        }
    }

    /// Why `link` is not its group's next start, counting this run's own starts: a new label past
    /// the label limit, the group past its run limit, or not its label's next index.
    fn not_next_in(&self, link: &GroupLink, group: &GroupInfo) -> Option<&'static str> {
        let here: Vec<&GroupLink> = (self.starts.iter())
            .filter_map(|s| s.group.as_ref())
            .filter(|l| l.group == link.group)
            .collect();
        let new_labels: BTreeSet<&str> = (here.iter())
            .map(|l| l.label.as_str())
            .filter(|l| !group.next.contains_key(*l))
            .collect();
        let known =
            group.next.contains_key(&link.label) || new_labels.contains(link.label.as_str());
        if !known && group.next.len() + new_labels.len() >= MAX_GROUP_LABELS {
            return Some(TOO_MANY_LABELS);
        }
        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let started = (group.next.values().map(|n| u64::from(*n)))
            .fold(count(here.len()), u64::saturating_add);
        if started >= MAX_GROUP_RUNS {
            return Some(TOO_MANY_GROUP_RUNS);
        }
        let mine = here.iter().filter(|l| l.label == link.label).count();
        let next = u64::from(group.next.get(&link.label).copied().unwrap_or(0)) + count(mine);
        (u64::from(link.index) != next).then_some(INDEX_TAKEN)
    }
}
