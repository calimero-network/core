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
    /// Labels whose outputs leave the app; every other output is held.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub final_labels: Vec<String>,
    /// Final labels whose later outputs are held.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_labels: Vec<String>,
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

/// The JSON length a byte ref's id takes in spliced args: 64 hex digits and two quotes.
const SPLICED_ID_BYTES: usize = 66;

/// `args` as JSON with every splice's pointer checked against what the group's code knows: each
/// earlier splice's value stands in as null (one value) or `count` nulls (a list), and an `inputs`
/// source must fit the run's `input_count` files. The spliced args are bounded by the stand-ins'
/// length plus each value's most bytes, so no result's content ever decides a refusal.
fn splice_shape(
    args: &[u8],
    splices: &[GroupSplice],
    input_count: usize,
) -> Result<serde_json::Value, &'static str> {
    let mut doc: serde_json::Value = serde_json::from_slice(args).map_err(|_| host::BAD_SPLICE)?;
    let mut most = 0usize;
    for splice in splices {
        let count = match &splice.source {
            SpliceSource::Results { count, .. } => {
                most = most
                    .saturating_add((*count as usize).saturating_mul(host::MAX_GROUP_RESULT_BYTES));
                *count
            }
            SpliceSource::Inputs { from, count } => {
                if (*from as usize).saturating_add(*count as usize) > input_count {
                    return Err(host::BAD_SPLICE);
                }
                most = most.saturating_add((*count as usize).saturating_mul(SPLICED_ID_BYTES));
                *count
            }
        };
        if !splice.list && count != 1 {
            return Err(host::BAD_SPLICE);
        }
        let stand_in = if splice.list {
            serde_json::Value::Array(vec![serde_json::Value::Null; count as usize])
        } else {
            serde_json::Value::Null
        };
        *doc.pointer_mut(&splice.pointer).ok_or(host::BAD_SPLICE)? = stand_in;
    }
    let shape = serde_json::to_vec(&doc)
        .map_err(|_| host::BAD_SPLICE)?
        .len();
    if shape.saturating_add(most) > host::MAX_COMPUTE_ARGS_BYTES {
        return Err(host::RESULTS_TOO_LARGE);
    }
    Ok(doc)
}

/// Whether `splices` can be applied for a run of `group` with `input_count` inputs, judged on
/// shapes and counts alone (the host's check); `rows` counts the start's item rows read.
pub fn splices_ready(
    group: &RunGroup,
    args: &[u8],
    splices: &[GroupSplice],
    input_count: usize,
    item: impl Fn(&str) -> Option<GroupItem>,
    rows: &mut u32,
) -> Result<(), &'static str> {
    if splices.is_empty() {
        return Ok(());
    }
    splice_shape(args, splices, input_count)?;
    for splice in splices {
        if let SpliceSource::Results { label, from, count } = &splice.source {
            let _results = done_results(group, label, *from, *count, &item, rows)?;
        }
    }
    Ok(())
}

/// `args` with `splices` applied, for a run of `group` reading `inputs`; `item` reads an item row
/// by run id and `rows` counts them. A result that is empty or not JSON splices as null, so what
/// a result holds never refuses a start; only the shape `splice_shape` judges does.
pub fn splice_args(
    group: &RunGroup,
    args: &[u8],
    splices: &[GroupSplice],
    inputs: &[RunInputRef],
    item: impl Fn(&str) -> Option<GroupItem>,
    rows: &mut u32,
) -> Result<Vec<u8>, &'static str> {
    if splices.is_empty() {
        return Ok(args.to_vec());
    }
    splice_shape(args, splices, inputs.len())?;
    let mut doc: serde_json::Value = serde_json::from_slice(args).map_err(|_| host::BAD_SPLICE)?;
    for splice in splices {
        let mut values: Vec<serde_json::Value> = match &splice.source {
            SpliceSource::Results { label, from, count } => {
                (done_results(group, label, *from, *count, &item, rows)?.into_iter())
                    .map(|r| serde_json::from_slice(&r.0).unwrap_or(serde_json::Value::Null))
                    .collect()
            }
            SpliceSource::Inputs { from, count } => (inputs.iter())
                .skip(*from as usize)
                .take(*count as usize)
                .map(|i| serde_json::Value::String(i.id.clone()))
                .collect(),
        };
        let value = if splice.list {
            serde_json::Value::Array(values)
        } else {
            values.remove(0)
        };
        *doc.pointer_mut(&splice.pointer).ok_or(host::BAD_SPLICE)? = value;
    }
    serde_json::to_vec(&doc).map_err(|_| host::BAD_SPLICE)
}

