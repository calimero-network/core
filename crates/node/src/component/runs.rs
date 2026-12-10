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
use calimero_collections::encoding::key::KeyPart;
use calimero_log::{Bytes, StateTx};
use serde::{Deserialize, Serialize};

use super::blobs::{add_sources, BlobRecord, Blobs};
use super::job_receipts::{receipt_source, JobReceiptSource, Unready};
use super::jobs::kept_by;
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
const OWNER_CHANGED: &str = "the app changed hands since the job was submitted";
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
    /// The app's owner its assignment named, read by the leader when it assigned the attempt.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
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
    /// The job this run is a tick of: the node started it, and no app code reaches it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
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

    /// The owner attempt `n`'s assignment names: the one recorded with it (the run's, for an
    /// entry from before), else `current`.
    #[must_use]
    pub fn owner_of(&self, n: u32, current: &str) -> String {
        match self.attempt(n) {
            Some(a) if a.owner.is_empty() => self.owner.clone(),
            Some(a) => a.owner.clone(),
            None => current.to_owned(),
        }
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
    /// No report by the deadline, or an attempt ran until its wall cap. The final of the latter
    /// carries the job node's signed
    /// `timeout` report and its usage, which is what is charged.
    Timeout,
    /// The outputs would pass the payer's stored-file quota.
    Quota,
    /// The queue granted no place within its wait.
    NotGranted,
    /// The final did not fit the log even without its result method.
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
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub owner: String,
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
    /// A job tick's packages new to the job, as the leader resolved them for its starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<super::jobs::JobPin>,
    /// The bytes of `outputs` the leader charged when it staged them.
    #[serde(default, skip_serializing_if = "super::is_zero")]
    pub charged: u64,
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
    open_jobs: Vec<String>,
    /// Signs a job's receipt; only a view's provider has one.
    signer: Option<ReceiptSigner>,
}

/// Builds and signs the receipt of a job source as JSON, or names the refusal.
pub type ReceiptSigner =
    Arc<dyn Fn(&JobReceiptSource, bool) -> Result<String, String> + Send + Sync>;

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
                Ok(host::ActiveRun {
                    run: record.run,
                    method: record.method,
                    args_sha256: calimero_identity::sha256(&record.args.0).to_vec(),
                    inputs: record.inputs.into_iter().map(|i| i.id).collect(),
                    cancel_requested: record.cancel_requested,
                })
            })
            .collect()
    }

    fn open_jobs(&self, caller: &host::Caller) -> Result<host::OpenJobs, String> {
        let mut by_account = 0;
        for id in &self.open_jobs {
            let job =
                (self.tables.jobs().get(id)).ok_or_else(|| format!("no record of job {id}"))?;
            by_account += usize::from(
                caller.account().is_some() && job.principal.account() == caller.account(),
            );
        }
        Ok(host::OpenJobs {
            all: self.open_jobs.len(),
            by_account,
            kept: caller.account().map_or(0, |a| kept_by(&self.tables, a)),
        })
    }

    fn job(&self, id: &str) -> Result<Option<host::JobStatus>, String> {
        let job = self.tables.jobs().get(id);
        self.tables.take_fault().map_or(Ok(()), Err)?;
        Ok(job.map(|job| host::JobStatus {
            state: job.state.into(),
            used: host::Units {
                fuel: job.budget.used.fuel,
                wall_ms: job.budget.used.wall_ms,
            },
            delivered: job.delivered,
            submitter: job.principal.account().map(str::to_owned),
            reason: job.reason,
        }))
    }

    fn job_receipt(&self, id: &str, evidence: bool) -> Result<Result<String, String>, String> {
        let source = match receipt_source(&self.tables, id, evidence) {
            Ok(source) => source,
            Err(Unready::Unreadable(e)) => return Err(e),
            Err(why) => return Ok(Err(why.code().to_owned())),
        };
        let Some(sign) = &self.signer else {
            return Ok(Err(host::RECEIPT_VIEW_ONLY.to_owned()));
        };
        sign(&source, evidence).map(Ok)
    }
}

impl Outcome {
    /// Names the owner of the app for the runs this outcome starts, and its release for the jobs
    /// it submits, with the owner they were submitted under.
    pub fn name_app(&mut self, owner: &str, release: &str) {
        for start in &mut self.compute_starts {
            owner.clone_into(&mut start.owner);
        }
        for change in &mut self.job_changes {
            if let super::jobs::JobChange::Submit {
                release: named,
                owner: named_owner,
                ..
            } = change
            {
                release.clone_into(named);
                owner.clone_into(named_owner);
            }
        }
    }

    /// Charges each submit for the job's copies of the files in `records`, with the entry.
    pub fn charge_job_copies(&mut self, records: &super::blobs::Blobs) {
        for change in &mut self.job_changes {
            if let super::jobs::JobChange::Submit {
                submission,
                charged,
                ..
            } = change
            {
                *charged = super::jobs::copy_bytes(records, submission);
            }
        }
    }
}

