//! The leader of a component app drives its compute runs: it asks the system group for a place,
//! picks a job node, commits the attempt and sends it, polls the job node, restarts a lost attempt
//! elsewhere, and ends the run with the job's signed report (or its own outcome) and the result
//! method's effects in one entry. All of it is judged from the replicated record and the system
//! state, so a new leader picks every run up where the last one left it; what it keeps in memory
//! is only when each job node last answered, what it staged of a final, and what it owes the
//! meter for the attempts it left behind ([`ledger`]).

mod finish;
mod job_io;
mod ledger;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use calimero_app_host::{self as host, Invocation, InvocationKind, TrapKind};
use calimero_log::{Group, GroupId, NodeId, Proposal, Stage, Staged};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{debug, warn};

use super::files::{holds_file, Blob, Stored, PUSH_WAIT};
use super::{entry_bytes, LoggedRun, Node, Ran, RunExtras};
use crate::app::{AppMachine, Status};
use crate::component::blobs::{files_overflow, taint_of, Blobs};
use crate::component::job_receipts::{Unready, JOB_NOT_ENDED, NO_RECEIPT, RECEIPT_TOO_LARGE};
use crate::component::job_ticks::{is_tick, named_packages};
use crate::component::jobs::{leader_pins, JobPin};
use crate::component::xcall::TOO_MANY_ORIGINS;
use crate::component::{
    Applied, Attempt, AttemptEntry, ComponentCmd, FailedReason, FileMark, FinalEntry, FinalOutcome,
    Outcome, RunCaps, RunOrigins, RunRecord, RunState, DEADLINE_GRACE, MAX_ATTEMPTS,
};
use crate::error::ApiError;
use crate::job_wire::{assignment_digest, FailReason, Report, ReportStatus, ReportUsage};
use crate::node::{ViewAnswer, ViewRequest};
use crate::report::{cursor_of, key_of, MAX_REPORT_PAGE};
use crate::system::{RunSlot, SystemCmd};
use crate::types::AppRecord;
use crate::usage::Kind as RunKind;

/// How often the leader polls a job node for a run's status.
pub const JOB_POLL: Duration = Duration::from_secs(2);
/// How long a job node may go without answering a poll before its attempt is lost.
pub const JOB_LOST_AFTER: Duration = Duration::from_secs(20);
/// How long a cancel keeps trying to stop the job before the run ends cancelled anyway: well past `CANCEL_WAIT`.
pub const CANCEL_DEADLINE: Duration = Duration::from_secs(20);
/// How many times a final that conflicted is rebuilt and proposed again within one round.
const FINAL_CONFLICT_TRIES: usize = 5;
/// How long a granted run may wait for a job node that can take it before it ends refused.
const QUEUED_RUN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long a run may wait for a pool with no job node before the leader warns about it.
const NO_CAPACITY_WARN_AFTER: Duration = Duration::from_secs(60);
/// How many times its healthy limit the lost and cancel clocks may run in wall time.
const WALL_FALLBACK_FACTOR: u32 = 10;
/// The reserved view that answers a run's record: the node's own, never an app's method.
pub const RUN_VIEW: &str = "__run";
/// The refusal that answers a job with no receipt to give.
pub(crate) fn unready_error(why: Unready) -> ApiError {
    match why {
        Unready::NoSuchJob => ApiError::new(404, host::NO_SUCH_JOB, "no such job"),
        Unready::NotEnded => ApiError::new(
            409,
            JOB_NOT_ENDED,
            "the job or one of its runs is still going; only an ended job has a receipt",
        ),
        Unready::NoRecord => {
            ApiError::new(409, NO_RECEIPT, "the job began before its receipt was kept")
        }
        Unready::TooLarge => ApiError::new(
            413,
            RECEIPT_TOO_LARGE,
            "the job has more runs, or its receipt more bytes, than one receipt can carry",
        ),
        Unready::Unreadable(e) => ApiError::internal(&e),
    }
}

/// The reserved view that answers an ended job's receipt source.
pub const JOB_RECEIPT_VIEW: &str = "__job_receipt";

/// The waits that end a run the leader cannot get an answer for; tests shorten them.
#[derive(Clone, Copy, Debug)]
pub struct ComputeLimits {
    /// How often the leader polls a job node for a run's status, and the compute driver wakes.
    pub poll: Duration,
    pub lost_after: Duration,
    pub deadline_grace: Duration,
    pub queued_timeout: Duration,
    pub cancel_deadline: Duration,
    pub outage_credit: Duration,
}

impl Default for ComputeLimits {
    fn default() -> Self {
        Self {
            poll: JOB_POLL,
            lost_after: JOB_LOST_AFTER,
            deadline_grace: DEADLINE_GRACE,
            queued_timeout: QUEUED_RUN_TIMEOUT,
            cancel_deadline: CANCEL_DEADLINE,
            outage_credit: QUEUED_RUN_TIMEOUT,
        }
    }
}

/// What the leader remembers of one run it drives, in memory only.
#[derive(Clone)]
pub(super) struct Watch {
    /// The leadership it was made in: a new term starts it over.
    term: u64,
    attempt: u32,
    /// The healthy time and the wall time at which the job node last answered; a new leader
    /// starts both at takeover.
    seen: Duration,
    seen_at: Instant,
    /// Time in rounds whose system read succeeded: an outage counts toward no clock.
    healthy: Duration,
    /// When this watch began, and the last round's time and whether its system read succeeded.
    born: Instant,
    ticked: Option<(Instant, bool)>,
    polled: Option<Instant>,
    /// A valid report of an attempt (its number first), kept until the run ends.
    held: Option<(u32, Report, String)>,
    /// The attempt whose job node reported it ran until its wall cap: the run ends `timeout`
    /// whatever comes of it after (a lost answer, a job node gone quiet), never another attempt.
    wall_capped: Option<u32>,
    /// A final is built or its outputs are staged and only the leader's own writes are pending.
    leader_wait: bool,
    /// This round found the leader behind the app's organization ([`Landed::Behind`]).
    behind: bool,
    /// The healthy and wall time at which this leader first saw the cancel.
    cancel_seen: Option<(Duration, Instant)>,
    /// The job node holds this attempt's assignment, as far as this leader knows.
    sent: bool,
    progress: Option<(u8, String)>,
    /// The outputs of the attempt's report, stored on the replicas and charged, not yet committed.
    staged: Option<Vec<FileMark>>,
    charged: u64, // what the staged outputs were charged, the final carries it
    /// How many segments of an output being fetched are stored already, by output index.
    fetched: HashMap<usize, usize>,
    /// The run ended: nothing is kept of it.
    finished: bool,
    /// A final the state refused for good, with the cancel flag it was built under: not
    /// proposed again until the record changes.
    refused: Option<(u32, FinalOutcome, bool)>,
    /// The healthy time and the app time since which a granted run found no job node to take it.
    unplaced_since: Option<(Duration, u64)>,
    /// The same for a run the queue has not granted a place.
    waiting_since: Option<(Duration, u64)>,
    /// The healthy time since which the run has waited for a pool with no job node, and whether
    /// the leader warned about it.
    no_capacity_since: Option<Duration>,
    warned_no_capacity: bool,
}

impl Watch {
    fn new(term: u64, attempt: u32) -> Self {
        Self {
            term,
            attempt,
            seen: Duration::ZERO,
            seen_at: Instant::now(),
            healthy: Duration::ZERO,
            born: Instant::now(),
            ticked: None,
            polled: None,
            held: None,
            wall_capped: None,
            leader_wait: false,
            behind: false,
            cancel_seen: None,
            sent: false,
            progress: None,
            staged: None,
            charged: 0,
            fetched: HashMap::new(),
            finished: false,
            refused: None,
            unplaced_since: None,
            waiting_since: None,
            no_capacity_since: None,
            warned_no_capacity: false,
        }
    }

    /// Whether this very final was already refused for good under this record.
    fn already_refused(&self, plan: &FinalPlan, cancel_requested: bool) -> bool {
        self.refused == Some((plan.attempt, plan.outcome, cancel_requested))
    }

    /// Counts the time since the last round as healthy when this round's system read and the
    /// last one's both succeeded.
    fn tick(&mut self, now: Instant, fresh: bool) {
        if let (Some((prev, true)), true) = (self.ticked, fresh) {
            self.healthy += now.saturating_duration_since(prev);
        }
        self.ticked = Some((now, fresh));
        self.behind = false;
    }

    /// The time this watch has run without a healthy round, up to `cap`.
    fn outage(&self, now: Instant, cap: Duration) -> Duration {
        now.saturating_duration_since(self.born)
            .saturating_sub(self.healthy)
            .min(cap)
    }

    /// The job node answered now.
    fn saw(&mut self) {
        self.seen = self.healthy;
        self.seen_at = Instant::now();
    }

    /// Time spent in our own fetch is not the job node's silence.
    fn credit(&mut self, spent: Duration) {
        self.seen += spent;
        self.seen_at += spent;
    }

    /// Whether the job node has been silent for `limit` of healthy time, or for far longer in
    /// wall time.
    fn silent_for(&self, limit: Duration, now: Instant) -> bool {
        self.healthy.saturating_sub(self.seen) >= limit
            || now.saturating_duration_since(self.seen_at) >= limit * WALL_FALLBACK_FACTOR
    }

    /// Whether the cancel is `limit` old in healthy time, or far older in wall time.
    fn cancel_overdue(&mut self, limit: Duration, now: Instant) -> bool {
        let (since, at) = *self.cancel_seen.get_or_insert((self.healthy, now));
        self.healthy.saturating_sub(since) >= limit
            || now.saturating_duration_since(at) >= limit * WALL_FALLBACK_FACTOR
    }

    /// Whether the run has been without a job node for `limit` of healthy time, or for `ceiling`
    /// more than that of app time whatever the leader saw.
    fn unplaced_too_long(&mut self, limit: Duration, ceiling: Duration, now_ms: u64) -> bool {
        Self::over(
            &mut self.unplaced_since,
            self.healthy,
            limit,
            ceiling,
            now_ms,
        )
    }

    /// Whether the queue has granted the run no place for `limit` of healthy time, or for
    /// `ceiling` more than that of app time.
    fn waiting_too_long(&mut self, limit: Duration, ceiling: Duration, now_ms: u64) -> bool {
        Self::over(
            &mut self.waiting_since,
            self.healthy,
            limit,
            ceiling,
            now_ms,
        )
    }

    /// Whether to warn now: the run has waited for a pool with no job node (`stuck`) for `limit`
    /// of healthy time. True once per watch.
    fn no_capacity_too_long(&mut self, stuck: bool, limit: Duration) -> bool {
        if !stuck {
            self.no_capacity_since = None;
            return false;
        }
        let since = *self.no_capacity_since.get_or_insert(self.healthy);
        let due = !self.warned_no_capacity && self.healthy.saturating_sub(since) >= limit;
        self.warned_no_capacity |= due;
        due
    }

    fn over(
        since: &mut Option<(Duration, u64)>,
        healthy_now: Duration,
        limit: Duration,
        ceiling: Duration,
        now_ms: u64,
    ) -> bool {
        let (healthy, ms) = *since.get_or_insert((healthy_now, now_ms));
        let app = Duration::from_millis(now_ms.saturating_sub(ms));
        healthy_now.saturating_sub(healthy) >= limit || app >= limit + ceiling
    }

