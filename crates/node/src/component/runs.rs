//! Compute runs in a component app's state: the record of each run, the two entries that move
//! it (`computeAttempt`, `computeFinal`) and how every replica applies them.
//!
//! A run is started by a call's outcome (`Outcome::compute_starts`), so it exists on every
//! replica or on none. Each entry below is checked against the record alone, so all replicas
//! reach the same state: the first final entry of a run wins, a job outcome must carry a report
//! signed by the job key the run's latest attempt recorded, and anything else changes nothing.
//! Records are a table of the app group's (`super::tables::Runs`), never keys the app sees; the head keeps the active
//! ids and the last [`FINISHED_RUNS_KEPT`] finished ones, whose records are then deleted.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use calimero_app_host as host;
use calimero_log::{Bytes, StateTx};
use serde::{Deserialize, Serialize};

use super::blobs::{add_sources, BlobRecord, Blobs};
use super::run_groups::{Acting, GroupInput, GroupLink, GroupState as RunGroupState};
use super::tables::AppTables;
use super::{host_answer, parse_hex32, Applied, FileMark, Outcome};
use crate::app::AppMachine;
use crate::attest::AttestationDoc;
use crate::job_wire::{
    hash_bytes, verify_report, FailReason, OutputRef, Report, ReportStatus, ReportUsage,
    MAX_RUN_LOG_BYTES,
};
use crate::types::Caller;

/// Attempts a run gets: the first and the restarts after a lost job node.
pub const MAX_ATTEMPTS: u32 = 3;
/// Finished runs whose records are kept, oldest expired first.
pub const FINISHED_RUNS_KEPT: usize = 256;
/// How long past its wall cap the leader waits for a run's report before ending it.
pub const DEADLINE_GRACE: Duration = Duration::from_secs(60);

const NOT_ACTIVE: &str = "run is not active";
const ALREADY_FINAL: &str = "already final";
const CANCEL_REQUESTED: &str = "cancel was requested";
const OUT_OF_ORDER: &str = "attempt is not the next one";
const TOO_MANY_ATTEMPTS: &str = "no attempts left";
const BAD_ATTEMPT_KEYS: &str = "job key or assignment digest is not a hash";
const STALE_ATTEMPT: &str = "stale attempt";
const NEEDS_REPORT: &str = "a job outcome needs a signed report";
const HAS_REPORT: &str = "a leader outcome carries no report";
const FOREIGN_REPORT: &str = "report is for another run";
const BAD_SIGNATURE: &str = "report not signed by the assigned job node";
const OUTCOME_MISMATCH: &str = "report does not match the outcome";
const OUTPUTS_MISMATCH: &str = "outputs differ from the report";
const LOG_MISMATCH: &str = "the log differs from the report";
const USAGE_MISMATCH: &str = "usage differs from the report";
const OUTPUT_TAKEN: &str = "output is already a file";
const BAD_OUTPUT_SCOPE: &str = "output goes with another scope than its step's";
pub(super) const OUTPUT_OVER_CAP: &str = "a done final passes its group's caps";
const BAD_OUTPUT_ID: &str = "output id is not a blob id";
const LEADER_OUTPUTS: &str = "a leader outcome has no outputs";
const NOT_CANCELLED: &str = "cancel was not requested";
const ATTEMPTS_LEFT: &str = "the run has attempts left";
const NOT_RUNNING: &str = "the run was never assigned";
const LEADER_USAGE: &str = "a leader outcome is not charged";
const OUTPUTS_TOO_LARGE: &str = "outputs are over the limits of a run";
const RESULT_TOO_LARGE: &str = "the result is over the limit of a run";
const USAGE_OVER_CAPS: &str = "usage is over what the run's caps allow";
const ASSIGNED: &str = "the run was assigned";
const STALE_BASE: &str = "conflict: retry";

/// Where a run is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl RunState {
    /// Whether the run can still change.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

/// What a run may use, copied from the method's ABI when it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCaps {
    pub fuel: u64,
    pub memory_mib: u32,
    pub wall_secs: u32,
}

/// An input file of a run, as its mark recorded it when the run started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInputRef {
    pub id: String,
    pub size: u64,
    /// Hex SHA-256 of the plaintext.
    pub sha256: String,
}

/// A run a call started, as its outcome carries it: the node fills `owner` from the system state
/// when the leader builds the entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputeStart {
    pub run: String,
    pub method: String,
    pub args: Bytes,
    pub inputs: Vec<RunInputRef>,
    pub caps: RunCaps,
    pub result_method: String,
    #[serde(default)]
    pub owner: String,
    /// The run group, label and index it is started under; its id is then the link's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupLink>,
    /// A group run's inputs by position, expanded when the start applies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_inputs: Vec<GroupInput>,
    /// What the node puts into a group run's args when the start applies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub splices: Vec<super::run_groups::GroupSplice>,
}

impl From<host::StartedRun> for ComputeStart {
    fn from(run: host::StartedRun) -> Self {
        Self {
            run: run.run,
            method: run.method,
            args: Bytes(run.args),
            inputs: run
                .inputs
                .into_iter()
                .map(|i| RunInputRef {
                    id: i.id,
                    size: i.size,
                    sha256: hex::encode(i.sha256),
                })
                .collect(),
            caps: RunCaps {
                fuel: run.caps.fuel,
                memory_mib: run.caps.memory_mib,
                wall_secs: run.caps.wall_secs,
            },
            result_method: run.caps.result,
            owner: String::new(),
            group: run.group.map(GroupLink::from),
            group_inputs: run.group_inputs.into_iter().map(GroupInput::from).collect(),
            splices: (run.splices.into_iter())
                .map(super::run_groups::GroupSplice::from)
                .collect(),
        }
    }
}

