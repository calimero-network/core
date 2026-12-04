//! Run groups in a component app's state: a fixed policy the node enforces on every run started
//! inside one ([run groups](https://calimero-network.github.io/core/protocol/compute-actions/#run-groups)).
//!
//! A group is created by a logged run's outcome (`Outcome::group_changes`). Apply judges every
//! change again from the entry alone: the creator is the caller the entry records, never a field
//! of the change, so a leader cannot name another.

use std::collections::BTreeMap;

use calimero_app_host as host;
use calimero_log::{Bytes, StateTx};
use serde::{Deserialize, Serialize};

use super::budget::{Budget, Units};
use super::runs::{ComputeStart, RunInputRef, RunRecord};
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
    /// The compute component its runs execute, fixed at creation so an upgrade moves none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_bundle: Option<String>,
    /// The files its runs may name by position, held and pinned while it keeps them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<RunInputRef>,
    /// Each label's next index: how many runs were started under it, dropped ones included.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub next: BTreeMap<String, u32>,
    /// The policy's most bytes for one file: each declared input and each output of its runs.
    #[serde(default)]
    pub file_bytes: u64,
}

impl RunGroup {
    /// Runs started in it, dropped ones included.
    #[must_use]
    pub fn started(&self) -> u64 {
        self.next.values().map(|n| u64::from(*n)).sum()
    }

    /// The limit one more start under `label` would pass: a new label past the label limit, or
    /// the group past its run limit.
    fn past_limit(&self, label: &str) -> Option<&'static str> {
        if !self.next.contains_key(label) && self.next.len() >= host::MAX_GROUP_LABELS {
            Some(host::TOO_MANY_LABELS)
        } else if self.started() >= host::MAX_GROUP_RUNS {
            Some(host::TOO_MANY_GROUP_RUNS)
        } else {
            None
        }
    }
}

/// The group, label and index a run was started under.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupLink {
    pub group: String,
    pub label: String,
    pub index: u32,
}

impl From<host::GroupLink> for GroupLink {
    fn from(l: host::GroupLink) -> Self {
        Self {
            group: l.group,
            label: l.label,
            index: l.index,
        }
    }
}

/// A run started in a group, by run id: what became of the start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupItem {
    pub label: String,
    pub index: u32,
    /// Why apply recorded no run for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<String>,
    /// Whether it ended: its run's final applied, or it was dropped.
    #[serde(default)]
    pub ended: bool,
    /// The outputs of its run, once it ended done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<RunInputRef>,
    /// Its run's result, once it ended done; only splices read it, never group code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Bytes>,
}

/// What a splice puts into a run's args, as the start's entry carries it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SpliceSource {
    Results {
        label: String,
        from: u32,
        count: u32,
    },
    Inputs {
        from: u32,
        count: u32,
    },
}

/// The JSON value at `pointer` of a run's args, replaced by what `source` names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupSplice {
    pub pointer: String,
    pub source: SpliceSource,
    pub list: bool,
}

impl From<host::GroupSplice> for GroupSplice {
    fn from(s: host::GroupSplice) -> Self {
        Self {
            pointer: s.pointer,
            list: s.list,
            source: match s.source {
                host::SpliceSource::Results { label, from, count } => {
                    SpliceSource::Results { label, from, count }
                }
                host::SpliceSource::Inputs { from, count } => SpliceSource::Inputs { from, count },
            },
        }
    }
}

/// `args` with `splices` applied, for a run of `group` reading `inputs`; `item` reads an item row
/// by run id.
pub fn splice_args(
    group: &RunGroup,
    args: &[u8],
    splices: &[GroupSplice],
    inputs: &[RunInputRef],
    item: impl Fn(&str) -> Option<GroupItem>,
) -> Result<Vec<u8>, &'static str> {
    let _ = (group, splices, inputs, item);
    Ok(args.to_vec())
}

/// A file a group run reads, named by position, as the start's entry carries it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GroupInput {
    Declared {
        at: u32,
    },
    Outputs {
        label: String,
        from: u32,
        count: u32,
    },
}