    /// The report held for `attempt`, if it is that attempt's.
    fn held_for(&self, attempt: u32) -> Option<(Report, String)> {
        self.held
            .as_ref()
            .filter(|(a, ..)| *a == attempt)
            .map(|(_, r, s)| (r.clone(), s.clone()))
    }

    /// Whether the run ended, or only the leader's own writes keep a final from committing.
    fn rescued(&self) -> bool {
        self.finished || self.leader_wait
    }
}

/// The runs this node drives as a leader, and the groups it is driving now.
#[derive(Default)]
pub(in crate::node) struct ComputeState {
    /// The groups whose round of strays and new steps is under way.
    driving: Mutex<HashSet<GroupId>>,
    /// The runs, by app and run id, whose step is under way: one at a time each.
    stepping: Mutex<HashSet<(String, String)>>,
    watches: Mutex<HashMap<(String, String), Watch>>,
    /// One run at a time chooses a job node and commits its attempt, so two runs never take the
    /// same last place.
    assigning: tokio::sync::Mutex<()>,
    /// Runs being delivered to each job node and not yet counted in its load.
    reserved: Mutex<HashMap<NodeId, usize>>,
    /// What the meter may owe for each run this node drove, by app and run id; outlives a
    /// watch, a term and a leadership.
    ledgers: Mutex<HashMap<(String, String), ledger::Ledger>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ComputeState {
    /// The run's watch for this term and attempt. Outputs staged for the same attempt carry over
    /// a new term (charged once); another attempt's come back to be undone.
    fn take(
        &self,
        app: &str,
        run: &str,
        term: u64,
        attempt: u32,
    ) -> (Watch, Option<(Vec<FileMark>, u64)>) {
        let key = (app.to_owned(), run.to_owned());
        let mut watches = locked(&self.watches);
        let Some(old) = watches.get(&key).cloned() else {
            return (Watch::new(term, attempt), None);
        };
        if old.term == term && old.attempt == attempt {
            return (old, None);
        }
        let _gone = watches.remove(&key);
        let mut fresh = Watch::new(term, attempt);
        if old.attempt == attempt {
            fresh.staged = old.staged;
            fresh.charged = old.charged;
            fresh.fetched = old.fetched;
            (fresh, None)
        } else {
            (fresh, old.staged.map(|marks| (marks, old.charged)))
        }
    }

    fn put(&self, app: &str, run: &str, watch: Watch) {
        let mut watches = locked(&self.watches);
        let key = (app.to_owned(), run.to_owned());
        if watch.finished {
            let _gone = watches.remove(&key);
        } else {
            let _prev = watches.insert(key, watch);
        }
    }

    /// Whether a step of the run is under way: its watch is in use, not for sweeping.
    fn is_stepping(&self, app: &str, run: &str) -> bool {
        locked(&self.stepping).contains(&(app.to_owned(), run.to_owned()))
    }

    /// The runs that hold staged outputs or an unconfirmed final, for [`Node::sweep_watches`].
    fn candidates(&self) -> Vec<((String, String), Watch)> {
        locked(&self.watches)
            .iter()
            .map(|(k, w)| (k.clone(), w.clone()))
            .collect()
    }

    fn forget(&self, key: &(String, String)) {
        let _gone = locked(&self.watches).remove(key);
    }

    fn reserve(&self, node: NodeId) {
        *locked(&self.reserved).entry(node).or_default() += 1;
    }

    fn unreserve(&self, node: NodeId) {
        let mut reserved = locked(&self.reserved);
        if let Some(n) = reserved.get_mut(&node) {
            *n = n.saturating_sub(1);
        }
    }

    fn reserved(&self) -> HashMap<NodeId, usize> {
        locked(&self.reserved).clone()
    }

    /// Notes in the run's ledger what `note` does to it.
    fn ledger(&self, app: &str, run: &str, note: impl FnOnce(&mut ledger::Ledger)) {
        let mut ledgers = locked(&self.ledgers);
        note(ledgers.entry((app.to_owned(), run.to_owned())).or_default());
    }

    fn ledger_keys(&self) -> Vec<(String, String)> {
        locked(&self.ledgers).keys().cloned().collect()
    }

    /// Settles the run's ledger against `rec` (none: the record is gone), dropping it once
    /// nothing is left to settle.
    fn settle(&self, key: &(String, String), rec: Option<&RunRecord>) -> ledger::Charge {
        let mut ledgers = locked(&self.ledgers);
        let mut charge = ledger::Charge::default();
        let done = match (ledgers.get_mut(key), rec) {
            (Some(ledger), Some(rec)) => ledger.settle(rec, &mut charge),
            // Not covered: a record pruned past the finished runs kept, or of an app no longer
            // hosted here, drops what the ledger held unsettled, neither charged nor counted as
            // unaccounted (the meter is the run's bundle's, and only the record names it).
            _ => true,
        };
        if done {
            let _gone = ledgers.remove(key);
        }
        charge
    }

    fn progress(&self, app: &str, run: &str, term: u64) -> Option<(u8, String)> {
        locked(&self.watches)
            .get(&(app.to_owned(), run.to_owned()))
            .filter(|w| w.term == term)
            .and_then(|w| w.progress.clone())
    }
}

/// Marks a run's step as under way until dropped, even if the step panics.
struct Stepping<'a> {
    node: &'a Node,
    key: (String, String),
}

impl Drop for Stepping<'_> {
    fn drop(&mut self) {
        let _was = locked(&self.node.compute.stepping).remove(&self.key);
    }
}

/// Marks an app group as being driven until dropped, even if its round panics.
struct Driving<'a> {
    groups: &'a Mutex<HashSet<GroupId>>,
    group: GroupId,
}

impl Drop for Driving<'_> {
    fn drop(&mut self) {
        let _was = locked(self.groups).remove(&self.group);
    }
}

/// Where a queued run stands with the system group's queue.
enum Acquired {
    Granted,
    Waiting,
    Refused,
}

/// What `AcquireRun` answers.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AcquireState {
    Granted,
    Queued,
    Refused,
}

#[derive(Deserialize)]
struct AcquireAnswer {
    state: AcquireState,
    #[serde(default)]
    retryable: bool,
}

/// How an end of a run that was proposed turned out.
enum Landed {
    Committed,
    /// Nothing was decided: try again next round.
    Retry,
    /// This leader is behind the app's organization: it proposes no other end this round, which
    /// could land in place of this one.
    Behind,
    /// The entry was built on state that moved: nothing applied, a rebuilt one may land.
    Conflict,
    /// The run moved on without this entry (another final, another attempt).
    Superseded,
    /// The entry was refused for good.
    Refused,
    /// The final does not fit the log even without its result method.
    TooLarge,
    /// The outputs would name more origins than a file may.
    Origins,
}

/// What ends a run: how, and what the job node reported.
struct FinalPlan {
    attempt: u32,
    outcome: FinalOutcome,
    report: Option<Report>,
    signature: Option<String>,
    outputs: Vec<FileMark>,
    usage: ReportUsage,
    charged: u64,
}

impl FinalPlan {
    /// The leader's own outcome: no report, no outputs, no usage.
    fn leader(rec: &RunRecord, outcome: FinalOutcome) -> Self {
        Self {
            attempt: attempts_made(rec),
            outcome,
            report: None,
            signature: None,
            outputs: Vec::new(),
            usage: ReportUsage::default(),
            charged: 0,
        }
    }

    fn failed(rec: &RunRecord, reason: FailedReason) -> Self {
        Self::leader(rec, FinalOutcome::Failed { reason })
    }

    /// The leader's `timeout`, carrying `signed`, the job node's report that the run's latest
    /// attempt ran to its wall cap, when there is one: its usage is then the final's, so the
    /// record and the receipt state what the counters charge.
    fn timeout(rec: &RunRecord, signed: Option<(Report, String)>) -> Self {
        let plan = Self::failed(rec, FailedReason::Timeout);
        match signed {
            Some((report, signature)) if report.attempt == plan.attempt => Self {
                usage: report.usage,
                report: Some(report),
                signature: Some(signature),
                ..plan
            },
            _ => plan,
        }
    }

    /// A job's outcome, as its signed report says, its outputs charged `charged`.
    fn reported(report: Report, signature: String, outputs: Vec<FileMark>, charged: u64) -> Self {
        let outcome = match report.reason {
            None => FinalOutcome::Done,
            Some(reason) => FinalOutcome::Failed {
                reason: reason.into(),
            },
        };
        Self {
            attempt: report.attempt,
            outcome,
            usage: report.usage,
            report: Some(report),
            signature: Some(signature),
            outputs,
            charged,
        }
    }
}

/// A peer path of `segments`, each percent-encoded as one path segment.
pub(super) fn path_of(segments: &[&str]) -> String {
    let mut url = url::Url::parse("http://job.invalid/").expect("a constant URL");
    if let Ok(mut path) = url.path_segments_mut() {
        let _ = path.extend(segments);
    }
    url.path().trim_start_matches('/').to_owned()
}

/// The path of an attempt on a job node: `{app}/{run}/{attempt}`.
fn run_path(app: &str, run: &str, attempt: u32) -> String {
    path_of(&[app, run, &attempt.to_string()])
}

/// The record of a run as the API shows it: no arguments, no keys, and the plaintext sizes and
/// hashes of its files, its progress, queue state and failure text only when `files`. A job's run
/// names no file, message or progress to anyone: the runner and its steps write them.
fn run_json(
    rec: &RunRecord,
    progress: Option<(u8, String)>,
    queue: Option<Value>,
    files: bool,
) -> RunView {
    let open = rec.job.is_none();
    let marks = |outputs: &[FileMark]| -> Vec<RunFileView> {
        outputs
            .iter()
            .filter(|_| open)
            .map(|o| RunFileView {
                id: o.id.clone(),
                size: files.then_some(o.size),
                sha256: files.then(|| hex::encode(&o.sha256.0)),
            })
            .collect()
    };
    RunView {
        run: rec.run.clone(),
        method: rec.method.clone(),
        state: rec.state,
        cancel_requested: rec.cancel_requested,
        start_ts_ms: rec.start_ts_ms,
        caps: rec.caps,
        inputs: rec
            .inputs
            .iter()
            .filter(|_| open)
            .map(|i| RunFileView {
                id: i.id.clone(),
                size: files.then_some(i.size),
                sha256: files.then(|| i.sha256.clone()),
            })
            .collect(),
        attempts: rec
            .attempts
            .iter()
            .map(|a| AttemptView {
                attempt: a.attempt,
                node: a.node,
                ts_ms: a.ts_ms,
            })
            .collect(),
        final_: rec.final_.as_ref().map(|f| FinalView {
            attempt: f.attempt,
            outcome: f.outcome,
            outputs: marks(&f.outputs),
            usage: f.usage,
            ts_ms: f.ts_ms,
            message: (files && open && !f.message.is_empty()).then(|| f.message.clone()),
        }),
        progress: progress
            .filter(|_| files && open)
            .map(|(percent, step)| ProgressView { percent, step }),
        queue: queue.filter(|_| files && rec.state == RunState::Queued),
        // A run keeps no log (an app's log lines may hold user data); one an earlier release
        // kept (`rec.log`) is answered to no one.
        logs: files.then(Vec::new),
    }
}