/// One assignment of a run to a job node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub attempt: u32,
    pub node: u64,
    /// Hex of the job node's signing key, as attested when it was chosen.
    pub job_key: String,
    /// Hex SHA-256 of the exact assignment the leader built; the report binds it.
    pub assignment_digest: String,
    pub ts_ms: u64,
    /// The job node's attestation, as its entry carried it; absent in a record from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_attestation: Option<AttestationDoc>,
}

/// How a run ended and what it left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Final {
    pub attempt: u32,
    pub outcome: FinalOutcome,
    pub outputs: Vec<FileMark>,
    pub usage: ReportUsage,
    pub ts_ms: u64,
    /// The `id_term` and `id_seq` of the entry that ended the run: which entry it was.
    #[serde(default)]
    pub id_term: u64,
    #[serde(default)]
    pub id_seq: u64,
    /// The failure text of the job's signed report, if it carried one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// The entry carried the attempt's signed report, so `usage` is what its job node signed: a
    /// job's outcome always, a leader's `timeout` when the attempt reported it ran to its wall cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reported: bool,
}

impl Final {
    /// Whether this final carried its attempt's signed report, and so states its usage.
    #[must_use]
    pub const fn carries_report(&self) -> bool {
        self.reported || self.outcome.carries_report()
    }
}

/// The record of one run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub run: String,
    pub method: String,
    pub args: Bytes,
    /// Hex SHA-256 of `args`.
    pub args_hash: String,
    pub inputs: Vec<RunInputRef>,
    pub caps: RunCaps,
    pub result_method: String,
    /// The bundle that ran when the run started: the one it executes whatever is installed later.
    pub bundle: String,
    /// The compute component the run executes, fixed at start like `bundle`; none for a run
    /// recorded before compute components existed.
    pub compute_bundle: Option<String>,
    pub caller: Caller,
    pub owner: String,
    pub start_ts_ms: u64,
    pub state: RunState,
    pub cancel_requested: bool,
    pub attempts: Vec<Attempt>,
    #[serde(rename = "final")]
    pub final_: Option<Final>,
    /// The pipeline step this run belongs to, if a pipeline started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<PipelineLink>,
    /// The run group, label and index it was started under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupLink>,
    /// The step cache key of a pipeline step run; a done run writes its entry under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_key: Option<String>,
    /// The pool a pipeline step named; its runs go there instead of by memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// The sealed module log of the final attempt, if it kept one; held while the record is.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "log")]
    pub log: Option<RunInputRef>,
}

/// The step of a pipeline run that a compute run was started for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineLink {
    pub run: String,
    pub step: String,
    /// The run's place among the step's runs, which is its items' place in item order.
    #[serde(default)]
    pub index: u32,
}

impl RunRecord {
    /// The attempt numbered `n`, counted from 1.
    #[must_use]
    pub fn attempt(&self, n: u32) -> Option<&Attempt> {
        self.attempts.get(usize::try_from(n.checked_sub(1)?).ok()?)
    }
}

/// Why a run failed. The first seven are a job's own outcome and need its signed report; the
/// rest are the leader's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailedReason {
    Fuel,
    Memory,
    Trap,
    AppError,
    Integrity,
    /// The job node stopped at the leader's cancel.
    Cancelled,
    /// Every attempt was lost.
    Lost,
    /// Acquiring a place was refused for good before any attempt.
    Refused,
    /// No report by the deadline, or an attempt ran until its wall cap. From
    /// `Feature::SignedTimeouts` the final of the latter carries the job node's signed
    /// `timeout` report and its usage, which is what is charged.
    Timeout,
    /// The outputs would pass the payer's stored-file quota.
    Quota,
    /// The queue granted no place within its wait.
    NotGranted,
    /// The final did not fit the log even without its result method, or a group run's output
    /// passed its group's bytes per file.
    TooLarge,
}

impl From<FailReason> for FailedReason {
    fn from(reason: FailReason) -> Self {
        match reason {
            FailReason::Fuel => Self::Fuel,
            FailReason::Memory => Self::Memory,
            FailReason::Trap => Self::Trap,
            FailReason::AppError => Self::AppError,
            FailReason::Integrity => Self::Integrity,
            FailReason::Cancelled => Self::Cancelled,
            // Never a final's own reason (the leader ends such a run itself), but the same word.
            FailReason::Timeout => Self::Timeout,
        }
    }
}

impl FailedReason {
    /// The reason a job report must carry for this one; none for the leader's.
    const fn job(self) -> Option<FailReason> {
        match self {
            Self::Fuel => Some(FailReason::Fuel),
            Self::Memory => Some(FailReason::Memory),
            Self::Trap => Some(FailReason::Trap),
            Self::AppError => Some(FailReason::AppError),
            Self::Integrity => Some(FailReason::Integrity),
            Self::Cancelled => Some(FailReason::Cancelled),
            Self::Lost
            | Self::Timeout
            | Self::Refused
            | Self::Quota
            | Self::NotGranted
            | Self::TooLarge => None,
        }
    }
}