/// A group run's result as it is kept to splice: its JSON written again, or null when it is
/// empty or not JSON, so its length is the one bounded and spliced.
#[must_use]
pub fn kept_result(result: &[u8]) -> Vec<u8> {
    serde_json::from_slice::<serde_json::Value>(result)
        .ok()
        .and_then(|v| serde_json::to_vec(&v).ok())
        .unwrap_or_else(|| b"null".to_vec())
}

/// The results of `label`'s done runs, `count` from position `from`, over its ended prefix in
/// index order; `rows` counts each item row read against [`host::MAX_EXPANDED_ITEMS`].
fn done_results(
    group: &RunGroup,
    label: &str,
    from: u32,
    count: u32,
    item: &impl Fn(&str) -> Option<GroupItem>,
    rows: &mut u32,
) -> Result<Vec<Bytes>, &'static str> {
    let (from, count) = (from as usize, count as usize);
    let mut done: Vec<Bytes> = Vec::new();
    for index in 0..u32::MAX {
        if done.len() >= from.saturating_add(count) {
            break;
        }
        *rows = rows.saturating_add(1);
        if *rows as usize > host::MAX_EXPANDED_ITEMS {
            return Err(host::EXPANSION_TOO_LARGE);
        }
        match item(&host::group_run_id(&group.id, label, index)) {
            Some(ended) if ended.ended => done.extend(ended.result),
            _ => break,
        }
    }
    if done.len() < from.saturating_add(count) {
        return Err(host::SELECTOR_NOT_READY);
    }
    Ok(done.into_iter().skip(from).take(count).collect())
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub final_labels: Vec<String>,
}