/// `GET /apps/{app}/runs`: a page of the app's compute runs, newest first, and the cursor of
/// the next page (`null`: none).
#[derive(Debug, Serialize, Deserialize)]
pub struct RunList {
    items: Vec<RunView>,
    next: Option<String>,
}

/// A run's record as the API shows it (`#Run`): no arguments, no keys, and the plaintext sizes
/// and hashes of its files, its progress, queue state and failure text only to those who may
/// list the app's files.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunView {
    run: String,
    method: String,
    state: RunState,
    cancel_requested: bool,
    start_ts_ms: u64,
    caps: RunCaps,
    inputs: Vec<RunFileView>,
    attempts: Vec<AttemptView>,
    #[serde(rename = "final")]
    final_: Option<FinalView>,
    progress: Option<ProgressView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queue: Option<Value>,
    /// Always empty, to those who may list the files (deprecated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    logs: Option<Vec<Value>>,
}

/// A file a run reads or wrote (`#RunFile`): its size and hash only to those who may list files.
#[derive(Debug, Serialize, Deserialize)]
pub struct RunFileView {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

/// One attempt of a [`RunView`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptView {
    attempt: u32,
    node: u64,
    ts_ms: u64,
}

/// How a [`RunView`] ended.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FinalView {
    attempt: u32,
    outcome: FinalOutcome,
    outputs: Vec<RunFileView>,
    usage: ReportUsage,
    ts_ms: u64,
    message: Option<String>,
}

/// The leader's last poll of a running run.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProgressView {
    percent: u8,
    step: String,
}

/// Tests only.
#[cfg(feature = "testing")]
impl Node {
    /// Notes `run` of `app` as one this node watches, and owes the meter the final of `id_term` for.
    pub fn track_run(&self, app: &str, run: &str, id_term: u64) {
        let key = (app.to_owned(), run.to_owned());
        let _new = locked(&self.compute.watches).insert(key, Watch::new(1, 1));
        self.compute.ledger(app, run, |l| l.final_built(id_term));
    }

    /// How many runs this node watches, and for how many it owes the meter.
    pub fn tracked_runs(&self) -> (usize, usize) {
        (
            self.compute.candidates().len(),
            self.compute.ledger_keys().len(),
        )
    }
}

impl Node {
    /// One round of run driving, for each component app group this node leads, unless the
    /// previous round for that app is still running. Each run is stepped in a task of its own.
    pub fn drive_runs(self: &Arc<Self>) {
        self.sweep_watches();
        self.settle_ledgers();
        self.admit_job_nodes();
        for (group, g) in self.led_component_groups() {
            if !locked(&self.compute.driving).insert(group) {
                continue;
            }
            let node = Arc::clone(self);
            self.spawn_until_stopped(async move {
                let _driving = Driving {
                    groups: &node.compute.driving,
                    group,
                };
                node.drive_app_runs(&g).await;
            });
        }
    }

    /// Undoes the staged outputs `marks` unless the app holds one as a blob: then a final that did
    /// commit owns them.
    fn discard_unowned(
        &self,
        g: &Group<AppMachine>,
        app_id: &str,
        marks: &[FileMark],
        charged: u64,
    ) {
        let owned = g.read_local(|m, _| marks.iter().any(|f| holds_file(m, &f.id)));
        if !owned {
            self.discard(app_id, stored_of(marks, charged));
        }
    }

    /// For ended runs: undoes outputs staged for a final that did not commit (unless the app holds
    /// them as blobs). Active runs are left alone.
    fn sweep_watches(&self) {
        for (key, watch) in self.compute.candidates() {
            let (app_id, run) = &key;
            let Some(g) = self.hosted_even_empty(app_id) else {
                self.compute.forget(&key);
                continue;
            };
            if g.installing() || self.compute.is_stepping(app_id, run) {
                continue;
            }
            let record = g.read_local(|m, _| m.run_record(run));
            if record.as_ref().is_some_and(|r| r.state.is_active()) {
                continue;
            }
            self.compute.forget(&key);
            if let Some(marks) = &watch.staged {
                self.discard_unowned(&g, app_id, marks, watch.charged);
            }
        }
    }

    /// Counts what each run's record shows this node owes the meter for ([`ledger`]): on every
    /// node, leader or not, so an entry whose answer its builder lost is counted when it applies.
    fn settle_ledgers(&self) {
        for key in self.compute.ledger_keys() {
            let (app_id, run) = &key;
            // The step under way may still note a report it gets as the run ends.
            if self.compute.is_stepping(app_id, run) {
                continue;
            }
            let g = self.hosted_even_empty(app_id);
            // No record while an install holds the state: settled now, its charge would be lost.
            if g.as_ref().is_some_and(|g| g.installing()) {
                continue;
            }
            let record = g.and_then(|g| g.read_local(|m, _| m.run_record(run)));
            let charge = self.compute.settle(&key, record.as_ref());
            let Some(rec) = record.filter(|_| !charge.is_empty()) else {
                continue;
            };
            let meter = self.meter(app_id, &rec.bundle);
            self.usage.computed(&meter, &charge.usage, charge.reported);
            if charge.unaccounted > 0 {
                warn!(app = %app_id, run, attempts = charge.unaccounted, "compute attempts ended with no signed report: their usage is unknown");
                self.usage.unaccounted(&meter, charge.unaccounted);
            }
        }
    }

    async fn drive_app_runs(self: &Arc<Self>, g: &Arc<Group<AppMachine>>) {
        let app_id = g.read_local(|m, _| m.app_id.clone());
        let Some(app) = self.sys(|s| s.apps.records.get(&app_id).cloned()) else {
            return;
        };
        let status = g.status();
        if !status.is_leader {
            return;
        }
        self.release_strays(g, &app_id).await;
        let active = g.read_local(|m, _| [m.active_runs(), m.active_job_runs()].concat());
        for run in active {
            let key = (app_id.clone(), run.clone());
            if !locked(&self.compute.stepping).insert(key.clone()) {
                continue;
            }
            let (node, g, app) = (Arc::clone(self), Arc::clone(g), app.clone());
            let term = status.term;
            self.spawn_until_stopped(async move {
                let _stepping = Stepping { node: &node, key };
                node.step_run(&g, &app, &run, term).await;
            });
        }
    }

    /// Frees the system slots of this app's runs that are no longer active: a leader that
    /// crashed between a final and its release, or a deposed one that never got to it.
    async fn release_strays(&self, g: &Group<AppMachine>, app_id: &str) {
        let slots: Vec<String> = self.sys(|s| {
            s.compute
                .runs
                .get(app_id)
                .map(|runs| runs.keys().cloned().collect())
                .unwrap_or_default()
        });
        for run in slots {
            let status = g.status();
            let stray = g.read_local(|m, _| {
                let known = m.run_record(&run).is_some();
                let caught_up = status.last_log.is_none_or(|last| status.applied >= last);
                let active = m.active_runs().contains(&run) || m.active_job_runs().contains(&run);
                !active && (known || caught_up)
            });
            if stray {
                self.release_slot(app_id, &run).await;
            }
        }
    }

    async fn release_slot(&self, app_id: &str, run: &str) {
        let cmd = SystemCmd::ReleaseRun {
            app: app_id.to_owned(),
            run: run.to_owned(),
        };
        if let Err(e) = self.sys_write(&cmd).await {
            debug!(app = %app_id, run, error = %e.message, "run slot not released");
        }
    }

    async fn step_run(&self, g: &Group<AppMachine>, app: &AppRecord, run: &str, term: u64) {
        let status = g.status();
        if !status.is_leader || status.term != term {
            return;
        }
        let Some(rec) = g
            .read_local(|m, _| m.run_record(run))
            .filter(|r| r.state.is_active())
        else {
            return;
        };
        let attempts = attempts_made(&rec);
        let (mut watch, orphaned) = self.compute.take(&app.app_id, run, term, attempts);
        if let Some((marks, charged)) = orphaned {
            self.discard_unowned(g, &app.app_id, &marks, charged);
        }
        watch.tick(Instant::now(), self.sys_fresh().await);
        let drive = Drive {
            node: self,
            g,
            app,
            rec: &rec,
        };
        if rec.cancel_requested {
            drive.cancel(&mut watch).await;
        } else if rec.state == RunState::Queued {
            drive.place(&mut watch).await;
        } else {
            drive.watch(&mut watch).await;
        }
        self.compute.put(&app.app_id, run, watch);
    }

    /// The reserved view of a run's record, with its progress when this node leads the app.
    pub(super) fn run_view(
        &self,
        g: &Group<AppMachine>,
        req: &ViewRequest,
    ) -> Result<ViewAnswer, ApiError> {
        let files = req.args["files"].as_bool().unwrap_or(false);
        if req.args.get("run").is_none() {
            return self.runs_view(g, req, files);
        }
        let run = req.args["run"]
            .as_str()
            .ok_or_else(|| ApiError::bad_request("BAD_RUN", "name the run"))?;
        let (record, applied) =
            g.read_local(|m, applied| (m.run_record(run).filter(|r| r.job.is_none()), applied));
        let status = g.status();
        let progress = record
            .as_ref()
            .filter(|r| status.is_leader && r.state.is_active())
            .and_then(|_| self.compute.progress(&req.app_id, run, status.term));
        Ok(ViewAnswer {
            index: applied,
            status: Status::Ok,
            result: record.map_or(Value::Null, |r| {
                let queue = self.queue_json(&req.app_id, &r, files);
                json!(run_json(&r, progress, queue, files))
            }),
            error: Value::Null,
            timeout: false,
            stream: Vec::new(),
            opened: Vec::new(),
        })
    }

    /// The reserved view of an ended job's receipt source; `evidence` adds what each job signed
    /// and the attestations. Only the node's own routes and host call name it.
    pub(super) fn job_receipt_view(
        &self,
        g: &Group<AppMachine>,
        req: &ViewRequest,
    ) -> Result<ViewAnswer, ApiError> {
        let job = (req.args["job"].as_str())
            .ok_or_else(|| ApiError::bad_request("BAD_JOB", "name the job"))?;
        let evidence = req.args["evidence"].as_bool() == Some(true);
        let (source, applied) =
            g.read_local(|m, applied| (m.job_receipt_source(job, evidence), applied));
        let source = source.map_err(unready_error)?;
        Ok(ViewAnswer {
            index: applied,
            status: Status::Ok,
            result: serde_json::to_value(&source)
                .map_err(|e| ApiError::internal(&e.to_string()))?,
            error: Value::Null,
            timeout: false,
            stream: Vec::new(),
            opened: Vec::new(),
        })
    }