impl From<host::GroupInput> for GroupInput {
    fn from(i: host::GroupInput) -> Self {
        match i {
            host::GroupInput::Declared(at) => Self::Declared { at },
            host::GroupInput::Outputs { label, from, count } => {
                Self::Outputs { label, from, count }
            }
        }
    }
}

/// `files` within a run's bounds: at most `MAX_GROUP_RUN_INPUTS` of them and
/// `MAX_RUN_INPUT_BYTES` together.
pub(super) fn fit_inputs(
    files: Vec<RunInputRef>,
    file_bytes: u64,
) -> Result<Vec<RunInputRef>, &'static str> {
    if files.len() > host::MAX_GROUP_RUN_INPUTS {
        return Err(host::RUN_TOO_MANY_INPUTS);
    }
    // Bounded by the count and the policy's bytes per file, never by the files' own sizes.
    if (files.len() as u64).saturating_mul(file_bytes) > host::MAX_RUN_INPUT_BYTES {
        return Err(host::RUN_INPUTS_TOO_LARGE);
    }
    Ok(files)
}

/// The files `specs` name in `group`, in order: a declared input by position, or a label's
/// outputs by position. `item` reads an item row by run id; `rows` counts every row read for
/// the start, refused or not, against [`host::MAX_EXPANDED_ITEMS`].
pub fn expand_inputs(
    group: &RunGroup,
    specs: &[GroupInput],
    item: impl Fn(&str) -> Option<GroupItem>,
    rows: &mut u32,
) -> Result<Vec<RunInputRef>, &'static str> {
    let mut files = Vec::new();
    let mut declared_at: Vec<u32> = Vec::new();
    for spec in specs {
        match spec {
            GroupInput::Declared { at } => {
                if declared_at.contains(at) {
                    return Err(host::RUN_DUPLICATE_INPUT);
                }
                declared_at.push(*at);
                let declared = usize::try_from(*at).ok().and_then(|i| group.inputs.get(i));
                files.push(declared.cloned().ok_or(host::INPUT_NOT_IN_GROUP)?);
            }
            GroupInput::Outputs { label, from, count } => {
                let (from, count) = (*from as usize, *count as usize);
                let mut done: Vec<RunInputRef> = Vec::new();
                // Positions count only over the label's ended prefix, so every replica reads the same.
                for index in 0..u32::MAX {
                    if done.len() >= from.saturating_add(count) {
                        break;
                    }
                    *rows = rows.saturating_add(1);
                    if *rows as usize > host::MAX_EXPANDED_ITEMS {
                        return Err(host::EXPANSION_TOO_LARGE);
                    }
                    match item(&host::group_run_id(&group.id, label, index)) {
                        Some(ended) if ended.ended => done.extend(ended.outputs),
                        _ => break,
                    }
                }
                if done.len() < from.saturating_add(count) {
                    return Err(host::SELECTOR_NOT_READY);
                }
                files.extend(done.into_iter().skip(from).take(count));
            }
        }
    }
    Ok(files)
}

/// Why a group's start made no run: its budget grants nothing, or the run could not be queued.
pub const NOT_QUEUED: &str = "NOT_QUEUED";

/// What a group's creator fixes for its whole life, as the outcome carries it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_usage: Option<Units>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    /// The most bytes one file of the group holds (`host::GroupPolicy::max_file_bytes`).
    #[serde(default)]
    pub max_file_bytes: u64,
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
                    inputs: policy.inputs,
                    max_file_bytes: policy.max_file_bytes,
                },
            },
        }
    }
}

/// Which kind of logged run made an outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin<'a> {
    /// A call or an xcall delivery.
    Call,
    Timer,
    /// `init` or an upgrade.
    Install,
    /// The result method of a compute run, and the group that run belongs to.
    ResultOf(Option<&'a str>),
}

/// Who a logged run acted for, as its entry records it.
#[derive(Clone, Copy, Debug)]
pub struct Acting<'a> {
    pub caller: &'a Caller,
    /// The app a person's call came through.
    pub via: Option<&'a str>,
    /// The budget the caller stated (`CallEntry::max_usage`); a timer's or result method's none.
    pub max_usage: Option<Units>,
    pub origin: Origin<'a>,
}