impl AppMachine {
    /// The record of `run`: the app's, active or among the last finished, or a job's.
    #[must_use]
    pub fn run_record(&self, run: &str) -> Option<RunRecord> {
        let tables = &self.state.component.tables;
        tables
            .runs()
            .get(run)
            .or_else(|| tables.job_runs().get(run))
    }

    /// Keeps `record` in its table: a job's run in `jobRuns`, any other in `runs`.
    fn put_run(&self, record: RunRecord) {
        let tables = &self.state.component.tables;
        let _new = match record.job {
            Some(_) => tables.job_runs().insert(record.run.clone(), record),
            None => tables.runs().insert(record.run.clone(), record),
        };
    }

    /// Whether a run named `run` exists or existed, the app's or a job's.
    #[must_use]
    pub fn run_known(&self, run: &str) -> bool {
        let tables = &self.state.component.tables;
        self.state.component.head.active_runs.contains(run)
            || tables.runs().contains_key(run)
            || tables.job_runs().contains_key(run)
    }

    /// The ids of the job runs not ended, in order.
    #[must_use]
    pub fn active_job_runs(&self) -> Vec<String> {
        let rows = self.state.component.tables.job_runs();
        let active = rows.find("active", &[KeyPart::Bool(true)], None, None);
        active.into_iter().map(|(run, _)| run).collect()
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
    /// continue from; a job's runs are seen only through its status. Reads every kept record: at most `MAX_ACTIVE_RUNS` + `FINISHED_RUNS_KEPT`.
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

    /// The ids of the app's active runs, its calls' and pipelines', in order: never a job's.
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

    /// What a host core running on this state asks about the app's runs; `ending` is a run
    /// whose result method this is: it is left out, so its slot is free for what the method starts.
    #[must_use]
    pub fn runs_provider(&self, ending: Option<&str>) -> Arc<dyn host::Runs> {
        self.runs_provider_signing(ending, None)
    }

    /// As `runs_provider`, with a signer for job receipts, for a view.
    #[must_use]
    pub fn runs_provider_signing(
        &self,
        ending: Option<&str>,
        signer: Option<ReceiptSigner>,
    ) -> Arc<dyn host::Runs> {
        match self.state.kv.group() {
            Some(_) => Arc::new(NodeRuns {
                signer,
                tables: self.state.component.tables.clone(),
                ids: self
                    .active_runs()
                    .into_iter()
                    .filter(|id| Some(id.as_str()) != ending)
                    .collect(),
                open_jobs: self
                    .state
                    .component
                    .head
                    .open_jobs
                    .iter()
                    .cloned()
                    .collect(),
            }),
            None => Arc::new(host::NoRuns),
        }
    }

    /// Records the runs a call started and flags the ones it cancelled. A start past the active
    /// cap, or of an id that has a record, is dropped.
    pub(super) fn apply_run_changes(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        caller: &Caller,
        outcome: &Outcome,
    ) {
        for start in &outcome.compute_starts {
            let compute = self.state.component.head.compute_bundle.clone();
            let _started = self.start_run(tx, ts_ms, caller, start, (None, compute));
        }
        for run in &outcome.compute_cancels {
            let head = &self.state.component.head;
            if !head.active_runs.contains(run) {
                continue;
            }
            if let Some(mut record) = self.state.component.tables.runs().get(run) {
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

    /// Records `start` as a queued run of `job`, or of the app's code when none, that executes
    /// `compute_bundle`; false, recording nothing, when its id is known, the app's active runs are
    /// full (a job's runs are not among them) or it takes a job's run id, or an input is not one
    /// the run may read.
    pub(super) fn start_run(
        &mut self,
        tx: &mut StateTx<'_>,
        ts_ms: u64,
        caller: &Caller,
        start: &ComputeStart,
        (job, compute_bundle): (Option<&str>, Option<String>),
    ) -> bool {
        let full = self.state.component.head.active_runs.len() >= host::MAX_ACTIVE_RUNS;
        let jobs_id = start.run.contains(super::job_ticks::JOB_RUN_MARK);
        if self.run_known(&start.run) || (job.is_none() && (full || jobs_id)) {
            return false;
        }
        let Some(bundle) = self.state.bundle.clone() else {
            return false;
        };
        let readable = match job {
            Some(job) => self.holds_job_files(job, &start.inputs),
            None => self.holds_files(&start.inputs),
        };
        if !readable {
            return false;
        }
        let record = RunRecord {
            run: start.run.clone(),
            method: start.method.clone(),
            args: start.args.clone(),
            args_hash: hex::encode(calimero_identity::sha256(&start.args.0)),
            inputs: start.inputs.clone(),
            caps: start.caps,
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
            job: job.map(str::to_owned),
            cache_key: None,
            pool: None,
            log: None,
        };
        self.put_run(record);
        if job.is_none() {
            let _new = self
                .state
                .component
                .head
                .active_runs
                .insert(start.run.clone());
        }
        self.pin_inputs(tx, &start.inputs, 1, ts_ms);
        true
    }

    /// `computeAttempt`: the next attempt of an active run that was not cancelled.
    pub(super) fn apply_compute_attempt(&mut self, index: u64, entry: &AttemptEntry) -> Applied {
        let no_op = |reason| host_answer(index, false, reason);
        let Some(mut record) = self.run_record(&entry.run) else {
            return no_op(NOT_ACTIVE);
        };
        if !record.state.is_active() {
            return no_op(NOT_ACTIVE);
        }
        if record.cancel_requested {
            return no_op(CANCEL_REQUESTED);
        }
        if (record.job.as_deref()).is_some_and(|job| !self.job_keeps_owner(job, &entry.owner)) {
            return no_op(OWNER_CHANGED);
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
            if !self.hold_job_retry(&record) {
                return no_op(super::pipelines::BUDGET_EXHAUSTED);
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
            owner: entry.owner.clone(),
        });
        self.put_run(record);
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
        let Some(mut record) = self.run_record(&entry.run) else {
            return host_answer(index, false, NOT_ACTIVE);
        };
        if let Err(reason) = self.check_final(&record, entry) {
            return host_answer(index, false, reason);
        }
        if entry.base_index != self.state.last_index {
            return Applied::conflict(index, STALE_BASE);
        }
        record.state = entry.outcome.state();
        // A job run's log is the runner's or a step's writing, which app code never reads.
        let log = self.kept_log(entry).filter(|_| record.job.is_none());
        record.log = log.map(|log| RunInputRef {
            id: log.id.clone(),
            size: log.size,
            sha256: hex::encode(&log.sha256.0),
        });
        record.final_ = Some(Final {
            attempt: entry.attempt,
            outcome: entry.outcome,
            outputs: entry.outputs.clone(),
            usage: entry.usage,
            ts_ms: entry.ts_ms,
            id_term: entry.id_term,
            id_seq: entry.id_seq,
            // A job run's message is the runner's or a step's writing, which no one reads.
            message: (entry.report.as_ref())
                .filter(|_| record.job.is_none())
                .map(|r| r.message.clone())
                .unwrap_or_default(),
            reported: entry.report.is_some(),
        });
        self.put_run(record.clone());
        // A job's run ends with its job's rows, never among the app's finished runs.
        if record.job.is_none() {
            self.finish_run(tx, &entry.run, entry.ts_ms);
        }
        self.pin_inputs(tx, &record.inputs, -1, entry.ts_ms);
        // Registered before the result method's diff, so a `BlobRef` it stores is counted.
        // Only a signed done report carries outputs (`check_final`), so these are a done run's.
        let taint = &entry.origins.sources;
        if record.job.is_none() {
            let mut kept = 0;
            for output in &entry.outputs {
                let blobs = &mut self.state.component.blobs;
                if blobs.add_output(tx, output, entry.ts_ms, taint) {
                    kept += output.size;
                }
            }
            // Another final may have made the same bytes since this one's leader charged them.
            let unkept = entry.charged.saturating_sub(kept);
            if unkept > 0 {
                let drop = format!("run-drop:{}", entry.run);
                (self.state.component).queue_collect(drop, Some(unkept));
            }
        }
        if let (Some(log), Some(held)) = (log, &record.log) {
            let blobs = &mut self.state.component.blobs;
            blobs.add_log(tx, log, entry.ts_ms, taint);
            self.pin_inputs(tx, std::slice::from_ref(held), 1, entry.ts_ms);
        }
        let result = entry.report.as_ref().map_or(&[][..], |r| &r.result[..]);
        let result = if entry.origins.closed { &[] } else { result };
        self.write_step_proof(&record, entry);
        let tainted = !taint.is_empty();
        self.settle_step_run(tx, &record, &entry.outputs, (result, tainted), entry.ts_ms);
        self.end_job_run(tx, &record, entry);
        self.apply_component_outcome(
            tx,
            index,
            entry.base_index,
            entry.ts_ms,
            &entry.result,
            (super::jobs::Acting::RESULT_METHOD, None, &[], taint),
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
    /// sees it ([`crate::component::blobs::FileSeal::leaves`]).
    fn holds_files(&self, inputs: &[RunInputRef]) -> bool {
        let blobs = &self.state.component.blobs.records;
        inputs.iter().all(|i| {
            parse_hex32(&i.id)
                .and_then(|id| blobs.get(&id))
                .is_some_and(|r| !r.file.log && r.file.leaves())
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