    /// Where the queue holds a queued run, read from this node's system state; for `files` only.
    fn queue_json(&self, app_id: &str, rec: &RunRecord, files: bool) -> Option<Value> {
        (files && rec.state == RunState::Queued).then(|| {
            self.sys(|s| {
                let slot = s.run_slot(app_id, &rec.run);
                let pool = match slot {
                    Some(_) => s.dispatch_pool(app_id, &rec.run).unwrap_or_default(),
                    None => s.pool_for(rec.caps.memory_mib).unwrap_or_default(),
                };
                let state = match slot {
                    None => "unplaced",
                    Some(slot) if slot.granted => "granted",
                    Some(_) => "waiting",
                };
                let mut queue = json!({
                    "state": state,
                    "capacity": s.pool_capacity(&pool),
                    "pool": pool,
                });
                if let Some(reason) = s.wait_reason(app_id, &rec.run) {
                    queue["reason"] = json!(reason);
                }
                queue
            })
        })
    }

    /// A page of the run records, each as the single-run view shows it.
    fn runs_view(
        &self,
        g: &Group<AppMachine>,
        req: &ViewRequest,
        files: bool,
    ) -> Result<ViewAnswer, ApiError> {
        let limit = req.args["limit"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=MAX_REPORT_PAGE).contains(n))
            .ok_or_else(|| {
                ApiError::bad_request("BAD_LIMIT", &format!("limit is 1 to {MAX_REPORT_PAGE}"))
            })?;
        let before = match req.args["cursor"].as_str() {
            None => None,
            Some(c) => Some(
                key_of(c)?
                    .split_once(':')
                    .and_then(|(ts, run)| Some((ts.parse().ok()?, run.to_owned())))
                    .ok_or_else(|| {
                        ApiError::bad_request("BAD_CURSOR", "not a cursor of this list")
                    })?,
            ),
        };
        let (page, next, applied) = g.read_local(|m, applied| {
            let (page, next) = m.runs_page(limit, before.as_ref());
            (page, next, applied)
        });
        let status = g.status();
        let runs: Vec<RunView> = page
            .iter()
            .map(|r| {
                let progress = (status.is_leader && r.state.is_active())
                    .then(|| self.compute.progress(&req.app_id, &r.run, status.term))
                    .flatten();
                let queue = self.queue_json(&req.app_id, r, files);
                run_json(r, progress, queue, files)
            })
            .collect();
        Ok(ViewAnswer {
            index: applied,
            status: Status::Ok,
            result: json!(RunList {
                items: runs,
                next: next.map(|(ts, run)| cursor_of(&format!("{ts}:{run}"))),
            }),
            error: Value::Null,
            timeout: false,
            stream: Vec::new(),
            opened: Vec::new(),
        })
    }
}

/// The packages a job tick's commands name that its job has not pinned, resolved from this node's
/// system state, and the refusal of its runner when only the submitter's organization allowed it; apply takes them as they are, so followers never read their own.
fn tick_pins(
    node: &Node,
    app_id: &str,
    m: &AppMachine,
    rec: &RunRecord,
    plan: &FinalPlan,
) -> Vec<JobPin> {
    let Some(job) = (rec.job.as_ref()).and_then(|id| m.job(id)) else {
        return Vec::new();
    };
    // A step's final names only the runner, which its next tick would start.
    let result = if is_tick(&job.id, &rec.run) {
        match plan.report.as_ref() {
            Some(report) => report.result.clone(),
            None => return Vec::new(),
        }
    } else {
        Vec::new()
    };
    let held = m.job_pins(&job.id);
    let submitter = job.principal.account();
    let named = named_packages(&result, &job.runner);
    let orgs: std::collections::BTreeMap<_, _> = (named.iter())
        .flat_map(|(package, _)| node.release_org_view(package))
        .collect();
    node.sys(|s| {
        let app = s.apps.records.get(app_id)?;
        Some(leader_pins(s, app, submitter, &orgs, &held, &named))
    })
    .unwrap_or_default()
}

/// One run being driven: the node, the app's group and the run's record as the round read it.
struct Drive<'a> {
    node: &'a Node,
    g: &'a Group<AppMachine>,
    app: &'a AppRecord,
    rec: &'a RunRecord,
}