/// A change a logged run made to the app's groups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GroupChange {
    Create { group: String, policy: GroupPolicy },
    CloseLabel { group: String, label: String },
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
                    final_labels: policy.final_labels,
                },
            },
            host::GroupChange::CloseLabel { group, label } => Self::CloseLabel { group, label },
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
                GroupChange::CloseLabel { group, label } => {
                    self.close_label(acting, group, label);
                }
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
                        let inputs = self.group_copies(tx, group, inputs, ts_ms);
                        let keyed: Vec<String> = inputs.iter().map(|i| i.id.clone()).collect();
                        let record = RunGroup {
                            id: group.clone(),
                            principal: acting.caller.clone(),
                            via: acting.via.map(str::to_owned),
                            created_ts_ms: ts_ms,
                            state: GroupState::Open,
                            budget: Budget::new(max),
                            compute_bundle: self.state.component.head.compute_bundle.clone(),
                            inputs,
                            final_labels: policy.final_labels.clone(),
                            closed_labels: Vec::new(),
                            next: BTreeMap::new(),
                            file_bytes: policy.max_file_bytes,
                        };
                        let _new = (self.state.component.tables.run_groups())
                            .insert(group.clone(), record);
                        self.pin_files(tx, &keyed, 1, ts_ms);
                        for id in keyed.iter().filter_map(|i| super::parse_hex32(i)) {
                            self.state.component.blobs.hold_for_group(tx, &id);
                        }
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
            && policy.final_labels.len() <= host::MAX_FINAL_LABELS
            && policy.final_labels.iter().all(|l| host::label_fits(l))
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
            let read = |run: &str| items.get(run);
            let spec = expand_inputs(&group, &start.group_inputs, read, &mut rows)
                .and_then(|files| fit_inputs(files, group.file_bytes))
                .and_then(|inputs| {
                    let args = &start.args.0;
                    let args = splice_args(&group, args, &start.splices, &inputs, read, &mut rows)?;
                    Ok((inputs, args))
                });
            match (spec, group.budget.grant(start.caps)) {
                (Err(code), _) => Some(code),
                (Ok(_), None) => Some(host::BUDGET_EXHAUSTED),
                (Ok((inputs, args)), Some(caps)) => {
                    let pin = (caps, group.compute_bundle.clone());
                    let start = ComputeStart {
                        inputs,
                        args: Bytes(args),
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

    /// The group's own copies of the files it declares, under its keys: the creator's files stay
    /// the app's, never held or marked for the group.
    fn group_copies(
        &mut self,
        tx: &mut StateTx<'_>,
        group: &str,
        inputs: Vec<RunInputRef>,
        ts_ms: u64,
    ) -> Vec<RunInputRef> {
        let mut copies = Vec::with_capacity(inputs.len());
        for input in inputs {
            let gid = group_file_id(group, &input.id);
            let file = (super::parse_hex32(&input.id))
                .and_then(|raw| self.state.component.blobs.records.get(&raw).cloned());
            if let (Some(file), Some(key)) = (file, super::parse_hex32(&gid)) {
                self.state
                    .component
                    .blobs
                    .add_group_file(tx, key, file, ts_ms);
            }
            copies.push(RunInputRef { id: gid, ..input });
        }
        copies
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

    /// Places a group run's outputs: a final, open label's leave the app; every other is held.
    pub(super) fn place_group_outputs(
        &mut self,
        tx: &mut StateTx<'_>,
        record: &RunRecord,
        outputs: &[crate::component::FileMark],
    ) {
        let Some(link) = &record.group else {
            return;
        };
        // No group record holds every output: a missing record never lets one leave.
        let leaves = (self.state.component.tables.run_groups().get(&link.group)).is_some_and(|g| {
            g.final_labels.contains(&link.label) && !g.closed_labels.contains(&link.label)
        });
        for o in outputs {
            if let Some(id) = super::parse_hex32(&o.id) {
                self.state.component.blobs.hold_for_group(tx, &id);
            }
            if leaves {
                let _held = self.count_final(tx, &o.id, 1);
            }
        }
    }

    /// Closes a final label of `group` to its later outputs, for whoever may start runs in it; any
    /// other label, or any other caller, changes nothing.
    fn close_label(&self, acting: Acting<'_>, group: &str, label: &str) {
        let mut groups = self.state.component.tables.run_groups();
        let Some(mut record) = groups.get(group) else {
            return;
        };
        let closes = record.state == GroupState::Open
            && acting.may_act_on(&record)
            && record.final_labels.iter().any(|l| l == label)
            && !record.closed_labels.iter().any(|l| l == label);
        if closes {
            record.closed_labels.push(label.to_owned());
            let _new = groups.insert(group.to_owned(), record);
        }
    }

    /// A group run's item ended with its final: it keeps the run's outputs and a done run's
    /// result, which later runs of the group name by position and splice.
    pub(super) fn end_group_item(
        &mut self,
        record: &RunRecord,
        outputs: &[crate::component::FileMark],
        result: Option<&[u8]>,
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
        item.result = result.map(|r| Bytes(kept_result(r)));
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

/// The key of group `group`'s own record of the file `id`: a hash no app file's key can be, so
/// a group's files never share a record with the app's, whatever bytes they hold.
#[must_use]
pub fn group_file_id(group: &str, id: &str) -> String {
    hex::encode(calimero_identity::sha256(
        format!("calimero.group-file\0{group}\0{id}").as_bytes(),
    ))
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