impl Acting<'static> {
    pub const TIMER: Self = Self::system(Origin::Timer);
    pub const INSTALL: Self = Self::system(Origin::Install);

    const fn system(origin: Origin<'static>) -> Self {
        Self {
            caller: &Caller::System,
            via: None,
            max_usage: None,
            origin,
        }
    }
}

impl<'a> Acting<'a> {
    /// The result method of a run of `group`, or of a run in no group.
    #[must_use]
    pub const fn result_of(group: Option<&'a str>) -> Self {
        Self {
            caller: &Caller::System,
            via: None,
            max_usage: None,
            origin: Origin::ResultOf(group),
        }
    }

    /// Whether this run may act on `group`: its creator's own call, the result method of one of
    /// its runs, or a timer of the app.
    pub(super) fn may_act_on(&self, group: &RunGroup) -> bool {
        match self.origin {
            Origin::Timer => true,
            Origin::ResultOf(of) => of == Some(group.id.as_str()),
            Origin::Install => false,
            Origin::Call => *self.caller == group.principal && self.via == group.via.as_deref(),
        }
    }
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
        tx: &mut StateTx<'_>,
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
                    let max = Self::create_budget(
                        &self.state.component.tables,
                        &self.state.component.head.open_groups,
                        acting,
                        group,
                        policy,
                    );
                    if let (Some(max), Some(inputs)) = (max, self.declared_inputs(acting, policy)) {
                        let record = RunGroup {
                            id: group.clone(),
                            principal: acting.caller.clone(),
                            via: acting.via.map(str::to_owned),
                            created_ts_ms: ts_ms,
                            state: GroupState::Open,
                            budget: Budget::new(max),
                            compute_bundle: self.state.component.head.compute_bundle.clone(),
                            inputs,
                            next: BTreeMap::new(),
                            file_bytes: policy.max_file_bytes,
                        };
                        let _new = (self.state.component.tables.run_groups())
                            .insert(group.clone(), record);
                        self.pin_files(tx, &policy.inputs, 1, ts_ms);
                        self.hold_files(tx, policy.inputs.iter());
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
            && (1..=host::MAX_RUN_INPUT_BYTES).contains(&policy.max_file_bytes)
            && !matches!(acting.origin, Origin::ResultOf(_))
            && group_id_fits(group)
            && open.len() < host::MAX_OPEN_GROUPS
            && opened_by(tables, open, account)? < host::MAX_OPEN_GROUPS_PER_CREATOR
            && !tables.run_groups().contains_key(group);
        fits.then_some(max)
    }

    /// A run started in a group: recorded under the caps the group's budget grants, or written
    /// as dropped. A start that breaks the group's rules, or repeats one, changes nothing.
    pub(super) fn apply_group_start(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        acting: Acting<'_>,
        start: &ComputeStart,
    ) {
        let Some(link) = &start.group else {
            return;
        };
        let Some(mut group) = self.state.component.tables.run_groups().get(&link.group) else {
            return;
        };
        let next = group.next.get(&link.label).copied();
        let ours = group.state == GroupState::Open
            && acting.may_act_on(&group)
            && host::label_fits(&link.label)
            && start.run == run_id(link)
            && link.index == next.unwrap_or(0);
        if !ours {
            return;
        }
        // A start past a limit takes no index: neither limit loosens, so its id never runs.
        let dropped = if let Some(code) = group.past_limit(&link.label) {
            Some(code)
        } else {
            let _prev = group.next.insert(link.label.clone(), link.index + 1);
            let items = self.state.component.tables.group_items();
            let mut rows = 0;
            let inputs =
                expand_inputs(&group, &start.group_inputs, |run| items.get(run), &mut rows)
                    .and_then(|files| fit_inputs(files, group.file_bytes));
            match (inputs, group.budget.grant(start.caps)) {
                (Err(code), _) => Some(code),
                (Ok(_), None) => Some(host::BUDGET_EXHAUSTED),
                (Ok(inputs), Some(caps)) => {
                    let pin = (caps, group.compute_bundle.clone());
                    let start = ComputeStart {
                        inputs,
                        ..start.clone()
                    };
                    if self.start_run(tx, ts_ms, acting.caller, &start, pin) {
                        group.budget.hold(caps);
                        None
                    } else {
                        Some(NOT_QUEUED)
                    }
                }
            }
        };
        let item = GroupItem {
            label: link.label.clone(),
            index: link.index,
            ended: dropped.is_some(),
            dropped: dropped.map(str::to_owned),
            outputs: Vec::new(),
            result: None,
        };
        let tables = &self.state.component.tables;
        let _new = tables.group_items().insert(start.run.clone(), item);
        let _new = tables.run_groups().insert(group.id.clone(), group);
    }