impl Drive<'_> {
    /// A queued run: get a place from the system queue, then a job node.
    async fn place(&self, watch: &mut Watch) {
        let refused = FinalPlan::failed(self.rec, FailedReason::Refused);
        // Only a run recorded before compute components existed lacks one.
        if self.rec.compute_bundle.is_none() || self.component_is_gone().await {
            self.end(&refused, watch).await;
            return;
        }
        match self.acquire().await {
            Acquired::Waiting => {
                self.warn_without_capacity(watch);
                let limits = self.node.limits();
                let now_ms = self.node.clock.now_ms();
                if watch.waiting_too_long(limits.queued_timeout, limits.outage_credit, now_ms) {
                    let unserved = FinalPlan::failed(self.rec, FailedReason::NotGranted);
                    self.end(&unserved, watch).await;
                }
            }
            Acquired::Refused => {
                self.end(&refused, watch).await;
            }
            Acquired::Granted => {
                if self.assign(&[], watch).await {
                    watch.unplaced_since = None;
                } else {
                    let limits = self.node.limits();
                    let now_ms = self.node.clock.now_ms();
                    if watch.unplaced_too_long(limits.queued_timeout, limits.outage_credit, now_ms)
                    {
                        self.end(&refused, watch).await;
                    }
                }
            }
        }
    }

    /// Warns once when the run's pool has had no job node for `NO_CAPACITY_WARN_AFTER`.
    fn warn_without_capacity(&self, watch: &mut Watch) {
        let (app_id, run) = (&self.app.app_id, &self.rec.run);
        let (reason, pool) = self.node.sys(|s| {
            (
                s.wait_reason(app_id, run),
                s.dispatch_pool(app_id, run).unwrap_or_default(),
            )
        });
        if watch.no_capacity_too_long(reason == Some("NO_CAPACITY"), NO_CAPACITY_WARN_AFTER) {
            warn!(app = %app_id, run, pool, "run waits for a pool with no job node");
        }
    }

    /// Whether the compute component the run pinned is no longer installed (its release was
    /// uninstalled), judged on the system state as of now: a node that cannot catch up says no.
    async fn component_is_gone(&self) -> bool {
        let Some(hash) = &self.rec.compute_bundle else {
            return false;
        };
        let known = |node: &Node| node.sys(|s| s.packages.bundles.contains_key(hash));
        if known(self.node) {
            return false;
        }
        self.node.sys_fresh().await && !known(self.node)
    }

    async fn acquire(&self) -> Acquired {
        let (app_id, run) = (&self.app.app_id, &self.rec.run);
        let slot = self.node.sys(|s| s.run_slot(app_id, run).cloned());
        match slot {
            Some(RunSlot { refused: true, .. }) => return Acquired::Refused,
            Some(slot) if slot.granted => return Acquired::Granted,
            Some(_) => return Acquired::Waiting,
            None => {}
        }
        // Older nodes never see the queue's commands: only a registered job node lets them in.
        if self.node.sys(|s| s.job_nodes().next().is_none()) {
            return Acquired::Waiting;
        }
        let _fresh = self.node.sys_fresh().await;
        let Some(payer) = self
            .node
            .sys(|s| s.apps.records.get(app_id).map(|a| s.quota_payer(a)))
        else {
            return Acquired::Waiting;
        };
        // An older node would drop `pool` when it applies the command, so a named pool waits for
        // every node to run this release; until then the run is placed by its memory.
        let pool = match &self.rec.pool {
            Some(_) if !self.node.nodes_behind_release().await.is_empty() => None,
            named => named.clone(),
        };
        let cmd = SystemCmd::AcquireRun {
            app: app_id.clone(),
            run: run.clone(),
            payer,
            fuel: self.rec.caps.fuel,
            memory_mib: self.rec.caps.memory_mib,
            pool,
        };
        let answer = match self.node.sys_write(&cmd).await {
            Ok(answer) => serde_json::from_value::<AcquireAnswer>(answer),
            Err(e) => {
                debug!(app = %app_id, run, error = %e.message, "run not acquired");
                return Acquired::Waiting;
            }
        };
        match answer {
            Ok(AcquireAnswer {
                state: AcquireState::Granted,
                ..
            }) => Acquired::Granted,
            Ok(AcquireAnswer {
                state: AcquireState::Refused,
                retryable: false,
            }) => Acquired::Refused,
            Ok(_) => Acquired::Waiting,
            Err(e) => {
                let named = crate::log_safe::serde(&e);
                warn!(app = %app_id, run, error_kind = %named, "unreadable answer to AcquireRun");
                Acquired::Waiting
            }
        }
    }

    /// Chooses a job node (not one of `avoid` while another is free), hands it the attempt and only
    /// then commits it, so a busy or unreachable node spends no attempt. Whether one was found.
    async fn assign(&self, avoid: &[NodeId], watch: &mut Watch) -> bool {
        let attempt = attempts_made(self.rec).saturating_add(1);
        let blobs = self.g.read_local(|m, _| m.blob_view());
        let mut failed: Vec<NodeId> = Vec::new();
        loop {
            let surveyed = self.node.survey_jobs(self.app, &failed).await;
            let peer = {
                let _one = self.node.compute.assigning.lock().await;
                let reserved = self.node.compute.reserved();
                let pool = self.node.sys(|s| {
                    s.dispatch_pool(&self.app.app_id, &self.rec.run)
                        .unwrap_or_default()
                });
                let in_pool = |id: NodeId| {
                    self.node.sys(|s| {
                        s.fleet
                            .nodes
                            .get(&id)
                            .is_some_and(|n| s.node_in_pool(n, &pool))
                    })
                };
                let Some(peer) = job_io::pick_job(surveyed, avoid, &reserved, &in_pool) else {
                    return false;
                };
                self.node.compute.reserve(peer.id);
                peer
            };
            let placed = self.place_on(&peer, attempt, &blobs).await;
            self.node.compute.unreserve(peer.id);
            match placed {
                None => failed.push(peer.id),
                Some(committed) => {
                    if committed {
                        self.discard_staged(watch);
                        *watch = Watch::new(watch.term, attempt);
                        watch.sent = true;
                    }
                    return true;
                }
            }
        }
    }

    /// Delivers the attempt to `peer`, then commits it. `None`: it was not taken. `Some(false)`: it
    /// was taken but not committed as ours, and the job node's run is dropped.
    async fn place_on(
        &self,
        peer: &crate::node::JobPeer,
        attempt: u32,
        blobs: &crate::component::blobs::Blobs,
    ) -> Option<bool> {
        let assignment = match self
            .node
            .build_assignment(self.app, self.rec, attempt, peer, blobs)
        {
            Ok(a) => a,
            Err(e) => {
                warn!(app = %self.app.app_id, run = %self.rec.run, error = %e, "assignment not built");
                return None;
            }
        };
        let digest = hex::encode(assignment_digest(&assignment).ok()?);
        if let Err(e) = self.deliver(peer, &assignment).await {
            debug!(app = %self.app.app_id, run = %self.rec.run, node = peer.id, error = %e, "attempt not taken");
            return None;
        }
        if self
            .commit_attempt(attempt, peer, &digest, &assignment.owner)
            .await
        {
            return Some(true);
        }
        self.delete_on(peer, attempt).await;
        Some(false)
    }

    /// Commits the attempt; whether it is the one recorded for `attempt` now, with this node and
    /// assignment. An attempt another leader committed first is not ours to send.
    async fn commit_attempt(
        &self,
        attempt: u32,
        peer: &crate::node::JobPeer,
        digest: &str,
        owner: &str,
    ) -> bool {
        let node = self.node;
        let run = &self.rec.run;
        // Only a receipt reads it, and a replica on an older release would drop it.
        let receipt_run = match &self.rec.job {
            Some(job) if self.node.replicas_take_logs().await => Some(job.clone()),
            _ => None,
        };
        let job_key = hex::encode(peer.job_key);
        // Noted first: an attempt that commits while its answer is lost is still this node's.
        node.compute
            .ledger(&self.app.app_id, run, |l| l.assigned(attempt, digest));
        let proposed = self
            .g
            .propose_led(
                |m, _, _| {
                    let next = m.run_record(run).is_some_and(|r| {
                        r.state.is_active()
                            && !r.cancel_requested
                            && r.attempts.len() + 1 == attempt as usize
                    });
                    if !next {
                        return Proposal::Reply(Vec::new());
                    }
                    let mut cmd = ComponentCmd::ComputeAttempt(Box::new(AttemptEntry {
                        run: run.clone(),
                        attempt,
                        node: peer.id,
                        job_key: job_key.clone(),
                        assignment_digest: digest.to_owned(),
                        ts_ms: node.stamp(m),
                        // Once per job and job key: an earlier final already kept it.
                        job_attestation: receipt_run
                            .as_deref()
                            .filter(|r| !m.attestation_kept(r, &job_key))
                            .map(|_| peer.doc.clone()),
                        owner: owner.to_owned(),
                    }));
                    Proposal::Append(entry_bytes(&mut cmd).0)
                },
                crate::node::app_write_deadline(),
            )
            .await;
        if let Err(e) = proposed {
            debug!(app = %self.app.app_id, run, error = %e, "attempt not committed");
            return false;
        }
        self.g
            .read_local(|m, _| m.run_record(run))
            .and_then(|r| r.attempt(attempt).cloned())
            .is_some_and(|a| a.node == peer.id && a.assignment_digest == digest)
    }

    /// A running run: poll its job node, and act on what it says or on its silence.
    async fn watch(&self, watch: &mut Watch) {
        let Some(attempt) = self.rec.attempts.last() else {
            return;
        };
        if self.past_ceiling(attempt) {
            // A report held while this leader could not commit it still ends the run its own way.
            if !self.finish_held(attempt, watch).await {
                self.end_timeout(watch).await;
            }
            return;
        }
        if self.timed_out(attempt, watch) {
            if !self.rescue(attempt, watch).await {
                self.end_timeout(watch).await;
            }
            return;
        }
        if watch
            .polled
            .is_some_and(|at| at.elapsed() < self.node.limits().poll)
        {
            return;
        }
        watch.polled = Some(Instant::now());
        match self.poll(attempt).await {
            job_io::Polled::Silent => self.silent(attempt, watch).await,
            job_io::Polled::Deferred => {}
            job_io::Polled::Lost => self.lost_unless_held(attempt, watch).await,
            job_io::Polled::Running(progress) => {
                watch.saw();
                watch.sent = true;
                watch.progress = progress;
            }
            job_io::Polled::Unknown if watch.sent => self.lost_unless_held(attempt, watch).await,
            job_io::Polled::Unknown | job_io::Polled::Awaiting => match self.send(attempt).await {
                job_io::Sent::Delivered => {
                    watch.sent = true;
                    watch.saw();
                }
                job_io::Sent::Failed => self.silent(attempt, watch).await,
                job_io::Sent::Impossible => self.lost_unless_held(attempt, watch).await,
            },
            job_io::Polled::Done(report, signature) => {
                if self.finish(attempt, *report, signature, watch).await {
                    self.silent(attempt, watch).await;
                }
            }
        }
    }

    /// Ends the run as the report held for `attempt`, if any, says; whether it did (or the attempt
    /// was given up for it).
    async fn finish_held(&self, attempt: &Attempt, watch: &mut Watch) -> bool {
        if let Some((report, signature)) = watch.held_for(attempt.attempt) {
            let _job_side = self.finish(attempt, report, signature, watch).await;
        }
        watch.finished || watch.attempt != attempt.attempt
    }

    /// The job node did not answer: the attempt is lost once it has been silent long enough,
    /// unless a final or a report for it turns up first.
    async fn silent(&self, attempt: &Attempt, watch: &mut Watch) {
        let limit = self.node.limits().lost_after;
        if watch.silent_for(limit, Instant::now()) && !self.rescue(attempt, watch).await {
            self.lost(attempt, watch).await;
        }
    }

    /// Before an attempt is given up: whether the record holds a final, or a held report or a
    /// fresh poll still ends the run. True when it must not be given up now.
    async fn rescue(&self, attempt: &Attempt, watch: &mut Watch) -> bool {
        let active = self
            .g
            .read_local(|m, _| m.run_record(&self.rec.run))
            .is_some_and(|r| r.state.is_active());
        if !active {
            return true;
        }
        if let Some((report, signature)) = watch.held_for(attempt.attempt) {
            let _job_side = self.finish(attempt, report, signature, watch).await;
            if watch.attempt != attempt.attempt || watch.rescued() {
                return true;
            }
        }
        match self.poll(attempt).await {
            job_io::Polled::Done(report, signature) => {
                let _job_side = self.finish(attempt, *report, signature, watch).await;
                watch.attempt != attempt.attempt || watch.rescued()
            }
            job_io::Polled::Deferred => {
                let credit = self.node.limits().outage_credit;
                watch.outage(Instant::now(), credit) < credit
            }
            _ => false,
        }
    }

    /// The job node says the attempt is gone: a held report for it still ends the run, and only
    /// if that neither ends the run nor waits on the leader's own writes is the attempt lost.
    async fn lost_unless_held(&self, attempt: &Attempt, watch: &mut Watch) {
        if let Some((report, signature)) = watch.held_for(attempt.attempt) {
            let _job_side = self.finish(attempt, report, signature, watch).await;
            if watch.attempt != attempt.attempt || watch.rescued() {
                return;
            }
        }
        self.lost(attempt, watch).await;
    }

    /// The attempt is lost: another job node takes the next one, or the run ends `lost`. It
    /// counts as unaccounted once an entry this node builds leaves it behind, unless a report
    /// of it that held up was noted (one refused by the state for good). An attempt that ran
    /// until its wall cap is never lost: the run ends `timeout`, as its report said.
    async fn lost(&self, attempt: &Attempt, watch: &mut Watch) {
        if watch.wall_capped == Some(attempt.attempt) {
            self.end_timeout(watch).await;
            return;
        }
        self.node.forget_job(attempt.node);
        if self.rec.cancel_requested {
            self.end_cancelled(watch).await;
        } else if self.rec.attempts.len() < usize::try_from(MAX_ATTEMPTS).unwrap_or(usize::MAX) {
            if self.holds_place() && self.retry_affordable() {
                let _placed = self.assign(&[attempt.node], watch).await;
            } else {
                // Apply takes `lost` only once every attempt is used, so this ends as a timeout.
                self.end_timeout(watch).await;
            }
        } else {
            let plan = FinalPlan::failed(self.rec, FailedReason::Lost);
            self.end(&plan, watch).await;
        }
    }

    /// Whether the run's job budget has what another attempt would hold; a run of no job always
    /// does. A retry it could not hold ends the run `timeout`.
    fn retry_affordable(&self) -> bool {
        self.g.read_local(|m, _| m.job_affords_attempt(self.rec))
    }

    /// Whether the app clock, less this leader's outages, is past the attempt's wall cap and
    /// the grace for its report.
    fn timed_out(&self, attempt: &Attempt, watch: &Watch) -> bool {
        let passed = Duration::from_millis(self.node.clock.now_ms().saturating_sub(attempt.ts_ms));
        let now = Instant::now();
        let allowed = Duration::from_secs(u64::from(self.rec.caps.wall_secs))
            + self.node.limits().deadline_grace;
        passed.saturating_sub(watch.outage(now, self.node.limits().outage_credit)) > allowed
    }

    /// The app time after which the run ends by timeout whatever the leader saw or holds: the
    /// wall cap, the grace and the most outage a deadline forgives.
    fn past_ceiling(&self, attempt: &Attempt) -> bool {
        let limits = self.node.limits();
        let passed = Duration::from_millis(self.node.clock.now_ms().saturating_sub(attempt.ts_ms));
        let wall = Duration::from_secs(u64::from(self.rec.caps.wall_secs));
        passed > wall + limits.deadline_grace + limits.outage_credit
    }

    /// Ends the run `timeout`. When the latest attempt's job node signed that it ran to its wall
    /// cap, the final carries that report, so its usage is the one charged and the one the receipt states.
    async fn end_timeout(&self, watch: &mut Watch) {
        let signed = watch.held_for(attempts_made(self.rec)).filter(|(r, _)| {
            r.status == ReportStatus::Failed && r.reason == Some(FailReason::Timeout)
        });
        let plan = FinalPlan::timeout(self.rec, signed);
        if self.end(&plan, watch).await {
            // The state refused the report for good: the run still ends, as the leader's own.
            watch.refused = None;
            let bare = FinalPlan::timeout(self.rec, None);
            self.end(&bare, watch).await;
        }
    }

    /// A cancel was requested: a job that finished first is taken as it reports, else the run is
    /// stopped and ends cancelled, asked again each round until [`CANCEL_DEADLINE`].
    async fn cancel(&self, watch: &mut Watch) {
        let Some(attempt) = self.rec.attempts.last() else {
            self.end_cancelled(watch).await;
            return;
        };
        let limit = self.node.limits().cancel_deadline;
        if watch.cancel_overdue(limit, Instant::now()) {
            self.force_cancel(attempt, watch).await;
            return;
        }
        match self.poll(attempt).await {
            job_io::Polled::Done(report, signature) => {
                let _job_side = self.finish(attempt, *report, signature, watch).await;
                return;
            }
            job_io::Polled::Deferred => return,
            // A job node that does not answer a poll would not answer a delete either.
            job_io::Polled::Silent => {
                self.force_cancel(attempt, watch).await;
                return;
            }
            _ => {}
        }
        match self.delete_job_run(attempt).await {
            job_io::Deleted::Running => {}
            job_io::Deleted::Ended(report, signature)
                if report.status == ReportStatus::Failed
                    && report.reason == Some(FailReason::Cancelled) =>
            {
                let _job_side = self.finish(attempt, *report, signature, watch).await;
            }
            job_io::Deleted::Ended(report, _) => {
                // It ended on its own first: its signed usage is owed, though the run ends cancelled.
                self.note_signed(attempt.attempt, &report);
                self.end_cancelled(watch).await;
            }
            job_io::Deleted::Gone => self.end_cancelled(watch).await,
        }
    }

    /// The job node of `attempt` signed `report` (checked against the attempt) and it holds up:
    /// its usage is owed once an entry this node builds leaves the attempt behind. Usage over
    /// the run's caps does not hold up and is not noted: the attempt counts as unaccounted.
    fn note_signed(&self, attempt: u32, report: &Report) {
        if AppMachine::check_usage(&self.rec.caps, &report.usage).is_err() {
            return;
        }
        let usage = report.usage;
        self.node
            .compute
            .ledger(&self.app.app_id, &self.rec.run, |l| {
                l.signed(attempt, usage)
            });
    }

    /// The job node does not say it stopped: the run ends as the report held for the attempt
    /// says, else cancelled with no usage. The job run is deleted once the final stands.
    async fn force_cancel(&self, attempt: &Attempt, watch: &mut Watch) {
        if self.finish_held(attempt, watch).await {
            return;
        }
        // Only the leader's own writes keep the held report from ending the run, up to the ceiling.
        let waits = watch.leader_wait && watch.held_for(attempt.attempt).is_some();
        if !waits || self.past_ceiling(attempt) {
            self.end_cancelled(watch).await;
        }
    }

    /// Ends the run as cancelled by the leader, with no usage in its final.
    async fn end_cancelled(&self, watch: &mut Watch) {
        let plan = FinalPlan::leader(self.rec, FinalOutcome::Cancelled);
        self.end(&plan, watch).await;
    }

    /// Commits `plan` and, once it stands, frees the run's slot; its usage is counted from the
    /// record ([`Node::settle_ledgers`]). Whether the attempt of a reported final the state
    /// refused for good must be given up as lost.
    async fn end(&self, plan: &FinalPlan, watch: &mut Watch) -> bool {
        if watch.behind || watch.already_refused(plan, self.rec.cancel_requested) {
            return false;
        }
        let landed = self.commit_final(plan).await;
        watch.behind = matches!(landed, Landed::Behind);
        // Nothing computes for it any more: others need not wait until this leader can commit.
        // Not a queued run's place: one released is never granted again.
        if matches!(landed, Landed::Retry | Landed::Behind) && !self.rec.attempts.is_empty() {
            self.free_place().await;
        }
        match landed {
            Landed::Committed => self.after_final(plan, watch).await,
            Landed::Retry | Landed::Behind | Landed::Conflict if plan.report.is_some() => {
                watch.leader_wait = true;
                watch.saw();
            }
            Landed::Retry | Landed::Behind | Landed::Conflict => {}
            Landed::Superseded => {
                self.discard_staged(watch);
            }
            Landed::Refused => {
                warn!(app = %self.app.app_id, run = %self.rec.run, "a final was refused");
                watch.refused = Some((plan.attempt, plan.outcome, self.rec.cancel_requested));
                self.discard_staged(watch);
                return plan.report.is_some();
            }
            Landed::TooLarge | Landed::Origins => {
                self.discard_staged(watch);
                let reason = match landed {
                    Landed::Origins => FailedReason::Quota,
                    _ => FailedReason::TooLarge,
                };
                let failed = FinalPlan::failed(self.rec, reason);
                if matches!(self.commit_final(&failed).await, Landed::Committed) {
                    self.after_final(&failed, watch).await;
                }
            }
        }
        false
    }

    /// Undoes what a final staged (the outputs' bytes and their charge) that did not commit,
    /// unless the app holds them as blobs: then a final that did commit owns them.
    fn discard_staged(&self, watch: &mut Watch) {
        let Some(marks) = watch.staged.take() else {
            return;
        };
        (self.node).discard_unowned(self.g, &self.app.app_id, &marks, watch.charged);
    }

    fn holds_place(&self) -> bool {
        let (app_id, run) = (&self.app.app_id, &self.rec.run);
        self.node.sys(|s| s.run_slot(app_id, run).is_some())
    }

    async fn free_place(&self) {
        if self.holds_place() {
            (self.node)
                .release_slot(&self.app.app_id, &self.rec.run)
                .await;
        }
    }

    async fn after_final(&self, plan: &FinalPlan, watch: &mut Watch) {
        watch.finished = true;
        if watch.staged.as_ref().is_some_and(|s| *s != plan.outputs) {
            self.discard_staged(watch);
        }
        self.free_place().await;
        if let Some(attempt) = self.rec.attempts.last() {
            // A job that ended after a leader's timeout or cancel still signs its usage, owed by
            // the payer. Not after a `lost` final: that attempt failed on its job node's side,
            // nor after a final that carried the attempt's report: its usage is charged.
            let leaders_stop = plan.report.is_none()
                && matches!(
                    plan.outcome,
                    FinalOutcome::Cancelled
                        | FinalOutcome::Failed {
                            reason: FailedReason::Timeout
                        }
                );
            if let job_io::Deleted::Ended(report, _) = self.delete_job_run(attempt).await {
                if leaders_stop {
                    self.note_signed(attempt.attempt, &report);
                }
            }
        }
    }

    /// Proposes the end of the run: the result method runs inside the entry, on the state it is
    /// built on, and its effects apply with the final or not at all.
    async fn commit_final(&self, plan: &FinalPlan) -> Landed {
        for _ in 0..FINAL_CONFLICT_TRIES {
            match self.propose_final(plan).await {
                Landed::Conflict => {}
                landed => return landed,
            }
        }
        Landed::Retry
    }

    /// The origins of what a reported run read, from the app's blobs: none when its outputs
    /// would name more than a file may.
    fn taint(&self, blobs: &Blobs, plan: &FinalPlan) -> Option<Vec<String>> {
        match plan.report {
            Some(_) => taint_of(blobs, &self.rec.inputs, &plan.outputs),
            None => Some(Vec::new()),
        }
    }

    /// What the run's outputs inherit, and whether egress is closed for any origin now. An origin
    /// whose switch cannot be read holds the final back; it never counts as open.
    async fn run_origins(&self, plan: &FinalPlan) -> Result<RunOrigins, Landed> {
        let taint = self.g.read_local(|m, _| self.taint(&m.blob_view(), plan));
        let Some(sources) = taint else {
            return Err(Landed::Origins);
        };
        if sources.is_empty() {
            return Ok(RunOrigins::default());
        }
        match self.node.sources_open(&sources).await {
            Ok(open) => Ok(RunOrigins {
                sources,
                closed: !open,
            }),
            Err(_) => Err(Landed::Retry),
        }
    }

    async fn propose_final(&self, plan: &FinalPlan) -> Landed {
        let (node, rec) = (self.node, self.rec);
        let app_id = &self.app.app_id;
        let Some(bundle) = self.g.read_local(|m, _| m.component_bundle()) else {
            return Landed::Retry;
        };
        // A run with no result method needs no app component.
        let prepared = if rec.result_method.is_empty() {
            None
        } else if let Ok(prepared) = node.prepared_for(&bundle).await {
            // The result method may read its organization's roles and teams.
            if !node.caught_up_for(app_id, None, None).await {
                return Landed::Behind;
            }
            Some(prepared)
        } else {
            return Landed::Retry;
        };
        let meter = node.meter(app_id, &bundle);
        let origins = match self.run_origins(plan).await {
            Ok(origins) => origins,
            Err(landed) => return landed,
        };
        let outputs: Vec<String> = (plan.outputs.iter())
            .flat_map(|o| o.segments.iter().cloned())
            .collect();
        if (node.place_segments(app_id, &outputs, PUSH_WAIT).await).is_err() {
            return Landed::Retry;
        }
        let args = finish::result_args(rec, plan, origins.closed);
        let (mut superseded, mut unfit, mut moved) = (false, false, false);
        let mut persisted = Stored::default();
        let mut pins = Vec::new();
        let mut built_id = None;
        let egress_fenced = node.egress_fenced(app_id, &bundle).await;
        let proposed = self
            .g
            .propose_led_staged(
                |stage, leadership| {
                    let (m, applied) = match stage {
                        Stage::Read(m, applied) => (m, applied),
                        Stage::Run((run, result_method)) => {
                            let result_method: String = result_method;
                            let LoggedRun {
                                state,
                                applied,
                                base_index,
                                ts_ms,
                                id_term,
                                id_seq,
                                runs,
                                compute_component,
                                egress_epoch,
                                ..
                            } = run;
                            if self.taint(&state.1, plan).as_ref() != Some(&origins.sources)
                                || !node.is_placed(app_id, &outputs)
                            {
                                moved = true;
                                return Staged::Done(Proposal::Reply(Vec::new()));
                            }
                            let blobs = state.1.clone();
                            let result_prepared = prepared.as_ref().filter(|p| {
                                p.abi
                                    .methods
                                    .get(&result_method)
                                    .is_some_and(|x| x.compute_result)
                            });
                            let mut ran = if let Some(prepared) = result_prepared {
                                let mut ran = node.run_logged(
                                    &meter,
                                    prepared,
                                    app_id,
                                    state,
                                    applied,
                                    Invocation {
                                        kind: InvocationKind::Call,
                                        method: result_method.clone(),
                                        args: args.clone(),
                                        caller: calimero_app_host::Caller::System,
                                        entry_ts_ms: ts_ms,
                                        id_term,
                                        id_seq,
                                        seed: calimero_identity::random::<32>(),
                                        timer: None,
                                        compute: None,
                                    },
                                    RunExtras {
                                        ahead: None,
                                        runs: Some(runs),
                                        compute_component,
                                        egress_epoch,
                                        egress_fenced,
                                        ..RunExtras::default()
                                    },
                                );
                                // One the node could not serve never ran.
                                if !ran.outcome.is_retryable() || ran.outcome.timed_out() {
                                    node.price(&mut ran.outcome.usage);
                                }
                                ran
                            } else if result_method.is_empty() {
                                Ran {
                                    outcome: Outcome::default(),
                                    blobs: Vec::new(),
                                    _pending: None,
                                    read_set: None,
                                    opened: Vec::new(),
                                    from: Vec::new(),
                                }
                            } else {
                                Ran {
                                    outcome: Outcome::trap(
                                        TrapKind::Fault,
                                        "the app has no such result method",
                                    ),
                                    blobs: Vec::new(),
                                    _pending: None,
                                    read_set: None,
                                    opened: Vec::new(),
                                    from: Vec::new(),
                                }
                            };
                            if ran.outcome.status == Status::Ok
                                && files_overflow(&blobs, &ran.outcome.files, &origins.sources)
                            {
                                ran.outcome = ran.outcome.denied(TOO_MANY_ORIGINS);
                                ran.blobs = Vec::new();
                            }
                            built_id = Some((id_term, id_seq));
                            let entry = FinalEntry {
                                run: rec.run.clone(),
                                attempt: plan.attempt,
                                outcome: plan.outcome,
                                report: plan.report.clone(),
                                signature: plan.signature.clone(),
                                outputs: plan.outputs.clone(),
                                // No log: a leader asks for none (an app's log lines may hold user data).
                                log: None,
                                usage: plan.usage,
                                result: ran.outcome,
                                base_index,
                                ts_ms,
                                id_term,
                                id_seq,
                                origins: origins.clone(),
                                pins: pins.clone(),
                                charged: plan.charged,
                            };
                            let built = node.logged_entry(
                                app_id,
                                ComponentCmd::ComputeFinal(Box::new(entry.clone())),
                                &ran.blobs,
                            );
                            // The result method's files could not be stored: the run still ends, without
                            // the effects of its result method.
                            let built = match built {
                                Err(e) if e.code != super::FINAL_TOO_LARGE => {
                                    let bare = FinalEntry {
                                        result: entry.result.denied(&e.message),
                                        ..entry
                                    };
                                    node.logged_entry(
                                        app_id,
                                        ComponentCmd::ComputeFinal(Box::new(bare)),
                                        &[],
                                    )
                                }
                                other => other,
                            };
                            return Staged::Done(match built {
                                Ok((bytes, stored)) => {
                                    persisted = stored;
                                    Proposal::Append(bytes)
                                }
                                Err(_) => {
                                    unfit = true;
                                    Proposal::Reply(Vec::new())
                                }
                            });
                        }
                    };
                    (superseded, unfit, moved) = (false, false, false);
                    persisted = Stored::default();
                    if m.state.bundle.as_deref() != Some(bundle.as_str()) {
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    let current = m.run_record(&rec.run).filter(|r| {
                        r.state.is_active() && r.attempts.len() == plan.attempt as usize
                    });
                    let Some(current) = current else {
                        superseded = true;
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    };
                    pins = tick_pins(node, app_id, m, &current, plan);
                    let ts_ms = node.stamp(m);
                    let head = &m.state.component.head;
                    // A job run's final draws no id: app code would see its seq jump.
                    let (id_term, id_seq) = match rec.job {
                        Some(_) => (leadership.term.saturating_add(head.id_term_base), 0),
                        None => node.next_id(self.g.id(), leadership.term, head),
                    };
                    // Noted before it is proposed: a final of this term is this node's alone.
                    node.compute
                        .ledger(app_id, &rec.run, |l| l.final_built(id_term));
                    Staged::Run((
                        LoggedRun {
                            state: (
                                m.view(),
                                m.blob_view_with_outputs(&plan.outputs, &origins.sources, ts_ms),
                            ),
                            applied,
                            base_index: m.state.last_index,
                            ts_ms,
                            id_term,
                            id_seq,
                            runs: m.runs_provider(Some(&rec.run)),
                            compute_component: m.state.component.head.compute_bundle.is_some(),
                            secrets: m.instance_secrets(),
                            egress_epoch: m.state.component.blobs.egress_epoch(),
                            unreferenced: 0,
                            event_budget: None,
                        },
                        current.result_method.clone(),
                    ))
                },
                crate::node::app_write_deadline(),
            )
            .await;
        let p = match proposed {
            Ok(p) => p,
            Err(e) => {
                node.discard_failed(app_id, std::mem::take(&mut persisted), &e);
                return Landed::Retry;
            }
        };
        if superseded {
            return Landed::Superseded;
        }
        if unfit {
            return Landed::TooLarge;
        }
        if moved {
            return Landed::Conflict;
        }
        let Ok(answer) = serde_json::from_slice::<Applied>(&p.output) else {
            return Landed::Retry;
        };
        if !p.appended {
            return Landed::Retry;
        }
        if answer.conflict {
            let _prev = node.conflicts.fetch_add(1, Ordering::Relaxed);
            node.discard(app_id, persisted);
            return Landed::Conflict;
        }
        let record = self.g.read_local(|m, _| m.run_record(&rec.run));
        let Some(record) = record.filter(|r| !r.state.is_active()) else {
            node.discard(app_id, persisted);
            return Landed::Refused;
        };
        // Another leader's final may have ended the run first.
        if record.final_.map(|f| (f.id_term, f.id_seq)) == built_id {
            node.usage
                .add_call_units(&meter, RunKind::FollowUp, persisted.call_units);
        }
        Landed::Committed
    }
}