/// How a final entry ends its run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FinalOutcome {
    Done,
    Failed { reason: FailedReason },
    Cancelled,
}

impl FinalOutcome {
    /// The state the run ends in.
    #[must_use]
    pub const fn state(self) -> RunState {
        match self {
            Self::Done => RunState::Done,
            Self::Failed {
                reason: FailedReason::Cancelled,
            }
            | Self::Cancelled => RunState::Cancelled,
            Self::Failed { .. } => RunState::Failed,
        }
    }

    /// Whether a final of this outcome always carries its job's signed report, and so its
    /// usage. A leader's cancel carries none here: the leader proposes the job node's cancel as
    /// `Failed { Cancelled }`. A leader's `timeout` may carry one; [`Final::carries_report`]
    /// says whether a given final did.
    #[must_use]
    pub const fn carries_report(self) -> bool {
        match self {
            Self::Done => true,
            Self::Failed { reason } => reason.job().is_some(),
            Self::Cancelled => false,
        }
    }

    /// Whether the run was cancelled, by the leader or as the job node's report says.
    const fn is_cancel(self) -> bool {
        matches!(
            self,
            Self::Cancelled
                | Self::Failed {
                    reason: FailedReason::Cancelled
                }
        )
    }

    /// The reason a job report must carry, when the outcome is a job's: a cancel is the job
    /// node's when it brings its report, the leader's when it does not; a `timeout` that brings
    /// one is an attempt whose job node signed that it ran to its wall cap.
    fn job_reason(self, has_report: bool) -> Option<Option<FailReason>> {
        match self {
            Self::Done => Some(None),
            Self::Failed {
                reason: FailedReason::Timeout,
            } => has_report.then_some(Some(FailReason::Timeout)),
            Self::Failed { reason } => reason.job().map(Some),
            Self::Cancelled => has_report.then_some(Some(FailReason::Cancelled)),
        }
    }
}

/// `computeAttempt`: the leader assigned the run to a job node.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptEntry {
    pub run: String,
    pub attempt: u32,
    pub node: u64,
    pub job_key: String,
    pub assignment_digest: String,
    pub ts_ms: u64,
    /// The job node's attestation the leader admitted it on, kept for a pipeline receipt; proposed
    /// only for a pipeline's run and while every replica runs this release, which keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_attestation: Option<AttestationDoc>,
}

/// `computeFinal`: the run ended; `result` is what its result method did.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FinalEntry {
    pub run: String,
    pub attempt: u32,
    pub outcome: FinalOutcome,
    #[serde(default)]
    pub report: Option<Report>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub outputs: Vec<FileMark>,
    /// The attempt's module log, stored as a sealed file; only the report's log, if it fetched it.
    #[serde(default)]
    pub log: Option<FileMark>,
    pub usage: ReportUsage,
    #[serde(default)]
    pub result: Outcome,
    pub base_index: u64,
    pub ts_ms: u64,
    pub id_term: u64,
    pub id_seq: u64,
    /// Where the files the run read came from; its outputs inherit them.
    #[serde(default, skip_serializing_if = "RunOrigins::is_empty")]
    pub origins: RunOrigins,
}

/// The apps the files a run opened were received from (sorted, once each), and whether egress
/// was closed for any of them when the leader ended the run: its result is then withheld.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunOrigins {
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub closed: bool,
}

impl RunOrigins {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Whether the job's `OutputRef` names exactly the file `mark` stores.
fn names(r: &OutputRef, mark: &FileMark) -> bool {
    r.id == mark.id
        && r.size == mark.size
        && r.sha256 == hex::encode(&mark.sha256.0)
        && r.segments == mark.segments
}

/// The app's active runs as the host core asks for them, read from the group's rows when asked.
struct NodeRuns {
    /// A copy of the app's tables: a fault met here is not an entry's.
    tables: AppTables,
    ids: Vec<String>,
    open_groups: Vec<String>,
    /// The run whose result method this is, as its final will leave it.
    ending: Option<RunRecord>,
}

impl host::Runs for NodeRuns {
    fn active(&self) -> Result<Vec<host::ActiveRun>, String> {
        self.ids
            .iter()
            .map(|id| {
                let record = self
                    .tables
                    .runs()
                    .get(id.as_str())
                    .ok_or_else(|| format!("no readable record of run {id}"))?;
                let group = record.group.map(|g| g.group);
                // A group run's arguments are never hashed for the host: no start may match them.
                let args_sha256 = match group {
                    Some(_) => Vec::new(),
                    None => calimero_identity::sha256(&record.args.0).to_vec(),
                };
                Ok(host::ActiveRun {
                    run: record.run,
                    method: record.method,
                    args_sha256,
                    inputs: record.inputs.into_iter().map(|i| i.id).collect(),
                    cancel_requested: record.cancel_requested,
                    group,
                })
            })
            .collect()
    }

    fn open_groups(&self, creator: &host::Caller) -> Result<host::OpenGroups, String> {
        let mut by_creator = 0;
        for id in &self.open_groups {
            let group = (self.tables.run_groups().get(id))
                .ok_or_else(|| format!("no record of group {id}"))?;
            by_creator += usize::from(
                creator.account().is_some() && group.principal.account() == creator.account(),
            );
        }
        Ok(host::OpenGroups {
            all: self.open_groups.len(),
            by_creator,
        })
    }