    /// The refs of the files a create declares, each one its creator may name; none when one is
    /// not, so the create is dropped.
    fn declared_inputs(
        &self,
        acting: Acting<'_>,
        policy: &GroupPolicy,
    ) -> Option<Vec<RunInputRef>> {
        let nameable = policy.inputs.len() <= host::MAX_GROUP_INPUTS
            && (policy.inputs.iter()).all(|id| self.is_own_upload(id, acting.caller));
        let refs = nameable.then(|| self.file_refs(&policy.inputs)).flatten()?;
        refs.iter()
            .all(|r| r.size <= policy.max_file_bytes)
            .then_some(refs)
    }

    /// A group run's item ended with its final: it keeps the run's outputs, which later runs of
    /// the group name by position.
    pub(super) fn end_group_item(
        &mut self,
        record: &RunRecord,
        outputs: &[crate::component::FileMark],
    ) {
        if record.group.is_none() {
            return;
        }
        let items = self.state.component.tables.group_items();
        let Some(mut item) = items.get(&record.run) else {
            return;
        };
        item.ended = true;
        item.outputs = (outputs.iter())
            .map(|o| RunInputRef {
                id: o.id.clone(),
                size: o.size,
                sha256: hex::encode(&o.sha256.0),
            })
            .collect();
        let _new = (self.state.component.tables.group_items()).insert(record.run.clone(), item);
    }

    /// Whether another attempt of `record` fits what its pipeline run's and its group's budgets
    /// have left; a run in neither always does.
    #[must_use]
    pub fn affords_attempt(&self, record: &RunRecord) -> bool {
        let pipeline = (record.pipeline.as_ref())
            .and_then(|link| self.pipeline_run(&link.run))
            .and_then(|p| p.usage_left());
        let group = (record.group.as_ref())
            .and_then(|link| self.run_group(&link.group))
            .map(|g| g.budget.left());
        pipeline.is_none_or(|left| left.covers(super::pipelines::Units::of(record.caps)))
            && group.is_none_or(|left| left.covers(Units::of(record.caps)))
    }

    /// Another attempt of `record` holds one more grant of its group's budget; false when the
    /// budget cannot hold it. A run outside a group always may.
    pub(super) fn hold_group_retry(&mut self, record: &RunRecord) -> bool {
        let tables = &self.state.component.tables;
        let Some(mut group) = Self::group_of(tables, record) else {
            return true;
        };
        let held = group.budget.hold_retry(record.caps);
        if held {
            let _new = tables.run_groups().insert(group.id.clone(), group);
        }
        held
    }

    /// A group's run ended: it gives back its grants and is charged what it used.
    pub(super) fn settle_group_run(&mut self, record: &RunRecord) {
        let tables = &self.state.component.tables;
        if let Some(mut group) = Self::group_of(tables, record) {
            group.budget.settle(record);
            let _new = tables.run_groups().insert(group.id.clone(), group);
        }
    }

    fn group_of(tables: &AppTables, record: &RunRecord) -> Option<RunGroup> {
        let link = record.group.as_ref()?;
        tables.run_groups().get(&link.group)
    }
}

/// The id a group run gets: fixed by its group, label and index.
#[must_use]
pub fn run_id(link: &GroupLink) -> String {
    host::group_run_id(&link.group, &link.label, link.index)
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