/// How many attempts `rec` has started.
fn attempts_made(rec: &RunRecord) -> u32 {
    u32::try_from(rec.attempts.len()).unwrap_or(u32::MAX)
}

/// What a final's staged outputs hold on the replicas and in the quota.
fn stored_of(marks: &[FileMark], charged: u64) -> Stored {
    Stored {
        segments: marks.iter().flat_map(|m| m.segments.clone()).collect(),
        charged,
        outputs: true,
        ..Stored::default()
    }
}

impl Node {
    /// Logs the owner's cancel of `job` on the app's leader.
    pub(crate) async fn cancel_job(
        &self,
        app: &AppRecord,
        job: &str,
        caller: crate::types::Caller,
        sys_index: Option<u64>,
    ) -> Result<crate::app::Applied, ApiError> {
        let req = crate::node::CallRequest {
            sys_index,
            ..crate::node::CallRequest::host(
                app.app_id.clone(),
                "__job_cancel",
                json!({ "job": job }),
                caller,
            )
        };
        let a = self.call(&req).await?;
        self.kick_runs();
        Ok(a)
    }

    /// Logs a hand-over of the app on its leader: each running job of an owner other than the one
    /// the leader reads then ends, so a late command ends nothing the current owner submitted.
    pub(crate) async fn end_transferred_jobs(&self, app: &str) {
        #[cfg(feature = "testing")]
        if self
            .probes
            .hand_over_lost
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let req = crate::node::CallRequest::host(
            app.to_owned(),
            "__jobs_transferred",
            json!({}),
            crate::types::Caller::System,
        );
        match self.call(&req).await {
            Ok(_) => self.kick_runs(),
            Err(e) => warn!(
                app = %app,
                code = %e.code,
                "an app's hand-over was not logged in its jobs: one of its earlier owner's ends at \
                 its next attempt"
            ),
        }
    }