    fn group(&self, id: &str) -> Result<Option<host::GroupInfo>, String> {
        let Some(mut group) = self.tables.run_groups().get(id) else {
            return Ok(None);
        };
        // The final settles the ending run after its result method, which must not see it held.
        if let Some(ending) = self
            .ending
            .as_ref()
            .filter(|r| r.group.as_ref().is_some_and(|g| g.group == id))
        {
            group.budget.settle(ending);
        }
        Ok(Some(host::GroupInfo {
            principal: group.principal.to_host(),
            via: group.via,
            open: group.state == RunGroupState::Open,
            next: group.next,
            file_bytes: group.file_bytes,
            left: {
                let left = group.budget.left();
                host::Units {
                    fuel: left.fuel,
                    wall_ms: left.wall_ms,
                }
            },
        }))
    }

    fn inputs_ready(
        &self,
        id: &str,
        inputs: &[host::GroupInput],
    ) -> Result<(u32, Option<&'static str>), String> {
        let group =
            (self.tables.run_groups().get(id)).ok_or_else(|| format!("no record of group {id}"))?;
        let specs: Vec<GroupInput> = inputs.iter().cloned().map(GroupInput::from).collect();
        let items = self.tables.group_items();
        let item = |run: &str| items.get(run);
        let mut rows = 0;
        let refused = super::run_groups::expand_inputs(&group, &specs, item, &mut rows).err();
        Ok((rows, refused))
    }

    fn splices_ready(
        &self,
        id: &str,
        args: &[u8],
        splices: &[host::GroupSplice],
        input_count: usize,
        rows: u32,
    ) -> Result<(u32, Option<&'static str>), String> {
        let group =
            (self.tables.run_groups().get(id)).ok_or_else(|| format!("no record of group {id}"))?;
        let splices: Vec<super::run_groups::GroupSplice> =
            splices.iter().cloned().map(Into::into).collect();
        let items = self.tables.group_items();
        let item = |run: &str| items.get(run);
        let mut rows = rows;
        let refused =
            super::run_groups::splices_ready(&group, args, &splices, input_count, item, &mut rows)
                .err();
        Ok((rows, refused))
    }

    fn ending_group(&self) -> Option<String> {
        self.ending
            .as_ref()?
            .group
            .as_ref()
            .map(|g| g.group.clone())
    }
}

impl Outcome {
    /// Names the owner of the app for the runs this outcome starts.
    pub fn name_owner(&mut self, owner: &str) {
        for start in &mut self.compute_starts {
            owner.clone_into(&mut start.owner);
        }
    }
}

impl AppMachine {
    /// The record of `run`, active or among the last finished.
    #[must_use]
    pub fn run_record(&self, run: &str) -> Option<RunRecord> {
        self.state.component.tables.runs().get(run)
    }

    /// The result methods the active runs will call when they end, by ABI name.
    #[must_use]
    pub fn active_result_methods(&self) -> BTreeSet<String> {
        self.active_runs()
            .iter()
            .filter_map(|run| self.run_record(run))
            .map(|record| record.result_method)
            .filter(|method| !method.is_empty())
            .collect()
    }

    /// Up to `limit` records older than `before` `(start_ts_ms, run)`, newest first, and the key to
    /// continue from. Reads every kept record: at most `MAX_ACTIVE_RUNS` + `FINISHED_RUNS_KEPT`.
    #[must_use]
    pub fn runs_page(
        &self,
        limit: usize,
        before: Option<&(u64, String)>,
    ) -> (Vec<RunRecord>, Option<(u64, String)>) {
        let head = &self.state.component.head;
        let mut all: Vec<RunRecord> = head
            .active_runs
            .iter()
            .chain(&head.finished_runs)
            .filter_map(|run| self.run_record(run))
            .filter(|r| before.is_none_or(|(ts, run)| (r.start_ts_ms, &r.run) < (*ts, run)))
            .collect();
        all.sort_by(|a, b| (b.start_ts_ms, &b.run).cmp(&(a.start_ts_ms, &a.run)));
        let more = all.len() > limit;
        all.truncate(limit);
        let next = all
            .last()
            .filter(|_| more)
            .map(|r| (r.start_ts_ms, r.run.clone()));
        (all, next)
    }

    /// The ids of the active runs, in order.
    #[must_use]
    pub fn active_runs(&self) -> Vec<String> {
        self.state
            .component
            .head
            .active_runs
            .iter()
            .cloned()
            .collect()
    }

    /// What a host core running on this state asks about the app's runs; `ending` is the run,
    /// with its final, whose result method this is: left out, so its slot and grant are free.
    #[must_use]
    pub fn runs_provider(&self, ending: Option<&RunRecord>) -> Arc<dyn host::Runs> {
        match self.state.kv.group() {
            Some(_) => Arc::new(NodeRuns {
                tables: self.state.component.tables.clone(),
                ids: self
                    .active_runs()
                    .into_iter()
                    .filter(|id| Some(id.as_str()) != ending.map(|r| r.run.as_str()))
                    .collect(),
                open_groups: self
                    .state
                    .component
                    .head
                    .open_groups
                    .iter()
                    .cloned()
                    .collect(),
                ending: ending.cloned(),
            }),
            None => Arc::new(host::NoRuns),
        }
    }

    /// Records the runs a call started and flags the ones it cancelled. A start past the active
    /// cap, or of an id that has a record, is dropped; a group's start is judged by its group.
    pub(super) fn apply_run_changes(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        acting: Acting<'_>,
        outcome: &Outcome,
    ) {
        for start in &outcome.compute_starts {
            if start.group.is_some() {
                self.apply_group_start(tx, ts_ms, acting, start);
            } else {
                let compute = self.state.component.head.compute_bundle.clone();
                let _started =
                    self.start_run(tx, ts_ms, acting.caller, start, (start.caps, compute));
            }
        }
        for run in &outcome.compute_cancels {
            if !self.state.component.head.active_runs.contains(run) {
                continue;
            }
            if let Some(mut record) = self.state.component.tables.runs().get(run) {
                let ours = (record.group.as_ref()).is_none_or(|link| {
                    (self.state.component.tables.run_groups().get(&link.group))
                        .is_some_and(|g| acting.may_act_on(&g))
                });
                if !ours {
                    continue;
                }
                record.cancel_requested = true;
                let _new = self
                    .state
                    .component
                    .tables
                    .runs()
                    .insert(record.run.clone(), record);
            }
        }
    }

    /// Records `start` as a queued run under `caps` that executes `compute`; false, recording
    /// nothing, when its id is known, the app's active runs are full or an input is not held.
    pub(super) fn start_run(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        caller: &Caller,
        start: &ComputeStart,
        (caps, compute_bundle): (RunCaps, Option<String>),
    ) -> bool {
        let head = &mut self.state.component.head;
        let known = head.active_runs.contains(&start.run)
            || self.state.component.tables.runs().contains_key(&start.run);
        if known || head.active_runs.len() >= host::MAX_ACTIVE_RUNS {
            return false;
        }
        let Some(bundle) = self.state.bundle.clone() else {
            return false;
        };
        if !self.holds_files(&start.inputs, start.group.is_some()) {
            return false;
        }
        let record = RunRecord {
            run: start.run.clone(),
            method: start.method.clone(),
            args: start.args.clone(),
            args_hash: hex::encode(calimero_identity::sha256(&start.args.0)),
            inputs: start.inputs.clone(),
            caps,
            result_method: start.result_method.clone(),
            bundle,
            compute_bundle,
            caller: caller.clone(),
            owner: start.owner.clone(),
            start_ts_ms: ts_ms,
            state: RunState::Queued,
            cancel_requested: false,
            attempts: Vec::new(),
            final_: None,
            pipeline: None,
            group: start.group.clone(),
            cache_key: None,
            pool: None,
            log: None,
        };
        let _new = (self.state.component.tables.runs()).insert(record.run.clone(), record);
        let _new = self
            .state
            .component
            .head
            .active_runs
            .insert(start.run.clone());
        self.pin_inputs(tx, &start.inputs, 1, ts_ms);
        true
    }

    /// `computeAttempt`: the next attempt of an active run that was not cancelled.
    pub(super) fn apply_compute_attempt(&mut self, index: u64, entry: &AttemptEntry) -> Applied {
        let no_op = |reason| host_answer(index, false, reason);
        let Some(mut record) = self.state.component.tables.runs().get(&entry.run) else {
            return no_op(NOT_ACTIVE);
        };
        if !record.state.is_active() {
            return no_op(NOT_ACTIVE);
        }
        if record.cancel_requested {
            return no_op(CANCEL_REQUESTED);
        }
        if entry.attempt > MAX_ATTEMPTS {
            return no_op(TOO_MANY_ATTEMPTS);
        }
        if usize::try_from(entry.attempt).ok() != Some(record.attempts.len() + 1) {
            return no_op(OUT_OF_ORDER);
        }
        if hash_bytes(&entry.job_key).is_err() || hash_bytes(&entry.assignment_digest).is_err() {
            return no_op(BAD_ATTEMPT_KEYS);
        }
        if entry.attempt > 1 {
            if let Err(why) = self.hold_retry(&record) {
                return no_op(why);
            }
            if !self.hold_group_retry(&record) {
                return no_op(host::BUDGET_EXHAUSTED);
            }
        }
        record.state = RunState::Running;
        record.attempts.push(Attempt {
            attempt: entry.attempt,
            node: entry.node,
            job_key: entry.job_key.clone(),
            assignment_digest: entry.assignment_digest.clone(),
            ts_ms: entry.ts_ms,
            job_attestation: entry.job_attestation.clone(),
        });
        let _new = self
            .state
            .component
            .tables
            .runs()
            .insert(record.run.clone(), record);
        host_answer(index, true, "")
    }