    /// The leader's side of `__job_cancel` and `__jobs_transferred`: the entry, stamped.
    pub(in crate::node) async fn component_job_cancel_cmd(
        &self,
        g: &Group<AppMachine>,
        req: &crate::node::CallRequest,
    ) -> Result<crate::app::Applied, crate::node::WriteError> {
        let too_long = |job: &str| job.len() > calimero_app_host::MAX_JOB_ID_BYTES;
        if req.args["job"].as_str().is_some_and(too_long) {
            let refused = crate::component::host_answer(0, false, calimero_app_host::NO_SUCH_JOB);
            return Ok(super::to_host_applied(refused));
        }
        let p = g
            .propose_led(
                |m, _, _| {
                    let ts_ms = self.stamp(m);
                    let cmd = if req.method == "__jobs_transferred" {
                        self.sys(|s| s.apps.records.get(&req.app_id).map(|a| a.owner.clone()))
                            .map(|owner| ComponentCmd::JobsTransferred { owner, ts_ms })
                    } else {
                        serde_json::from_value(req.args["job"].clone())
                            .map(|job| ComponentCmd::JobCancel { job, ts_ms })
                            .ok()
                    };
                    match cmd {
                        Some(mut cmd) => Proposal::Append(entry_bytes(&mut cmd).0),
                        None => Proposal::Reply(Vec::new()),
                    }
                },
                crate::node::app_write_deadline(),
            )
            .await?;
        let a: crate::component::Applied = serde_json::from_slice(&p.output)
            .map_err(|e| crate::node::WriteError::Unavailable(e.to_string()))?;
        Ok(super::to_host_applied(a))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(outcome: FinalOutcome) -> FinalPlan {
        FinalPlan {
            attempt: 1,
            outcome,
            report: None,
            signature: None,
            outputs: Vec::new(),
            usage: ReportUsage::default(),
            charged: 0,
        }
    }

    #[test]
    fn a_refused_final_is_not_proposed_again_until_the_record_changes() {
        let mut watch = Watch::new(1, 1);
        let timeout = plan(FinalOutcome::Failed {
            reason: FailedReason::Timeout,
        });
        assert!(!watch.already_refused(&timeout, false));
        watch.refused = Some((1, timeout.outcome, false));
        assert!(watch.already_refused(&timeout, false));
        assert!(
            !watch.already_refused(&timeout, true),
            "a cancel changed the record"
        );
        assert!(!watch.already_refused(&plan(FinalOutcome::Cancelled), false));
        assert!(!watch.already_refused(
            &FinalPlan {
                attempt: 2,
                ..timeout
            },
            false
        ));
    }

    #[test]
    fn a_panicking_round_still_frees_its_group_to_be_driven_again() {
        let groups = Mutex::new(HashSet::new());
        let group = GroupId::default();
        assert!(locked(&groups).insert(group));
        let round = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _driving = Driving {
                groups: &groups,
                group,
            };
            panic!("round failed");
        }));
        assert!(round.is_err());
        assert!(locked(&groups).insert(group), "the group stayed marked");
    }

    #[test]
    fn a_run_the_queue_never_granted_ends_only_after_its_limit_of_healthy_time() {
        let mut watch = Watch::new(1, 0);
        let start = Instant::now();
        let (limit, ceiling) = (Duration::from_secs(600), Duration::from_secs(60));
        watch.tick(start, true);
        assert!(!watch.waiting_too_long(limit, ceiling, 0));
        watch.tick(start + limit - Duration::from_secs(1), true);
        assert!(!watch.waiting_too_long(limit, ceiling, 0));
        watch.tick(start + limit, true);
        assert!(watch.waiting_too_long(limit, ceiling, 0));
        assert!(
            !watch.unplaced_too_long(limit, ceiling, 0),
            "the two waits are separate clocks"
        );
        // With no healthy rounds the app time alone ends it, at the limit plus the ceiling.
        let (mut watch, ms) = (Watch::new(1, 0), |d: Duration| {
            u64::try_from(d.as_millis()).unwrap()
        });
        assert!(!watch.unplaced_too_long(limit, ceiling, 5));
        assert!(!watch.unplaced_too_long(limit, ceiling, 5 + ms(limit + ceiling) - 1));
        assert!(watch.unplaced_too_long(limit, ceiling, 5 + ms(limit + ceiling)));
    }

    #[test]
    fn a_new_term_keeps_the_outputs_staged_for_the_same_attempt_and_hands_back_another_attempts() {
        let state = ComputeState::default();
        let marks = vec![FileMark {
            content_type: None,
            id: "ab".repeat(32),
            size: 3,
            sha256: calimero_log::Bytes(vec![1; 32]),
            segments: vec!["cd".repeat(32)],
        }];
        let mut old = Watch::new(1, 1);
        old.staged = Some(marks.clone());
        state.put("app", "run", old);
        let (same, orphaned) = state.take("app", "run", 2, 1);
        assert_eq!(same.staged, Some(marks.clone()));
        assert!(orphaned.is_none(), "charged once, carried over");

        let mut old = Watch::new(2, 1);
        old.staged = Some(marks.clone());
        old.charged = 1;
        state.put("app", "run", old);
        let (fresh, orphaned) = state.take("app", "run", 2, 2);
        assert!(fresh.staged.is_none());
        assert_eq!(
            orphaned,
            Some((marks, 1)),
            "another attempt's outputs are undone, with what they were charged"
        );
    }

    #[test]
    fn undoing_staged_outputs_gives_back_what_they_were_charged_not_their_size() {
        let mark = FileMark::fixture(1, 30);
        assert_eq!(
            stored_of(std::slice::from_ref(&mark), 0).charged,
            0,
            "held already"
        );
        assert_eq!(stored_of(&[mark], 12).charged, 12);
    }

    fn ended(id: (u64, u64)) -> RunRecord {
        let mut rec: RunRecord = serde_json::from_value(json!({
            "run": "r", "method": "m", "args": "", "argsHash": "", "inputs": [],
            "caps": { "fuel": 1, "memoryMib": 1, "wallSecs": 1 }, "resultMethod": "x",
            "bundle": "b", "caller": { "kind": "system" }, "owner": "o", "startTsMs": 0,
            "state": "done", "cancelRequested": false, "attempts": [], "final": null,
        }))
        .unwrap();
        rec.final_ = Some(crate::component::Final {
            attempt: 1,
            outcome: FinalOutcome::Done,
            outputs: Vec::new(),
            usage: ReportUsage {
                cpu_micros: 1,
                gib_micros: 1,
                fuel: 5,
            },
            ts_ms: 0,
            id_term: id.0,
            id_seq: id.1,
            message: String::new(),
            reported: true,
        });
        rec
    }

    #[test]
    fn only_a_final_this_node_built_is_counted_and_only_once() {
        let key = ("app".to_owned(), "r".to_owned());
        let built_in = |term: u64| {
            let state = ComputeState::default();
            state.ledger("app", "r", |l| l.final_built(term));
            state
        };
        let mine = built_in(3);
        let charge = mine.settle(&key, Some(&ended((3, 7))));
        assert_eq!((charge.usage.fuel, charge.reported), (5, true));
        assert!(mine.ledger_keys().is_empty(), "settled, then forgotten");
        assert!(mine.settle(&key, Some(&ended((3, 7)))).is_empty());
        // The same attempt and usage, ended by another leader's entry.
        assert!(built_in(3).settle(&key, Some(&ended((4, 1)))).is_empty());
        // A record that is gone owes nothing and forgets the ledger.
        let gone = built_in(3);
        assert!(gone.settle(&key, None).is_empty());
        assert!(gone.ledger_keys().is_empty());
    }

    #[test]
    fn only_rounds_with_a_system_read_count_as_healthy_time() {
        let mut watch = Watch::new(1, 1);
        let start = Instant::now();
        let secs = Duration::from_secs;
        watch.tick(start, true);
        watch.tick(start + secs(2), true);
        assert_eq!(watch.healthy, secs(2));
        // An outage and the round that ends it add nothing.
        watch.tick(start + secs(4), false);
        watch.tick(start + secs(500), false);
        watch.tick(start + secs(502), true);
        assert_eq!(watch.healthy, secs(2));
        watch.tick(start + secs(504), true);
        assert_eq!(watch.healthy, secs(4));
        assert!(!watch.silent_for(secs(5), start));
        assert!(watch.silent_for(secs(4), start));
        watch.saw();
        assert!(!watch.silent_for(secs(1), start));
        // An outage is forgiven only up to the cap.
        let cap = QUEUED_RUN_TIMEOUT;
        assert_eq!(watch.outage(watch.born + secs(30), cap), secs(26));
        assert_eq!(watch.outage(watch.born + cap * 3, cap), cap);
    }

    #[test]
    fn the_lost_and_cancel_clocks_end_in_wall_time_without_healthy_rounds() {
        let mut watch = Watch::new(1, 1);
        let at = watch.born;
        let limit = Duration::from_secs(20);
        let late = at + limit * WALL_FALLBACK_FACTOR;
        assert!(!watch.silent_for(limit, late - Duration::from_secs(1)));
        assert!(watch.silent_for(limit, late));
        assert!(!watch.cancel_overdue(limit, at));
        assert!(!watch.cancel_overdue(limit, late - Duration::from_secs(1)));
        assert!(watch.cancel_overdue(limit, late));
    }

    /// `run_json` as it was before its answer was typed: the oracle
    /// `a_run_answers_the_bytes_it_did_before` holds the typed one to.
    fn run_json_before(
        rec: &RunRecord,
        progress: Option<(u8, String)>,
        queue: Option<Value>,
        files: bool,
    ) -> Value {
        let marks = |outputs: &[FileMark]| -> Vec<Value> {
            outputs
                .iter()
                .map(|o| {
                    if files {
                        json!({ "id": o.id, "size": o.size, "sha256": hex::encode(&o.sha256.0) })
                    } else {
                        json!({ "id": o.id })
                    }
                })
                .collect()
        };
        let inputs: Vec<Value> = rec
            .inputs
            .iter()
            .map(|i| {
                if files {
                    json!(i)
                } else {
                    json!({ "id": i.id })
                }
            })
            .collect();
        let mut out = json!({
            "run": rec.run,
            "method": rec.method,
            "state": rec.state,
            "cancelRequested": rec.cancel_requested,
            "startTsMs": rec.start_ts_ms,
            "caps": rec.caps,
            "inputs": inputs,
            "attempts": rec.attempts.iter().map(|a| json!({
                "attempt": a.attempt,
                "node": a.node,
                "tsMs": a.ts_ms,
            })).collect::<Vec<_>>(),
            "final": rec.final_.as_ref().map(|f| json!({
                "attempt": f.attempt,
                "outcome": f.outcome,
                "outputs": marks(&f.outputs),
                "usage": f.usage,
                "tsMs": f.ts_ms,
                "message": (files && !f.message.is_empty()).then_some(&f.message),
            })),
            "progress": progress
                .filter(|_| files)
                .map(|(percent, step)| json!({ "percent": percent, "step": step })),
        });
        if let Some(queue) = queue.filter(|_| files && rec.state == RunState::Queued) {
            out["queue"] = queue;
        }
        if files {
            // A run keeps no log (an app's log lines may hold user data); one an earlier release
            // kept (`rec.log`) is answered to no one.
            out["logs"] = json!([]);
        }
        out
    }

    /// The typed run view writes the bytes the `json!` it replaced wrote, key order included,
    /// for a queued run with inputs and a queue, and an ended one with outputs and a message,
    /// each to a caller who may list the files and one who may not.
    #[test]
    fn a_run_answers_the_bytes_it_did_before() {
        let mut queued = ended((1, 1));
        queued.state = RunState::Queued;
        queued.final_ = None;
        queued.inputs = vec![crate::component::RunInputRef {
            id: "a".repeat(64),
            size: 10,
            sha256: "b".repeat(64),
        }];
        let mut done = ended((2, 3));
        done.attempts = vec![serde_json::from_value(json!({
            "attempt": 1, "node": 4, "jobKey": "c".repeat(64),
            "assignmentDigest": "d".repeat(64), "tsMs": 9
        }))
        .unwrap()];
        if let Some(f) = done.final_.as_mut() {
            f.message = "Denied: no".into();
            f.outputs = vec![serde_json::from_value(json!({
                "id": "e".repeat(64), "size": 3, "sha256": "AAAA",
                "wrappedKey": "AAAA", "segments": ["f".repeat(64)]
            }))
            .unwrap()];
        }
        let queue = Some(json!({ "state": "waiting", "capacity": 2, "pool": "default" }));
        let progress = Some((40, "hashing".to_owned()));
        for rec in [&queued, &done] {
            for files in [true, false] {
                let typed = run_json(rec, progress.clone(), queue.clone(), files);
                let before = run_json_before(rec, progress.clone(), queue.clone(), files);
                assert_eq!(
                    serde_json::to_string(&typed).unwrap(),
                    serde_json::to_string(&before).unwrap()
                );
            }
        }
    }

    #[test]
    fn a_jobs_run_names_no_file_message_or_progress_to_anyone() {
        let mut rec = ended((1, 1));
        rec.job = Some("j1".into());
        rec.inputs = vec![crate::component::RunInputRef {
            id: "a".repeat(64),
            size: 10,
            sha256: "b".repeat(64),
        }];
        if let Some(f) = rec.final_.as_mut() {
            f.message = "rows: 12".into();
            f.outputs = vec![crate::component::FileMark::fixture(3, 10)];
        }
        let progress = Some((40, "step a".to_owned()));
        for files in [true, false] {
            let seen = json!(run_json(&rec, progress.clone(), None, files));
            assert_eq!(seen["inputs"], json!([]), "{seen}");
            assert_eq!(seen["final"]["outputs"], json!([]), "{seen}");
            assert!(seen["final"]["message"].is_null(), "{seen}");
            assert!(seen["progress"].is_null(), "{seen}");
        }
        rec.job = None;
        let open = json!(run_json(&rec, progress, None, true));
        assert_eq!(open["final"]["message"], json!("rows: 12"), "{open}");
    }

    #[test]
    fn progress_and_the_failure_text_are_shown_only_to_those_who_list_files() {
        let mut rec = ended((1, 1));
        if let Some(f) = rec.final_.as_mut() {
            f.message = "Denied: no".into();
        }
        let progress = Some((40, "hashing".to_owned()));
        let seen = json!(run_json(&rec, progress.clone(), None, true));
        assert_eq!(
            seen["progress"],
            json!({ "percent": 40, "step": "hashing" })
        );
        assert_eq!(seen["final"]["message"], json!("Denied: no"));
        let hidden = json!(run_json(&rec, progress, None, false));
        assert!(hidden["progress"].is_null(), "{hidden}");
        assert!(hidden["final"]["message"].is_null(), "{hidden}");
    }

    #[test]
    fn a_pool_without_a_job_node_is_warned_about_once_after_its_limit_of_healthy_time() {
        let mut watch = Watch::new(1, 0);
        let (start, limit) = (Instant::now(), Duration::from_secs(60));
        watch.tick(start, true);
        assert!(!watch.no_capacity_too_long(true, limit));
        watch.tick(start + limit - Duration::from_secs(1), true);
        assert!(!watch.no_capacity_too_long(true, limit));
        watch.tick(start + limit, true);
        assert!(watch.no_capacity_too_long(true, limit));
        watch.tick(start + limit * 2, true);
        assert!(!watch.no_capacity_too_long(true, limit), "once per run");
    }

    #[test]
    fn a_wait_that_stops_being_for_capacity_restarts_the_warning_clock() {
        let mut watch = Watch::new(1, 0);
        let (start, limit) = (Instant::now(), Duration::from_secs(60));
        watch.tick(start, true);
        assert!(!watch.no_capacity_too_long(true, limit));
        watch.tick(start + limit, true);
        assert!(!watch.no_capacity_too_long(false, limit));
        assert!(
            !watch.no_capacity_too_long(true, limit),
            "the clock began again"
        );
        watch.tick(start + limit * 2, true);
        assert!(watch.no_capacity_too_long(true, limit));
    }

    #[test]
    fn a_held_report_serves_only_its_own_attempt() {
        let mut watch = Watch::new(1, 2);
        let report = Report {
            app: "a".into(),
            run: "r".into(),
            attempt: 1,
            status: ReportStatus::Done,
            reason: None,
            message: String::new(),
            result: Vec::new(),
            outputs: Vec::new(),
            log: None,
            usage: ReportUsage::default(),
        };
        watch.held = Some((1, report, "sig".into()));
        assert!(watch.held_for(1).is_some());
        assert!(watch.held_for(2).is_none());
    }

    #[test]
    fn a_group_being_driven_is_not_swept() {
        let state = ComputeState::default();
        assert!(!state.is_stepping("a", "1"));
        let _new = locked(&state.stepping).insert(("a".into(), "1".into()));
        assert!(state.is_stepping("a", "1"));
        assert!(!state.is_stepping("a", "2"));
        assert!(!state.is_stepping("b", "1"));
    }

    #[test]
    fn path_segments_are_percent_encoded() {
        assert_eq!(run_path("a b", "r/1", 2), "a%20b/r%2F1/2");
    }
}