    /// `computeFinal`: the first valid final ends the run. A refusal changes nothing and answers
    /// its reason; only a stale `baseIndex` is a conflict, which the leader retries.
    pub(super) fn apply_compute_final(
        &mut self,
        tx: &mut StateTx<'_>,
        index: u64,
        entry: &FinalEntry,
    ) -> Applied {
        let Some(mut record) = self.state.component.tables.runs().get(&entry.run) else {
            return host_answer(index, false, NOT_ACTIVE);
        };
        if let Err(reason) = self.check_final(&record, entry) {
            return host_answer(index, false, reason);
        }
        if entry.base_index != self.state.last_index {
            return Applied::conflict(index, STALE_BASE);
        }
        record.state = entry.outcome.state();
        let log = self.kept_log(entry);
        record.log = log.map(|log| RunInputRef {
            id: log.id.clone(),
            size: log.size,
            sha256: hex::encode(&log.sha256.0),
        });
        // A group's outputs are records of its own, never an app file with the same bytes.
        let outputs: Vec<FileMark> = match &record.group {
            Some(link) => (entry.outputs.iter())
                .map(|o| FileMark {
                    id: super::run_groups::group_file_id(&link.group, &o.id),
                    ..o.clone()
                })
                .collect(),
            None => entry.outputs.clone(),
        };
        record.final_ = Some(Final {
            attempt: entry.attempt,
            outcome: entry.outcome,
            outputs: outputs.clone(),
            usage: entry.usage,
            ts_ms: entry.ts_ms,
            id_term: entry.id_term,
            id_seq: entry.id_seq,
            message: entry
                .report
                .as_ref()
                .map(|r| r.message.clone())
                .unwrap_or_default(),
            reported: entry.report.is_some(),
        });
        let _new = self
            .state
            .component
            .tables
            .runs()
            .insert(record.run.clone(), record.clone());
        self.settle_group_run(&record);
        // A result withheld from the result method (closed origins) is withheld from splices too.
        let done = (entry.report.as_ref())
            .filter(|_| entry.outcome == FinalOutcome::Done && !entry.origins.closed);
        self.end_group_item(&record, &outputs, done.map(|r| &r.result[..]));
        self.finish_run(tx, &entry.run, entry.ts_ms);
        self.pin_inputs(tx, &record.inputs, -1, entry.ts_ms);
        // Registered before the result method's diff, so a `BlobRef` it stores is counted.
        // Only a signed done report carries outputs (`check_final`), so these are a done run's.
        let taint = &entry.origins.sources;
        for (output, keyed) in entry.outputs.iter().zip(&outputs) {
            let blobs = &mut self.state.component.blobs;
            if record.group.is_none() {
                blobs.add_output(tx, output, entry.ts_ms, taint);
            } else if let (Some((_, mut file)), Some(gid)) = (
                BlobRecord::sealed(output, entry.ts_ms),
                parse_hex32(&keyed.id),
            ) {
                file.file.output = true;
                add_sources(&mut file.file, taint);
                blobs.add_group_file(tx, gid, file, entry.ts_ms);
            }
        }
        self.place_group_outputs(tx, &record, &outputs);
        if let (Some(log), Some(held)) = (log, &record.log) {
            let blobs = &mut self.state.component.blobs;
            blobs.add_log(tx, log, entry.ts_ms, taint);
            self.pin_inputs(tx, std::slice::from_ref(held), 1, entry.ts_ms);
        }
        let result = entry.report.as_ref().map_or(&[][..], |r| &r.result[..]);
        let result = if entry.origins.closed { &[] } else { result };
        Self::write_step_proof(&self.state.component.tables, &record, entry);
        let tainted = !taint.is_empty();
        self.settle_step_run(tx, &record, &entry.outputs, (result, tainted), entry.ts_ms);
        self.apply_component_outcome(
            tx,
            index,
            entry.base_index,
            entry.ts_ms,
            &entry.result,
            (
                super::run_groups::Acting::result_of(
                    record.group.as_ref().map(|g| g.group.as_str()),
                ),
                None,
                &[],
                taint,
            ),
        )
    }

    /// What a run's result method sees of the app's blobs: the current records plus the sealed
    /// files the run's final registers, so a `BlobRef` it stores to an output is accepted.
    #[must_use]
    pub fn blob_view_with_outputs(
        &self,
        outputs: &[FileMark],
        taint: &[String],
        ts_ms: u64,
    ) -> Blobs {
        let mut records = (*self.blob_view()).clone();
        for (id, mut record) in outputs.iter().filter_map(|o| BlobRecord::sealed(o, ts_ms)) {
            match records.get_mut(&id) {
                Some(held) => add_sources(&mut held.file, taint),
                None => {
                    record.file.sources = taint.to_vec();
                    let _new = records.insert(id, record);
                }
            }
        }
        Arc::new(records)
    }

    /// Whether every input is a sealed file the app holds and may let a run read, as the app's code
    /// sees it ([`crate::component::blobs::FileSeal::leaves`]); a group run's may be `held`, since
    /// only its group names them, by position.
    fn holds_files(&self, inputs: &[RunInputRef], held: bool) -> bool {
        let blobs = &self.state.component.blobs.records;
        inputs.iter().all(|i| {
            parse_hex32(&i.id)
                .and_then(|id| blobs.get(&id))
                .is_some_and(|r| !r.file.log && (held || r.file.leaves()))
        })
    }

    /// Counts the inputs of a run as references while it is active, so retention keeps them.
    pub(super) fn pin_inputs(
        &mut self,
        tx: &mut StateTx<'_>,
        inputs: &[RunInputRef],
        delta: i64,
        ts_ms: u64,
    ) {
        let mut deltas = BTreeMap::new();
        for id in inputs.iter().filter_map(|i| parse_hex32(&i.id)) {
            *deltas.entry(id).or_insert(0) += delta;
        }
        self.state.component.blobs.count(tx, &deltas, ts_ms);
    }

    /// Takes `run` out of the active set and keeps its record among the last finished ones.
    fn finish_run(&mut self, tx: &mut StateTx<'_>, run: &str, ts_ms: u64) {
        let head = &mut self.state.component.head;
        let _was = head.active_runs.remove(run);
        head.finished_runs.push_back(run.to_owned());
        let mut dropped = Vec::new();
        while head.finished_runs.len() > FINISHED_RUNS_KEPT {
            if let Some(old) = head.finished_runs.pop_front() {
                dropped.push(old);
            }
        }
        for old in dropped {
            if let Some(record) = self.state.component.tables.runs().remove(&old) {
                let logs: Vec<RunInputRef> = record.log.into_iter().collect();
                self.pin_inputs(tx, &logs, -1, ts_ms);
            }
        }
    }

    /// Whether `entry` may end `record`, judged on the record, the entry and the app's blobs alone.
    fn check_final(&self, record: &RunRecord, entry: &FinalEntry) -> Result<(), &'static str> {
        if !record.state.is_active() {
            return Err(ALREADY_FINAL);
        }
        if usize::try_from(entry.attempt).ok() != Some(record.attempts.len()) {
            return Err(STALE_ATTEMPT);
        }
        Self::check_outputs(&entry.outputs)?;
        let sizes: Vec<u64> = entry.outputs.iter().map(|o| o.size).collect();
        let result = entry.report.as_ref().map_or(&[][..], |r| &r.result[..]);
        if entry.outcome == FinalOutcome::Done && !self.group_final_fits(record, &sizes, result) {
            return Err(OUTPUT_OVER_CAP);
        }
        let mut seen = BTreeSet::new();
        for output in &entry.outputs {
            let Some(id) = parse_hex32(&output.id).filter(|_| output.segment_hashes().is_some())
            else {
                return Err(BAD_OUTPUT_ID);
            };
            // A file the app holds is this output (a file is named by its bytes); an output
            // named twice refuses the final.
            if !seen.insert(id) {
                return Err(OUTPUT_TAKEN);
            }
            if output.scope != self.output_scope(record) {
                return Err(BAD_OUTPUT_SCOPE);
            }
        }
        if entry.outcome.is_cancel() && !record.cancel_requested {
            return Err(NOT_CANCELLED);
        }
        match entry.outcome.job_reason(entry.report.is_some()) {
            Some(reason) => self.check_job_final(record, entry, reason),
            None => Self::check_leader_final(record, entry),
        }
    }

    /// The entry's log if it can be a new file of the app, else none: a log never refuses a final.
    /// Every replica judges it on the same state, so all keep it or all drop it.
    fn kept_log<'a>(&self, entry: &'a FinalEntry) -> Option<&'a FileMark> {
        let log = entry.log.as_ref()?;
        let id = parse_hex32(&log.id).filter(|_| log.segment_hashes().is_some())?;
        let fits = log.size <= MAX_RUN_LOG_BYTES as u64;
        let taken = self.state.component.blobs.records.contains_key(&id)
            || entry.outputs.iter().any(|o| o.id == log.id);
        (fits && !taken).then_some(log)
    }

    /// The outputs fit what a run may write: how many, how large each, how large together.
    fn check_outputs(outputs: &[FileMark]) -> Result<(), &'static str> {
        let sizes: Vec<u64> = outputs.iter().map(|o| o.size).collect();
        if Self::outputs_fit(&sizes) {
            Ok(())
        } else {
            Err(OUTPUTS_TOO_LARGE)
        }
    }

    /// Whether a group run's done final fits its group: each output within its bytes per file
    /// and its result, as kept to splice, within `MAX_GROUP_RESULT_BYTES`. A plain run's always do.
    #[must_use]
    pub fn group_final_fits(&self, record: &RunRecord, sizes: &[u64], result: &[u8]) -> bool {
        let Some(link) = &record.group else {
            return true;
        };
        // A group record that is gone allows no output: the run ends failed, never unbounded.
        let cap = self.run_group(&link.group).map_or(0, |g| g.file_bytes);
        sizes.iter().all(|s| *s <= cap)
            && super::run_groups::kept_result(result).len() <= host::MAX_GROUP_RESULT_BYTES
    }

    /// Whether outputs of these `sizes` are within what a run may write.
    #[must_use]
    pub fn outputs_fit(sizes: &[u64]) -> bool {
        let total = sizes.iter().try_fold(0u64, |sum, s| sum.checked_add(*s));
        sizes.len() <= host::MAX_NEW_FILES
            && sizes.iter().all(|s| *s <= host::MAX_FILE_BYTES)
            && total.is_some_and(|t| t <= host::MAX_COMPUTE_FILE_BYTES)
    }

    /// What a run measured cannot pass what its caps allow.
    pub fn check_usage(caps: &RunCaps, usage: &ReportUsage) -> Result<(), &'static str> {
        if Self::capped_usage(caps, usage) != *usage {
            return Err(USAGE_OVER_CAPS);
        }
        Ok(())
    }

    /// `usage`, each measure cut down to the most its caps allow.
    #[must_use]
    pub fn capped_usage(caps: &RunCaps, usage: &ReportUsage) -> ReportUsage {
        // CPU is one thread's clock and a report may come up to the grace after the wall cap.
        let micros =
            (u128::from(caps.wall_secs) + u128::from(DEADLINE_GRACE.as_secs())) * 1_000_000;
        let gib_cap = u128::from(caps.memory_mib) * micros / 1024;
        let cap = |measured: u64, most: u128| {
            u64::try_from(u128::from(measured).min(most)).unwrap_or(measured)
        };
        ReportUsage {
            cpu_micros: cap(usage.cpu_micros, micros),
            gib_micros: cap(usage.gib_micros, gib_cap),
            fuel: usage.fuel.min(caps.fuel),
        }
    }

    /// A job's outcome: the report is the attempt's, signed by its job key, and the entry
    /// restates the report exactly.
    fn check_job_final(
        &self,
        record: &RunRecord,
        entry: &FinalEntry,
        reason: Option<FailReason>,
    ) -> Result<(), &'static str> {
        let (Some(report), Some(signature), Some(attempt)) =
            (&entry.report, &entry.signature, record.attempts.last())
        else {
            return Err(NEEDS_REPORT);
        };
        if report.app != self.app_id || report.run != entry.run || report.attempt != entry.attempt {
            return Err(FOREIGN_REPORT);
        }
        let (Ok(key), Ok(digest)) = (
            hash_bytes(&attempt.job_key),
            hash_bytes(&attempt.assignment_digest),
        ) else {
            return Err(BAD_SIGNATURE);
        };
        if !verify_report(&key, &digest, report, signature) {
            return Err(BAD_SIGNATURE);
        }
        let status = if reason.is_some() {
            ReportStatus::Failed
        } else {
            ReportStatus::Done
        };
        if report.status != status || report.reason != reason {
            return Err(OUTCOME_MISMATCH);
        }
        let same_outputs = report.outputs.len() == entry.outputs.len()
            && report
                .outputs
                .iter()
                .zip(&entry.outputs)
                .all(|(r, o)| names(r, o));
        if !same_outputs {
            return Err(OUTPUTS_MISMATCH);
        }
        // The leader may leave a log it could not fetch out, never put one in.
        if let Some(log) = &entry.log {
            if !report.log.as_ref().is_some_and(|r| names(r, log)) {
                return Err(LOG_MISMATCH);
            }
        }
        if report.usage != entry.usage {
            return Err(USAGE_MISMATCH);
        }
        if report.result.len() > host::MAX_COMPUTE_RESULT_BYTES {
            return Err(RESULT_TOO_LARGE);
        }
        Self::check_usage(&record.caps, &entry.usage)
    }

    /// The leader's outcomes: no report, no outputs, and the state that makes them true.
    fn check_leader_final(record: &RunRecord, entry: &FinalEntry) -> Result<(), &'static str> {
        if entry.report.is_some() || entry.signature.is_some() {
            return Err(HAS_REPORT);
        }
        if !entry.outputs.is_empty() || entry.log.is_some() {
            return Err(LEADER_OUTPUTS);
        }
        match entry.outcome {
            FinalOutcome::Failed {
                reason: FailedReason::Lost,
            } if record.attempts.len() != usize::try_from(MAX_ATTEMPTS).unwrap_or(usize::MAX) => {
                Err(ATTEMPTS_LEFT)
            }
            FinalOutcome::Failed {
                reason: FailedReason::Timeout | FailedReason::TooLarge,
            } if record.state != RunState::Running => Err(NOT_RUNNING),
            FinalOutcome::Failed {
                reason: FailedReason::Refused | FailedReason::NotGranted,
            } if !record.attempts.is_empty() => Err(ASSIGNED),
            _ if entry.usage != ReportUsage::default() => Err(LEADER_USAGE),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod receipt_reasons {
    use calimero_client::receipt::{JOB_FAIL_REASONS, LEADER_FAIL_REASONS};

    use super::super::pipelines::reason_code;
    use super::FailedReason;

    /// A receipt's verifier refuses an outcome it does not list, so a new reason must be listed.
    #[test]
    fn the_clients_outcome_lists_name_every_failure_reason_on_the_right_side() {
        let all = [
            FailedReason::Fuel,
            FailedReason::Memory,
            FailedReason::Trap,
            FailedReason::AppError,
            FailedReason::Integrity,
            FailedReason::Cancelled,
            FailedReason::Lost,
            FailedReason::Refused,
            FailedReason::Timeout,
            FailedReason::Quota,
            FailedReason::NotGranted,
            FailedReason::TooLarge,
        ];
        for reason in all {
            // Exhaustive, so a new variant does not compile until it is added to `all`.
            match reason {
                FailedReason::Fuel
                | FailedReason::Memory
                | FailedReason::Trap
                | FailedReason::AppError
                | FailedReason::Integrity
                | FailedReason::Cancelled
                | FailedReason::Lost
                | FailedReason::Refused
                | FailedReason::Timeout
                | FailedReason::Quota
                | FailedReason::NotGranted
                | FailedReason::TooLarge => {}
            }
            let name = reason_code(reason);
            let job = reason.job().is_some();
            assert_eq!(JOB_FAIL_REASONS.contains(&name.as_str()), job, "{name}");
            assert_eq!(LEADER_FAIL_REASONS.contains(&name.as_str()), !job, "{name}");
        }
        assert_eq!(
            JOB_FAIL_REASONS.len() + LEADER_FAIL_REASONS.len(),
            all.len()
        );
    }
}
