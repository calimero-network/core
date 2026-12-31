//! The node's component executor: running `calimero:app` components (the v2 SDK)
//! on wasmtime through the host core, for the apps whose bundle is a component.
//!
//! Everything an app does besides running its code (routing, the API, the system
//! group, sessions, packages, presence, receipts, upgrades' authority) is the
//! node's. What is here: preparing components
//! (single-flight per bundle), the ABI gate, unique ids (the leader's term, its run
//! counter and the position in the run), app time (this host's clock plus a shared
//! offset, never decreasing from one entry to the next), timer ticks, and the calls,
//! views, `init` and code-only upgrades of a component app.
//! Spec: [Execution](https://calimero-network.github.io/core/protocol/execution/)
//!
//! Where pipelining, batching or per-key concurrency would touch this path: every builder below takes `base_index` from
//! `AppState::last_index` (the app's last entry) and every `apply` compares it
//! with the same field (`AppMachine::apply_component_outcome`); a `base_seq` per
//! key or per batch replaces both ends at once. `Node::next_id` runs inside the
//! builder, one id pair per run, so a batch keeps one pair per run it carries.

mod compute;
mod files;
mod uploads;

#[cfg(feature = "testing")]
pub use self::compute::ComputeLimits;
#[cfg(not(feature = "testing"))]
pub(super) use self::compute::ComputeLimits;
pub(super) use self::compute::ComputeState;
pub use self::compute::JOB_POLL;
#[cfg(test)]
pub(crate) use self::compute::{RunFileView, RunList, RunView};
pub(crate) use self::compute::{JOB_RECEIPT_VIEW, RUN_VIEW};
pub(crate) use self::files::valid_uploader;
#[cfg(feature = "testing")]
pub(super) use self::files::Probes;
pub use self::files::VoterSets;
pub(super) use self::files::{readable_voters, LateReplicas, Placed};
pub(super) use self::files::{MAX_OPEN_FILE_BYTES, MAX_PENDING_FILE_BYTES, MAX_PUSH_BYTES};
pub use self::uploads::BodyHold;
pub(crate) use self::uploads::{bytes_unavailable, UploadOp, Uploads};
#[cfg(test)]
#[cfg(test)]
pub(crate) use self::{files::files_unavailable, uploads::refusal as upload_refusal};

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_app_host::{
    Budget, Engine as _, HostCore, Invocation, InvocationKind, MethodKind, Prepared, Runs,
    TimerCtx, TrapKind,
};
use calimero_log::{Basis, Group, GroupId, Proposal, Stage, Staged, WriteError};
use calimero_outbound::NoEgress;
use serde_json::{json, Value};
use tracing::debug;

use self::files::{blobs_of, stored_of_blobs, Blob, NodeFiles, PendingBytes, Stored};
use super::engines::Flight;
use super::{has_copy, status_of, CallRequest, Node, ViewAnswer, ViewRequest};
use crate::api::{Reach, FEATURE_NOT_ACTIVE};
use crate::app::{AppMachine, Status};
use crate::component::action::{attempt_end, retry_after_ms, ActionRecord, Admit, RunKey};
use crate::component::blobs::{
    sources_overflow, Blobs, COLLECT_BATCH, MAX_COMPONENT_BLOBS, MAX_REF_SOURCES,
    MAX_UNREFERENCED_PER_SOURCE,
};
use crate::component::job_deliveries::{settle, Backoff, Settled, FILE_GONE, NO_DELIVERY_METHOD};
use crate::component::jobs::JobChange;
use crate::component::xcall::{
    backoff_ms, delivery_refs, share_budget, Outgoing, XcallFrom, DELEGATION_REQUIRED,
    DELIVER_BATCH, XCALL_WINDOW_MS,
};
use crate::component::{
    parse_hex32, utc_day, Applied, CallBody, CallEntry, ComponentCmd, DayUsage, Egressed, FileMark,
    Outcome, RunUsage, Spent, SysDirectory, TickEntry, UsageBook,
};
use crate::error::ApiError;
use crate::metrics::CallPhase;
use crate::system::cluster_version::Feature;
use crate::system::Declaration;
use crate::types::{now_ms, AppRecord, Caller, Executor, RestorePointFile};
use crate::usage::{Kind as RunKind, Meter};

/// App time: this host's clock plus a shared offset. It stamps a
/// component's entries and timer slots, nothing else; sessions, tokens and
/// challenges use `types::now_ms`/`now_secs`, and Raft timers use `Instant`.
/// See [Time and randomness](https://calimero-network.github.io/core/protocol/execution/#time-and-randomness).
#[derive(Clone, Debug, Default)]
pub struct Clock {
    offset_ms: Arc<AtomicI64>,
}

impl Clock {
    #[must_use]
    pub fn new(offset_ms: i64) -> Self {
        Self {
            offset_ms: Arc::new(AtomicI64::new(offset_ms)),
        }
    }

    /// Milliseconds since the epoch, on app time.
    #[must_use]
    pub fn now_ms(&self) -> u64 {
        let host = i64::try_from(now_ms()).unwrap_or(i64::MAX);
        let at = host.saturating_add(self.offset_ms.load(Ordering::Relaxed));
        u64::try_from(at).unwrap_or(0)
    }

    /// Moves app time by `ms` (negative: back).
    pub fn advance(&self, ms: i64) {
        let _prev = self.offset_ms.fetch_add(ms, Ordering::Relaxed);
    }
}

/// The error of a call whose caller no longer reaches the app (answered `404`).
pub const NOT_REACHED: &str = "no such app";

/// The code of a component the engine refuses.
pub const BAD_BUNDLE: &str = "BAD_BUNDLE";
/// The code of an upgrade refused because an active compute run still needs a result method the target lacks.
pub const RUN_NEEDS_RESULT_METHOD: &str = "RunNeedsResultMethod";

/// The largest call or `init` arguments a component runs: well under
/// `MAX_ENTRY_BYTES`, so the entry that logs a refused run always fits. Defined once in
/// `calimero_primitives::limits`, which clients import
/// ([Limits](https://calimero-network.github.io/core/protocol/limits/)).
pub use calimero_primitives::limits::MAX_ARGS_BYTES;

/// How often an app group's leader looks for due timer ticks
/// ([Timers](https://calimero-network.github.io/core/protocol/execution/#timers)).
pub const TIMER_POLL: Duration = Duration::from_millis(100);
/// What caps a run attempted on an async worker.
#[derive(Clone, Copy, Debug)]
pub struct AttemptLimits {
    /// 0.7 to 1.5 ms of plain guest code on a server's processor.
    pub fuel: u64,
    /// How long it may go on making host calls.
    pub host_calls: Duration,
    /// The clock on its guest code, for what fuel undercounts: two epoch ticks, so a run the
    /// system paused is not cut at the first.
    pub clock: Duration,
    /// One that held its worker this long counts as cut, even if it finished.
    pub long: Duration,
}

impl Default for AttemptLimits {
    fn default() -> Self {
        Self {
            fuel: 10_000_000,
            host_calls: Duration::from_millis(1),
            clock: Duration::from_millis(20),
            long: Duration::from_millis(4),
        }
    }
}

/// How often a node asks every peer, at once, what the apps it replicates used today,
/// for the cap on a developer's daily fuel (`max_fuel_per_developer_per_day`). The cap
/// reads that answer and never asks a peer during a call, so it is approximate by at
/// most this long: a developer can run past its cap for one interval. 5 s keeps that
/// overshoot a small part of a daily cap and costs each node one small request per
/// peer per interval, however many apps there are. The refresh runs only while a cap
/// is set.
pub const USAGE_REFRESH: Duration = Duration::from_secs(5);

/// What each peer's replicas said its apps used on `day` ([`Node::refresh_usage`]).
/// A peer that does not answer keeps its last figures, and so does an app its answer leaves out,
/// as that of a replica that installs a snapshot; a new day starts empty.
#[derive(Debug, Default)]
pub struct PeerUsage {
    day: u64,
    peers: HashMap<u64, HashMap<String, DayUsage>>,
}

impl PeerUsage {
    /// The largest figure any peer reported for `app` on `day` (replicas that lag
    /// report less; usage only grows within a day).
    fn of(&self, app: &str, day: u64) -> DayUsage {
        if self.day != day {
            return DayUsage::default();
        }
        self.peers
            .values()
            .filter_map(|apps| apps.get(app))
            .copied()
            .max_by_key(|u| u.fuel)
            .unwrap_or_default()
    }
}

/// `413 ARGS_TOO_LARGE`: arguments over [`MAX_ARGS_BYTES`], refused before running.
#[must_use]
pub fn args_too_large() -> ApiError {
    ApiError::new(
        413,
        "ARGS_TOO_LARGE",
        &format!("arguments are limited to {MAX_ARGS_BYTES} bytes"),
    )
}

/// `503 TIMEOUT`: the run hit its deadline; not logged, the key not spent
/// ([One run](https://calimero-network.github.io/core/protocol/execution/#one-run)).
#[must_use]
pub fn timeout_error() -> ApiError {
    ApiError::new(
        503,
        "TIMEOUT",
        "the run hit its deadline; retry with the same key",
    )
    .with_details(json!({ "retryAfter": 1 }))
}

/// A refusal the host makes for the app, before running it (`422 APP_ERROR`).
#[must_use]
pub fn app_refusal(code: &str) -> ApiError {
    ApiError::new(422, "APP_ERROR", "the app refused the call")
        .with_details(json!({ "code": code, "fields": {} }))
}

/// A run whose entry the log refused as too large: a node bug (the host-denied
/// replacement always fits), never retried.
fn entry_refused(e: &WriteError) -> ApiError {
    ApiError::internal(&format!("the log refused the entry: {e}"))
}

/// A method's JSON arguments as the guest takes them (`null`: none).
#[must_use]
pub fn args_bytes(args: &Value) -> Vec<u8> {
    if args.is_null() {
        Vec::new()
    } else {
        // `Value`'s `Display` is its compact JSON and cannot fail.
        args.to_string().into_bytes()
    }
}

/// The length of [`args_bytes`] without building it: a view or call over
/// [`MAX_ARGS_BYTES`] is refused without copying its arguments again.
#[must_use]
pub fn args_len(args: &Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    if args.is_null() {
        return 0;
    }
    let mut n = Count(0);
    // Writing a `Value` to a writer that never fails cannot fail.
    let _ = serde_json::to_writer(&mut n, args);
    n.0
}

/// Why a run on this replica did not happen: the log's answer, or a refusal the
/// replica made before running (its own checks, against its own state). Both
/// executors' local calls answer with it.
pub(super) enum LocalError {
    Write(WriteError),
    Refused(ApiError),
}

impl std::fmt::Display for LocalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Write(e) => e.fmt(f),
            Self::Refused(e) => e.fmt(f),
        }
    }
}

impl From<WriteError> for LocalError {
    fn from(e: WriteError) -> Self {
        Self::Write(e)
    }
}

/// The key the compiled-component cache authenticates its artifacts with, so the node
/// loads only a precompiled artifact it wrote itself: HMAC of K_r over a fixed label,
/// so it changes with the storage key and nothing else.
#[must_use]
pub fn component_cache_key(storage_key: &[u8; 32]) -> [u8; 32] {
    crate::backup::tag(storage_key, "calimero.components.v1")
}

/// The latest slot of a timer with interval `every`, installed at `install_ms`,
/// that is due at `now_ms`: `install_ms + k · every` for the largest `k ≥ 1` not
/// after `now_ms`. Missed slots collapse into this one.
#[must_use]
pub fn due_slot(install_ms: u64, every: Duration, now_ms: u64) -> Option<u64> {
    let every = u64::try_from(every.as_millis()).ok().filter(|e| *e > 0)?;
    let k = now_ms.checked_sub(install_ms)? / every;
    (k >= 1).then(|| install_ms + k * every)
}

/// The stored action keeps no session, so every action is judged with origins, as a page is.
const ACTION_REACH: Reach = Reach {
    site: None,
    page: true,
};

/// The wall clock `method` declares as an action, `None` if the release has no such action.
fn action_wall_secs(prepared: &Prepared, method: &str) -> Option<u32> {
    match prepared.abi.methods.get(method)?.kind {
        MethodKind::Action { wall_secs } => Some(wall_secs),
        _ => None,
    }
}

/// Why the leader refuses a job delivery's call: no longer pending, or not what its row makes.
fn delivery_refusal(m: &AppMachine, req: &CallRequest) -> Option<ApiError> {
    let from = req.delivery.as_ref()?;
    let Some((args, copy)) = m.delivery_call(from) else {
        return Some(ApiError::conflict("the delivery is not pending"));
    };
    let refs: Vec<CallBody> = copy.into_iter().collect();
    let exact = req.args == args && req.refs == refs && req.xcall.is_none() && req.body.is_none();
    (!exact).then(|| ApiError::bad_request("BAD_BODY", "not the delivery's call"))
}

/// The ABI checks of [`Node::abi_gate`] against `prepared`, the bundle that runs.
#[allow(
    clippy::too_many_arguments,
    reason = "each flag is one fact of the invocation the checks read; the call sites name them"
)]
fn abi_check(
    prepared: &Prepared,
    method: &str,
    caller: &Caller,
    view: bool,
    consented: bool,
    from_action: bool,
    public_view: bool,
    delivery: bool,
) -> Result<(), ApiError> {
    if super::reserved_method(method) {
        return Err(app_refusal("UnknownMethod"));
    }
    let Some(m) = prepared.abi.methods.get(method) else {
        return Err(app_refusal("UnknownMethod"));
    };
    // A job delivery method runs only for the node's delivery, as the system's call, and a
    // delivery runs no other method.
    if m.job_delivery != delivery
        || delivery && (!matches!(caller, Caller::System) || view || from_action)
    {
        return Err(app_refusal("WrongKind"));
    }
    if delivery {
        return Ok(());
    }
    // A call of an action starts it (logged as started, run later by the leader's action
    // runner); an action never runs as a view, nor is it started by an action, an xcall
    // or the system.
    let starts_action = matches!(m.kind, MethodKind::Action { .. })
        && !view
        && !from_action
        && matches!(caller, Caller::Account { .. } | Caller::ApiKey { .. });
    if (!matches!(m.kind, MethodKind::Call | MethodKind::View) && !starts_action)
        || m.compute_result
    {
        return Err(app_refusal("WrongKind"));
    }
    // `allow(action)`: only the app's own actions call it, never a client directly.
    if m.action_only && !from_action {
        return Err(app_refusal("Forbidden"));
    }
    if view && m.confirm {
        return Err(app_refusal("ConfirmNotAView"));
    }
    if view && m.kind != MethodKind::View {
        return Err(app_refusal("NotAView"));
    }
    // The public route reaches only a `publicView`, as the anonymous caller.
    if public_view && !(view && m.public_view && matches!(caller, Caller::Public)) {
        return Err(app_refusal("Forbidden"));
    }
    match caller {
        Caller::Public if !m.public && !public_view => {
            Err(ApiError::unauthenticated("sign in to call this method"))
        }
        // A visitor through a public link reaches only `#[app::public]` methods.
        Caller::Visitor { .. } if !m.public => Err(ApiError::forbidden(
            "a visitor through a public link calls only the app's public methods",
        )),
        Caller::System if !m.allow_system => Err(app_refusal("Forbidden")),
        // A delivered xcall reaches only a method that allows its source.
        Caller::App { app } if !m.allows_app(app) => Err(app_refusal("Forbidden")),
        _ if m.confirm && !view && !consented => Err(app_refusal("ConfirmRequired")),
        _ => Ok(()),
    }
}

/// Why the leader refuses a forwarded byte body: its method takes none in the release it runs,
/// or the mark is not a file's.
fn body_refusal(prepared: &Prepared, method: &str, body: &CallBody) -> Option<ApiError> {
    let takes = prepared
        .abi
        .methods
        .get(method)
        .is_some_and(|m| m.accepts_body);
    if !takes {
        return Some(ApiError::bad_request(
            "NO_BODY_EXPECTED",
            "this method takes no request body",
        ));
    }
    body.mark
        .segment_hashes()
        .is_none()
        .then(|| ApiError::bad_request("BAD_BODY", "the body's mark is not a file's"))
}

/// The hash of the byte body `req` carries, hex.
pub(crate) fn body_hash(req: &CallRequest) -> Option<String> {
    req.body.as_ref().map(|b| hex::encode(&b.mark.sha256.0))
}

/// `409 IDEMPOTENCY_KEY_REUSED`: an idempotency key that was spent on another method or other
/// arguments. Answering the earlier call's answer would tell the client its call ran when it
/// never did.
pub(crate) fn key_reused() -> ApiError {
    ApiError::new(
        409,
        "IDEMPOTENCY_KEY_REUSED",
        "this idempotency key was used for another call (another method or other arguments): send a new key",
    )
}

/// Whether a retry may answer what `spent` recorded: the same byte body and the same call.
pub(crate) fn may_replay(
    spent: &crate::component::Spent,
    body_hash: Option<&str>,
    method: &str,
    args: &Value,
) -> Result<(), ApiError> {
    if spent.body_hash.as_deref() != body_hash {
        return Err(key_body_mismatch());
    }
    if spent
        .call_hash
        .as_deref()
        .is_some_and(|h| h != crate::component::call_hash(method, args))
    {
        return Err(key_reused());
    }
    Ok(())
}

/// `409 KEY_BODY_MISMATCH`: an idempotency key that was spent on another body, or on none.
pub(crate) fn key_body_mismatch() -> ApiError {
    ApiError::new(
        409,
        "KEY_BODY_MISMATCH",
        "this idempotency key was used with another body: send a new key",
    )
}

/// The code of a final entry that is over the log's cap even without its result method's outcome.
pub const FINAL_TOO_LARGE: &str = "FINAL_TOO_LARGE";

/// `FINAL_TOO_LARGE`: nothing can be logged for the run's end; the leader ends it `Failed{tooLarge}`.
#[must_use]
pub fn final_too_large() -> ApiError {
    ApiError::new(
        500,
        FINAL_TOO_LARGE,
        "the run's final entry is over the log's cap",
    )
}

/// The entry as bytes, and whether it was replaced: one over `MAX_ENTRY_BYTES` becomes the same
/// call trapped `HostDenied`; a final loses only its result method's outcome. See
/// [Limits](https://calimero-network.github.io/core/protocol/limits/#execution-limits).
fn entry_bytes(cmd: &mut ComponentCmd) -> (Vec<u8>, bool) {
    let bytes = crate::component::encode_entry(cmd);
    if bytes.len() <= calimero_log::MAX_ENTRY_BYTES {
        return (bytes, false);
    }
    const DENIED: &str = "entry too large";
    match cmd {
        ComponentCmd::Call(entry) => {
            entry.outcome = entry.outcome.denied(DENIED);
            entry.egressed = None;
            entry.opened = None;
            entry.body = None;
            entry.received.clear();
        }
        ComponentCmd::Tick(entry) => entry.outcome = entry.outcome.denied(DENIED),
        ComponentCmd::Init { outcome, .. } => **outcome = outcome.denied(DENIED),
        ComponentCmd::ComputeFinal(entry) => entry.result = entry.result.denied(DENIED),
        ComponentCmd::Upgrade { .. }
        | ComponentCmd::ComputeAttempt(_)
        | ComponentCmd::SecretSet { .. }
        | ComponentCmd::SecretClear { .. }
        | ComponentCmd::BlobsCollected { .. }
        | ComponentCmd::Sweep { .. }
        | ComponentCmd::File { .. }
        | ComponentCmd::BytesEgress { .. }
        | ComponentCmd::Egressed { .. }
        | ComponentCmd::Exported { .. }
        | ComponentCmd::Barrier
        | ComponentCmd::Restored { .. }
        | ComponentCmd::XcallDone { .. }
        | ComponentCmd::JobDeliveryDone { .. }
        | ComponentCmd::JobCancel { .. }
        | ComponentCmd::JobsTransferred { .. }
        | ComponentCmd::ActionEnd { .. }
        | ComponentCmd::UnloggedRun { .. } => {}
    }
    (crate::component::encode_entry(cmd), true)
}

/// Why the leader refuses a call whose egress row `apply` would not keep.
fn call_row_refusal(row: &Egressed, caller: &Caller) -> Option<ApiError> {
    let by = crate::api::named(caller);
    (!crate::component::stream_row_fits(&row.refs, &by)).then(|| {
        ApiError::bad_request(
            "EGRESS_NOT_LOGGABLE",
            "this call's file egress cannot be logged",
        )
    })
}

/// Whether an applied entry recorded none of the blobs it stored: it conflicted, or apply
/// refused it (an entry's outcome that carries blobs is `Ok`).
fn recorded_nothing(a: &Applied) -> bool {
    a.conflict || a.status != Status::Ok
}

/// The outcome of `cmd` whose files its entry stores and charges: a final's outputs were stored
/// and charged by the leader before it took the proposal lock, so only its result method's count.
fn stored_outcome(cmd: &ComponentCmd) -> Option<&Outcome> {
    match cmd {
        ComponentCmd::ComputeFinal(entry) => Some(&entry.result),
        ComponentCmd::Call(entry) => Some(&entry.outcome),
        ComponentCmd::Tick(entry) => Some(&entry.outcome),
        ComponentCmd::Init { outcome, .. } => Some(outcome),
        _ => None,
    }
}

/// The marks `cmd` records beyond its run's own files, the byte body and the refs a delivery
/// received: stored before the entry, so they are charged with it.
fn entry_held(cmd: &ComponentCmd) -> Vec<&FileMark> {
    match cmd {
        ComponentCmd::Call(entry) => (entry.body.iter().chain(&entry.received))
            .filter(|b| !b.known)
            .map(|b| &b.mark)
            .collect(),
        _ => Vec::new(),
    }
}

/// The answer of a call that logged nothing and is to be tried again.
fn run_again(applied: u64) -> Proposal {
    let again = Applied {
        conflict: true,
        ..Applied::unlogged(applied, Outcome::default())
    };
    Proposal::Reply(crate::app::applied_bytes(again.index, &again))
}

/// The segments of `bodies` that no file of the app lists yet.
fn unlisted<'b>(
    g: &Group<AppMachine>,
    bodies: impl IntoIterator<Item = &'b CallBody>,
) -> Vec<String> {
    let mut segments = bodies.into_iter().flat_map(|b| &b.mark.segments).peekable();
    // A call without files does not wait for an apply to let the state go.
    if segments.peek().is_none() {
        return Vec::new();
    }
    g.read_local(|m, _| {
        segments
            .filter(|hash| !m.holds_segment(hash))
            .cloned()
            .collect()
    })
}

/// The segment hashes of the files `cmd` marks.
fn marked_segments(cmd: &ComponentCmd) -> Vec<&str> {
    stored_outcome(cmd).map_or_else(Vec::new, |o| {
        (o.files.iter())
            .flat_map(|f| f.segments.iter().map(String::as_str))
            .collect()
    })
}

/// The blobs of `all` that are not in `kept`.
fn unmarked(kept: &[Blob], all: &[Blob]) -> Vec<Blob> {
    (all.iter())
        .filter(|b| !kept.iter().any(|k| k.id == b.id))
        .cloned()
        .collect()
}

/// The plaintext bytes `cmd` charges: its new files, its byte body and the copies of the job it
/// submits; none when they overflow a `u64`.
fn new_file_bytes(cmd: &ComponentCmd) -> Option<u64> {
    let Some(outcome) = stored_outcome(cmd) else {
        return Some(0);
    };
    let held = entry_held(cmd).into_iter().map(|m| m.size);
    let copies = (outcome.job_changes.iter()).map(|c| match c {
        JobChange::Submit { charged, .. } => *charged,
        JobChange::Resume { .. } | JobChange::Cancel { .. } | JobChange::Release { .. } => 0,
    });
    // A joined file's bytes were charged as its parts.
    let joined = |f: &FileMark| outcome.joins.iter().any(|j| j.id == f.id);
    (outcome
        .files
        .iter()
        .filter(|f| !joined(f))
        .map(|f| f.size)
        .chain(held)
        .chain(copies))
    .try_fold(0u64, u64::checked_add)
}

/// The blobs of `blobs` that `cmd` marks: a replaced entry marks fewer than the run made.
fn marked_blobs(cmd: &ComponentCmd, blobs: &[Blob]) -> Vec<Blob> {
    let segments = marked_segments(cmd);
    blobs
        .iter()
        .filter(|b| segments.contains(&b.id.as_str()))
        .cloned()
        .collect()
}

/// Whether a call's outcome changes anything a read-only member may not: keys, events,
/// files, the xcalls it sends and actions it starts (each a later write), and the
/// compute runs it starts or cancels and the jobs it submits (they spend the org's run quota).
fn writes(outcome: &Outcome) -> bool {
    !outcome.diff.is_empty()
        || !outcome.events.is_empty()
        || !outcome.files.is_empty()
        || !outcome.xcalls.is_empty()
        || !outcome.actions.is_empty()
        || moves_runs(outcome)
}

/// Whether a call's outcome starts or cancels a compute run, or submits a job.
fn moves_runs(outcome: &Outcome) -> bool {
    !outcome.compute_starts.is_empty()
        || !outcome.compute_cancels.is_empty()
        || !outcome.job_changes.is_empty()
}

/// The files a run opened with `bytes.open` (hex id and size), each once.
pub(crate) type OpenedFiles = Vec<(String, u64)>;

/// What a call's run opened, and whether its entry carries the egress row for it.
#[derive(Default)]
pub(crate) struct Opened {
    /// The previous release's `opened`: the files, sent only when the run opened any.
    pub files: Option<OpenedFiles>,
    pub from: Option<Vec<String>>, // the apps the files came from; none when it opened no file
    pub logged: bool,
    /// The answer's egress was gated and logged by this release's rules; false for an answer
    /// from a leader on the previous release and for a record written before they applied.
    pub judged: bool,
}

impl Opened {
    /// What a saved answer says of its run's files: judged only when its entry was written under the logged version that records them.
    pub(crate) fn of_record(spent: &Spent) -> Self {
        Self {
            judged: spent.judged,
            from: spent.opened.clone(),
            logged: spent.logged,
            files: None,
        }
    }

    /// A call that opened nothing under this release's rules.
    fn fresh() -> Self {
        Self {
            judged: true,
            ..Self::default()
        }
    }
}

/// Refuses a call whose entry would carry an egress row before the logged cluster version brings
/// rows, whether or not the gate ran: a replica that does not know the row would drop it.
fn require_row_logged(egressed: bool, rows_on: bool) -> Result<(), ApiError> {
    if egressed && !rows_on {
        return Err(ApiError::new(
            409,
            FEATURE_NOT_ACTIVE,
            "the cluster version does not yet log the files a call opens",
        ));
    }
    Ok(())
}

/// The entry shapes the cluster version lets a call carry ([`Node::call_entry_gates`]).
struct EntryGates {
    rows_on: bool,
    page_key: bool,
    ring_events: bool,
}

/// What `internal/call` answers: the applied call, and under `opened` the files its run opened
/// (the previous release's shape), `openedFrom` the apps they came from, `rowLogged` whether its
/// entry carries their row and `egressJudged` whether this release's rules judged the answer.
pub(super) fn applied_json(a: &Applied, opened: &Opened) -> Result<Value, ApiError> {
    let mut v = serde_json::to_value(a).map_err(|e| ApiError::internal(&e.to_string()))?;
    if let Some(map) = v.as_object_mut() {
        if let Some(files) = opened.files.as_ref().filter(|f| !f.is_empty()) {
            let _prev = map.insert("opened".to_owned(), json!(files));
        }
        if let Some(from) = &opened.from {
            let _prev = map.insert("openedFrom".to_owned(), json!(from));
            let _prev = map.insert("rowLogged".to_owned(), json!(opened.logged));
        }
        let _prev = map.insert("egressJudged".to_owned(), json!(opened.judged));
    }
    Ok(v)
}

/// [`applied_json`] read back; an answer of the previous release has `opened` only.
fn applied_with_opened(mut v: Value) -> Result<(Applied, Opened), ApiError> {
    let mut take = |key| v.as_object_mut().and_then(|map| map.remove(key));
    let bad = |e: serde_json::Error| ApiError::internal(&e.to_string());
    let files = take("opened")
        .map(serde_json::from_value)
        .transpose()
        .map_err(bad)?;
    let from = take("openedFrom")
        .map(serde_json::from_value)
        .transpose()
        .map_err(bad)?;
    let logged = take("rowLogged").and_then(|l| l.as_bool()).unwrap_or(false);
    let judged = take("egressJudged")
        .and_then(|l| l.as_bool())
        .unwrap_or(false);
    let applied = serde_json::from_value(v).map_err(bad)?;
    Ok((
        applied,
        Opened {
            files,
            from,
            logged,
            judged,
        },
    ))
}

/// A finished run: its outcome, and the ciphertext of the files it made, which stays
/// out of the outcome (the log carries marks only).
struct Ran {
    outcome: Outcome,
    blobs: Vec<Blob>,
    /// Keeps the node's budget for `blobs` until the run's entry is proposed or refused.
    _pending: Option<Arc<PendingBytes>>,
    /// What a view read, when its run recorded it (`RunExtras::read_set`).
    read_set: Option<calimero_app_host::ReadSet>,
    opened: OpenedFiles,
    from: Vec<String>, // the apps the opened files came from
}

/// A view run on this replica ([`Node::view_component`]).
pub(crate) struct ViewRun {
    pub answer: ViewAnswer,
    /// What it read, when recorded.
    pub read_set: Option<calimero_app_host::ReadSet>,
    /// The app's last entry (`AppState::last_index`) in the state it read.
    pub last_entry: u64,
}

impl Node {
    /// App time: what a component's entry stamps and timer slots read.
    #[must_use]
    pub fn app_clock(&self) -> Clock {
        self.clock.clone()
    }

    /// Wakes the compute driver: a logged call started or cancelled a run.
    fn kick_runs(&self) {
        #[cfg(feature = "testing")]
        let _n = self.probes.run_kicks.fetch_add(1, Ordering::Relaxed);
        self.runs_kick.notify_one();
    }

    /// How many times a logged call woke the compute driver. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn run_kicks(&self) -> u64 {
        self.probes.run_kicks.load(Ordering::Relaxed)
    }

    /// Moves this node's app time by `ms` (negative: back). Tests only.
    #[cfg(feature = "testing")]
    pub fn advance_clock(&self, ms: i64) {
        self.clock.advance(ms);
    }

    /// The key `app`'s file data keys are wrapped under. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn app_file_key(&self, app: &str) -> [u8; 32] {
        crate::backup::file_key(&self.cluster_key, app)
    }

    /// Makes this node answer peers' blob requests as `mode` says. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_peer_blobs(&self, mode: super::PeerBlobs) {
        *self
            .probes
            .peer_blobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
    }

    #[cfg(feature = "testing")]
    pub(crate) fn peer_blobs_mode(&self) -> super::PeerBlobs {
        *self
            .probes
            .peer_blobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Counts a blob put a peer sent here. Tests only.
    #[cfg(feature = "testing")]
    pub(crate) fn note_blob_put(&self) {
        let _n = self.probes.blob_puts_seen.fetch_add(1, Ordering::Relaxed);
    }

    /// How many times this node pushed new files to its replicas. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn file_pushes(&self) -> u64 {
        self.probes.file_pushes.load(Ordering::Relaxed)
    }

    /// How many segments this node read off its disk and hashed. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn segment_reads(&self) -> u64 {
        self.probes.segment_reads.load(Ordering::Relaxed)
    }

    /// Fails the next upload's mark commit on this node: `1` before it is proposed, `2` after
    /// it applied. Tests only.
    #[cfg(feature = "testing")]
    pub fn fail_next_mark_commit(&self, mode: u8) {
        self.probes.commit_fault.store(mode, Ordering::Relaxed);
    }

    /// Fails the next barrier a failed mark commit asks for here. Tests only.
    #[cfg(feature = "testing")]
    pub fn fail_next_barrier(&self) {
        self.probes.barrier_fault.store(true, Ordering::Relaxed);
    }

    /// Holds development (mock) job nodes to the rule a TDX one is held to: no work to one that
    /// keeps its runs' files on a disk no mero-kms key encrypts. Tests only.
    #[cfg(feature = "testing")]
    pub fn require_protected_job_scratch(&self) {
        self.probes
            .strict_job_scratch
            .store(true, Ordering::Relaxed);
    }

    /// Whether [`Self::require_protected_job_scratch`] was asked for: never outside tests.
    pub(crate) fn strict_job_scratch(&self) -> bool {
        #[cfg(feature = "testing")]
        {
            self.probes.strict_job_scratch.load(Ordering::Relaxed)
        }
        #[cfg(not(feature = "testing"))]
        {
            false
        }
    }

    /// Fails the next segment a body session stores here. Tests only.
    #[cfg(feature = "testing")]
    pub fn fail_next_segment_store(&self) {
        self.probes
            .segment_store_fault
            .store(true, Ordering::Relaxed);
    }

    /// Lets a body session hold `n` unpushed segments (default `UPLOAD_WINDOW`). Tests only.
    #[cfg(feature = "testing")]
    pub fn set_upload_window(&self, n: usize) {
        self.probes.upload_window.store(n, Ordering::Relaxed);
    }

    /// Makes an upload's `complete` here wait `wait` for its segments (default 20 s). Tests only.
    #[cfg(feature = "testing")]
    pub fn set_upload_complete_wait(&self, wait: Duration) {
        *(self.probes.upload_complete_wait.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner) = wait;
    }

    /// Sets the bytes of unkept bodies an account may send in a day (default 256 MiB). Tests only.
    #[cfg(feature = "testing")]
    pub fn set_unused_body_cap(&self, cap: u64) {
        self.probes.unused_body_cap.store(cap, Ordering::Relaxed);
    }

    /// Makes an upload request here retry on `503` for `wait` (default 25 s). Tests only.
    #[cfg(feature = "testing")]
    pub fn set_upload_op_wait(&self, wait: Duration) {
        *(self.probes.upload_op_wait.lock()).unwrap_or_else(std::sync::PoisonError::into_inner) =
            wait;
    }

    /// Makes creating an app here wait `wait` for its `init` (default 30 s). Tests only.
    #[cfg(feature = "testing")]
    pub fn set_app_start_wait(&self, wait: Duration) {
        *(self.probes.app_start_wait.lock()).unwrap_or_else(std::sync::PoisonError::into_inner) =
            wait;
    }

    /// Makes a call, a view, an app's upgrade and a replica move here give up after `wait` instead
    /// of `APP_WRITE_TIMEOUT`. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_request_wait(&self, wait: Duration) {
        *(self.probes.request_wait.lock()).unwrap_or_else(std::sync::PoisonError::into_inner) =
            wait;
    }

    /// Makes this node forget the release of the peer at `addr`, as if it never reached it. Tests
    /// only.
    #[cfg(feature = "testing")]
    pub fn forget_peer_release(&self, addr: &str) {
        self.peers.forget_release(addr);
    }

    #[cfg(feature = "testing")]
    pub(crate) fn request_wait(&self) -> Duration {
        *(self.probes.request_wait.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    pub(crate) fn request_wait(&self) -> Duration {
        crate::node::APP_WRITE_TIMEOUT
    }

    /// How long creating an app here waits for its `init` to commit.
    /// Make a replica move hold the app's writes for `limit` at most, instead of
    /// `HOLD_WRITES_WITHIN`. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_move_hold_limit(&self, limit: Duration) {
        *(self.probes.move_hold_limit.lock()).unwrap_or_else(std::sync::PoisonError::into_inner) =
            limit;
    }

    #[cfg(feature = "testing")]
    pub(crate) fn move_hold_limit(&self) -> Duration {
        *(self.probes.move_hold_limit.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    pub(crate) fn move_hold_limit(&self) -> Duration {
        crate::api::ops::HOLD_WRITES_WITHIN
    }

    /// Make a replica move wait `wait` for a leader it removes to lead no more, instead of
    /// `LEAD_ON_WITHIN`. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_move_lead_on_wait(&self, wait: Duration) {
        *(self.probes.move_lead_on_wait.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner) = wait;
    }

    #[cfg(feature = "testing")]
    pub(crate) fn move_lead_on_wait(&self) -> Duration {
        *(self.probes.move_lead_on_wait.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    pub(crate) fn move_lead_on_wait(&self) -> Duration {
        crate::api::ops::LEAD_ON_WITHIN
    }

    /// Make a replica move give up on a node that got no further for `stall`, instead of
    /// `JOIN_WAIT`. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_move_join_stall(&self, stall: Duration) {
        *(self.probes.move_join_stall.lock()).unwrap_or_else(std::sync::PoisonError::into_inner) =
            stall;
    }

    #[cfg(feature = "testing")]
    pub(crate) fn move_join_stall(&self) -> Duration {
        *(self.probes.move_join_stall.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    pub(crate) fn move_join_stall(&self) -> Duration {
        crate::node::restore::JOIN_WAIT
    }

    /// Hold a replica move this node runs at the step named, or fail it there; `None` lets it
    /// go on. Tests only.
    #[cfg(feature = "testing")]
    pub fn stop_move_at(&self, step: Option<&'static str>, fails: bool) {
        *(self.probes.move_stop.lock()).unwrap_or_else(std::sync::PoisonError::into_inner) =
            step.map(|at| (at, fails));
    }

    /// The step a replica move is held at here. Tests only.
    #[cfg(feature = "testing")]
    pub fn move_held_at(&self) -> Option<&'static str> {
        *(self.probes.move_held.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Stops a replica move, or a pass that removes app groups, at `step` when a test asked for it.
    #[cfg(feature = "testing")]
    pub(crate) async fn move_step(&self, step: &'static str) -> Result<(), ApiError> {
        let stop =
            || *(self.probes.move_stop.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        let held = |at| {
            *(self.probes.move_held.lock()).unwrap_or_else(std::sync::PoisonError::into_inner) = at;
        };
        while stop() == Some((step, false)) {
            held(Some(step));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        held(None);
        if stop() == Some((step, true)) {
            return Err(ApiError::unavailable("the test fails the move here"));
        }
        Ok(())
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self, clippy::unused_async)]
    pub(crate) async fn move_step(&self, _step: &'static str) -> Result<(), ApiError> {
        Ok(())
    }

    #[cfg(feature = "testing")]
    pub(crate) fn app_start_wait(&self) -> Duration {
        *(self.probes.app_start_wait.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(not(feature = "testing"))]
    #[allow(clippy::unused_self)]
    pub(crate) fn app_start_wait(&self) -> Duration {
        crate::api::apps::APP_START_WAIT
    }

    /// How many blob puts peers sent this node. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn blob_puts_seen(&self) -> u64 {
        self.probes.blob_puts_seen.load(Ordering::Relaxed)
    }

    /// How many times this node asked an app it leads whether a sweep is due. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn sweep_scans(&self) -> u64 {
        self.probes.sweep_scans.load(Ordering::Relaxed)
    }

    fn attempt_limits(&self) -> AttemptLimits {
        #[cfg(feature = "testing")]
        if let Ok(limits) = self.probes.attempt_limits.lock() {
            return *limits;
        }
        AttemptLimits::default()
    }

    /// Replaces what caps an attempt: a debug build or a loaded machine is slower than the
    /// default allows for. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_attempt_limits(&self, limits: AttemptLimits) {
        if let Ok(mut l) = self.probes.attempt_limits.lock() {
            *l = limits;
        }
    }

    #[cfg(feature = "testing")]
    fn note_attempt(&self, ran: &Ran, ahead: bool) {
        let finished = ran.outcome.status != Status::Trap;
        let _n = self.probes.attempts.fetch_add(1, Ordering::Relaxed);
        if !finished {
            if let Ok(mut last) = self.probes.last_cut.lock() {
                last.clone_from(&ran.outcome.error);
            }
            let then = self.probes.on_cut.lock().ok().and_then(|mut f| f.take());
            if let Some(then) = then {
                then();
            }
        }
        let p = &self.probes;
        let ended = match (finished, ahead) {
            (true, true) => &p.attempts_kept_ahead,
            (true, false) => return,
            (false, true) => &p.attempts_cut_ahead,
            (false, false) => &p.attempts_cut,
        };
        let _n = ended.fetch_add(1, Ordering::Relaxed);
    }

    /// How many logged runs this node attempted on an async worker, how many of those were
    /// cut, and, of those built ahead of the log, how many finished and were cut. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn attempts(&self) -> [u64; 4] {
        let p = &self.probes;
        let count = |n: &std::sync::atomic::AtomicU64| n.load(Ordering::Relaxed);
        let ahead = count(&p.attempts_cut_ahead);
        [
            count(&p.attempts),
            count(&p.attempts_cut) + ahead,
            count(&p.attempts_kept_ahead),
            ahead,
        ]
    }

    /// Whether this node remembers which of `app`'s methods were cut. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn remembers_cuts_of(&self, app: &str) -> bool {
        self.engines.remembers_cuts_of(app)
    }

    /// Forgets every attempt cut here, so each method is attempted next. Tests only.
    #[cfg(feature = "testing")]
    pub fn forget_cuts(&self) {
        self.engines.keep_cuts_of(|_| false);
    }

    /// The error of the last attempt cut here. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn last_cut(&self) -> Value {
        (self.probes.last_cut.lock()).map_or(Value::Null, |e| e.clone())
    }

    /// Runs `then` once, between the next attempt cut here and its run in full. Tests only.
    #[cfg(feature = "testing")]
    pub fn on_next_cut(&self, then: impl FnOnce() + Send + 'static) {
        if let Ok(mut f) = self.probes.on_cut.lock() {
            *f = Some(Box::new(then));
        }
    }

    /// Writes `row` as this node's record of `app`'s run `run`, outside the log, and answers
    /// the row it replaced. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn swap_run_row(&self, app: &str, run: &str, row: &[u8]) -> Option<Vec<u8>> {
        use crate::app::rows::TABLES;
        let group = self.sys(|s| s.apps.records.get(app).map(|a| a.group))?;
        let state = self.engine.group_state(group);
        let key = crate::component::tables::record_key(
            "runs",
            &[calimero_collections::KeyPart::Str(run.to_owned())],
        );
        let was = state.get_hidden(TABLES, &key)?;
        let mut tx = calimero_log::StateTx::new(&state);
        tx.put_hidden(TABLES, &key, row);
        tx.commit().ok()?;
        Some(was)
    }

    /// How many times this node went to delete segments. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn segment_deletes(&self) -> u64 {
        self.probes.segment_deletes.load(Ordering::Relaxed)
    }

    /// How many runs this node made for entries it was to log. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn logged_runs(&self) -> u64 {
        self.probes.logged_runs.load(Ordering::Relaxed)
    }

    /// The wall time of each call run this node finished, in order. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn call_runs(&self) -> Vec<Duration> {
        self.probes
            .call_runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Makes the entries that log what timed-out calls used too large to append while `on`. Tests only.
    #[cfg(feature = "testing")]
    pub fn oversize_usage(&self, on: bool) {
        self.probes.oversize_usage.store(on, Ordering::Relaxed);
    }

    /// Makes the next call or run final this node logs conflict with the state it was built on. Tests only.
    #[cfg(feature = "testing")]
    pub fn conflict_next_call(&self) {
        self.probes
            .conflict_next_call
            .store(true, Ordering::Relaxed);
    }

    /// Makes the next call this node logs name a source that is no run's output in its publish marks. Tests only.
    #[cfg(feature = "testing")]
    pub fn forge_next_publish(&self) {
        self.probes
            .forge_next_publish
            .store(true, Ordering::Relaxed);
    }

    /// Holds the next push of files on this node once their bytes are stored, until the second
    /// notify is notified; the first is notified on arrival. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_next_file_push(&self) -> files::Hold {
        files::set_hold(&self.probes.push_hold)
    }

    /// Holds the next xcall whose person this node judges, once the grant was read. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_next_caller(&self) -> files::Hold {
        files::set_hold(&self.probes.caller_hold)
    }

    /// Holds the next call this node runs, once it caught up and before it judges the caller.
    /// Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_next_judgment(&self) -> files::Hold {
        files::set_hold(&self.probes.judge_hold)
    }

    /// Holds the next logged call on this node after its last check, before it is proposed. Tests
    /// only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_next_proposal(&self) -> files::Hold {
        files::set_hold(&self.probes.propose_hold)
    }

    /// Holds the next blob deletion on this node after its checks, before it deletes. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_next_deletion(&self) -> files::Hold {
        files::set_hold(&self.probes.deletion_hold)
    }

    /// Stops at the hold a test set for a push of bytes.
    #[cfg(feature = "testing")]
    pub(crate) async fn push_checkpoint(&self) {
        files::checkpoint(&self.probes.push_hold).await;
    }

    /// Stops at the hold a test set for a blob deletion. Tests only.
    #[cfg(feature = "testing")]
    pub(crate) async fn deletion_checkpoint(&self) {
        files::checkpoint(&self.probes.deletion_hold).await;
    }

    /// Leaves only `leave` places for transfers to job nodes, node-wide. Tests only.
    #[cfg(feature = "testing")]
    pub fn limit_job_transfers(&self, leave: usize) {
        self.jobs.limit_ops(leave);
    }

    /// Leaves only `leave` places for control requests to job nodes, node-wide. Tests only.
    ///
    /// Waits for the requests in flight to give their places back and takes
    /// those too: forgetting only the places free at the moment let one a poll
    /// held come back a moment later, and a request meant to wait went through.
    #[cfg(feature = "testing")]
    pub async fn limit_job_control(&self, leave: usize) {
        self.jobs.limit_control(leave).await;
    }

    /// While `on`, the voters seem to have changed since every push of this node. Tests only.
    #[cfg(feature = "testing")]
    pub fn never_placed(&self, on: bool) {
        self.probes.never_placed.store(on, Ordering::Relaxed);
    }

    /// Makes every run final this node logs conflict while `on`. Tests only.
    #[cfg(feature = "testing")]
    pub fn conflict_finals(&self, on: bool) {
        self.probes.conflict_finals.store(on, Ordering::Relaxed);
    }

    /// Leaves only `leave` bytes for open file readers to take, node-wide. Tests only.
    #[cfg(feature = "testing")]
    pub fn limit_open_file_bytes(&self, leave: usize) {
        let held = self
            .open_file_bytes
            .available_permits()
            .saturating_sub(leave);
        let _forgotten = self.open_file_bytes.forget_permits(held);
    }

    /// Leaves only `leave` bytes for the pushes of new files. Tests only.
    #[cfg(feature = "testing")]
    pub fn limit_push_bytes(&self, leave: usize) {
        let held = self.push_bytes.available_permits().saturating_sub(leave);
        let _forgotten = self.push_bytes.forget_permits(held);
    }

    /// Leaves only `leave` bytes for the new files runs hold before their entries. Tests only.
    #[cfg(feature = "testing")]
    pub fn limit_pending_file_bytes(&self, leave: usize) {
        let held = (self.pending_file_bytes.available_permits()).saturating_sub(leave);
        let _forgotten = self.pending_file_bytes.forget_permits(held);
    }

    /// The bytes of new files runs may still take. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pending_file_bytes_left(&self) -> usize {
        self.pending_file_bytes.available_permits()
    }

    /// Caps the bytes the readers of one run hold at `cap` (new runs). Tests only.
    #[cfg(feature = "testing")]
    pub fn limit_run_open_bytes(&self, cap: usize) {
        self.probes.run_open_cap.store(cap, Ordering::Relaxed);
    }

    /// Replaces the waits that end a run the leader gets no answer for. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_compute_limits(&self, limits: ComputeLimits) {
        *self
            .probes
            .limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = limits;
    }

    /// Holds this node's job deliveries while `on`: a delivery round that started waits before
    /// each delivery until it is lifted. Tests only.
    #[cfg(feature = "testing")]
    pub fn hold_deliveries(&self, on: bool) {
        self.probes.deliveries_held.store(on, Ordering::SeqCst);
        if !on {
            self.probes.deliveries_go.notify_waiters();
        }
    }

    /// Waits while [`Node::hold_deliveries`] holds this node's deliveries.
    #[cfg(feature = "testing")]
    async fn deliveries_held(&self) {
        loop {
            // Made before the flag is read, so a lift between the two still wakes it.
            let go = self.probes.deliveries_go.notified();
            if !self.probes.deliveries_held.load(Ordering::SeqCst) {
                return;
            }
            go.await;
        }
    }

    /// Makes a replica count as running an older release than this node. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_replica_behind(&self, behind: bool) {
        self.probes
            .replica_behind
            .store(behind, std::sync::atomic::Ordering::Relaxed);
    }

    /// Makes this node's system reads fail as if the system group had no leader. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_system_outage(&self, on: bool) {
        self.probes.system_outage.store(on, Ordering::Relaxed);
    }

    /// Makes this node answer `internal/read-index` `404`, as a peer on a release before the
    /// route does. Tests only.
    #[cfg(feature = "testing")]
    pub fn set_read_index_route_gone(&self, on: bool) {
        self.probes
            .read_index_route_gone
            .store(on, Ordering::Relaxed);
    }

    /// Whether [`Node::set_read_index_route_gone`] is on.
    pub(crate) fn read_index_route_gone(&self) -> bool {
        #[cfg(feature = "testing")]
        {
            self.probes.read_index_route_gone.load(Ordering::Relaxed)
        }
        #[cfg(not(feature = "testing"))]
        {
            false
        }
    }

    /// Makes this node refuse the system group's Raft messages, so its system replica falls
    /// behind while its app groups go on applying. Tests only.
    #[cfg(feature = "testing")]
    pub fn hold_system_log(&self, on: bool) {
        self.probes.system_log_held.store(on, Ordering::Relaxed);
    }

    /// Whether a test holds this node's system replica back ([`Node::hold_system_log`]).
    #[cfg(feature = "testing")]
    pub(crate) fn system_log_held(&self) -> bool {
        self.probes.system_log_held.load(Ordering::Relaxed)
    }

    /// The waits that end a run the leader gets no answer for.
    pub(super) fn limits(&self) -> ComputeLimits {
        #[cfg(feature = "testing")]
        return *self
            .probes
            .limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[cfg(not(feature = "testing"))]
        ComputeLimits::default()
    }

    /// How often the compute driver wakes and the leader polls a job node ([`JOB_POLL`], or what a
    /// test set).
    pub(crate) fn job_poll(&self) -> std::time::Duration {
        self.limits().poll
    }

    /// The bytes the readers of one run may hold.
    fn run_open_cap(&self) -> usize {
        #[cfg(feature = "testing")]
        return self.probes.run_open_cap.load(Ordering::Relaxed);
        #[cfg(not(feature = "testing"))]
        files::MAX_RUN_OPEN_BYTES
    }

    /// The engine every component app runs on.
    #[must_use]
    pub fn app_engine(&self) -> &calimero_app_engine_wasmtime::WasmtimeEngine {
        self.engines.app()
    }

    /// [`Self::app_engine`], to move onto another thread.
    pub(crate) fn app_engine_arc(&self) -> Arc<calimero_app_engine_wasmtime::WasmtimeEngine> {
        self.engines.app_arc()
    }

    /// [`Self::compute_engine`], to move onto another thread.
    pub(crate) fn compute_engine_arc(&self) -> Arc<calimero_app_engine_wasmtime::WasmtimeEngine> {
        self.engines.compute_arc()
    }

    /// The engine a release's compute components are prepared on.
    #[must_use]
    pub fn compute_engine(&self) -> &calimero_app_engine_wasmtime::WasmtimeEngine {
        self.engines.compute()
    }

    /// The executor `bundle` runs on, from its WASM (the bytes of its package's
    /// service, or of the raw upload).
    pub async fn executor_of(&self, bundle: &str) -> Result<Executor, ApiError> {
        Ok(crate::types::executor_of(&self.bundle_wasm(bundle).await?))
    }

    /// The prepared component of `bundle`, preparing it on first use. A component
    /// the engine refuses is `422 BAD_BUNDLE`; a bundle not reachable yet is `503`.
    /// Single-flight per bundle (`Engines::prepared_or`).
    pub async fn prepared_for(&self, bundle: &str) -> Result<Prepared, ApiError> {
        self.prepared(bundle, true).await
    }

    /// [`Self::prepared_for`], for work no request waits for: it compiles behind the requests.
    async fn prepared_behind(&self, bundle: &str) -> Result<Prepared, ApiError> {
        self.prepared(bundle, false).await
    }

    /// In a task of its own: a request that goes away leaves its compile to the next one.
    async fn prepared(&self, bundle: &str, asked: bool) -> Result<Prepared, ApiError> {
        if let Some(prepared) = self.engines.cached(bundle) {
            return Ok(prepared);
        }
        let stopping = || ApiError::unavailable("this node is stopping");
        let (me, bundle) = (self.shared().ok_or_else(stopping)?, bundle.to_owned());
        let (tell, told) = tokio::sync::oneshot::channel();
        self.spawn_until_stopped(async move {
            let prepare = |behind| me.prepare_now(&bundle, behind);
            let _left = tell.send(me.engines.prepared_or(&bundle, asked, prepare).await);
        });
        told.await.map_err(|_| stopping())?
    }

    /// Prepares `bundle` and keeps the result ([`Self::prepared_for`]).
    async fn prepare_now(
        &self,
        bundle: &str,
        behind: Option<Arc<Flight>>,
    ) -> Result<Prepared, ApiError> {
        #[cfg(feature = "testing")]
        if let Some(delay) = crate::testing::prepare_delay(&self.config.public_url) {
            tokio::time::sleep(delay).await;
        }
        let component = self.bundle_wasm(bundle).await?;
        self.usage.learn(bundle, &component);
        let prepared = (self.engines.prepare(bundle, component, behind.as_deref())).await?;
        // Components no app uses any more (an upgrade's old bundle, a deleted app)
        // are dropped as a new one comes in, so `prepared` stays bounded by the live
        // apps. Dropping one only costs a prepare from the disk cache if it returns.
        let mut live = self.live_bundles();
        let _new = live.insert(bundle.to_owned());
        self.engines.keep(bundle, prepared.clone(), &live);
        Ok(prepared)
    }

    /// Prepares the components of the apps `app_id` reaches by name (its unit's members,
    /// `links`, and the apps attached to it, `attached`), before a run of `app_id` starts. A
    /// synchronous xcall waits for its target inside the caller's wall clock
    /// ([`CALL_WALL_CLOCK`](calimero_app_host::CALL_WALL_CLOCK) for a call or a view), and on
    /// its way this node prepares the target to check its ABI (`Node::abi_gate_view`), whether
    /// it holds the target or forwards the xcall to a replica that does. A node that never ran
    /// the target (one that just took a replica in a rollout) would spend that clock fetching,
    /// verifying and compiling it, ending the run `503 TIMEOUT` however often it is retried
    /// while that takes longer
    /// ([Synchronous calls](https://calimero-network.github.io/core/protocol/xcall/#synchronous-calls-and-views)).
    /// The replica a forwarded xcall reaches prepared the target as it took it
    /// ([`Self::warm_named_target`]). A target that does not prepare is left for its xcall to
    /// refuse.
    async fn prepare_linked(&self, app_id: &str) {
        let targets: Vec<AppRecord> = self.sys(|s| {
            s.apps.records.get(app_id).map_or_else(Vec::new, |a| {
                a.links
                    .values()
                    .chain(a.attached.values())
                    .filter_map(|t| s.apps.records.get(t))
                    .filter(|t| t.executor == Executor::Component)
                    .cloned()
                    .collect()
            })
        });
        for target in targets {
            let _prepared = self.prepared_for(&self.running_bundle(&target)).await;
        }
    }

    /// Prepare `app`'s component in the background as this node starts hosting it, when another
    /// app reaches it by name (`links`, `attached`): a synchronous xcall forwarded here from a
    /// node that does not hold it runs inside the caller's wall clock, which preparing it on
    /// that first request would spend
    /// ([Synchronous calls](https://calimero-network.github.io/core/protocol/xcall/#synchronous-calls-and-views)).
    /// Only such targets: preparing every hosted replica would hold compiled components no
    /// request may ever run. A prepare that fails is left for the first request to try again.
    pub(crate) fn warm_named_target(&self, app: &AppRecord) {
        if app.executor != Executor::Component {
            return;
        }
        let named = self.sys(|s| {
            s.apps.records.values().any(|a| {
                a.app_id != app.app_id
                    && a.links
                        .values()
                        .chain(a.attached.values())
                        .any(|t| *t == app.app_id)
            })
        });
        if !named {
            return;
        }
        let Some(me) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let app = app.clone();
        self.spawn_until_stopped(async move {
            let bundle = me.running_bundle(&app);
            if let Err(e) = me.prepared_behind(&bundle).await {
                debug!(app = %app.app_id, error = %e.message, "named target not prepared ahead");
            }
        });
    }

    /// Run the engine's `prepare` on `component` (validation, ABI, compilation),
    /// off the async workers. `422 BAD_BUNDLE` when the engine refuses it.
    pub async fn prepare_bytes(
        &self,
        hash: &str,
        component: Vec<u8>,
    ) -> Result<Prepared, ApiError> {
        self.engines.prepare(hash, component, None).await
    }

    /// The bundles some app uses: the directory's records and what the app groups
    /// hosted here run (an upgrade switches the group before the directory).
    fn live_bundles(&self) -> HashSet<String> {
        let mut live: HashSet<String> =
            self.sys(|s| s.apps.records.values().map(|a| a.bundle.clone()).collect());
        let groups: Vec<Arc<Group<AppMachine>>> = self
            .apps
            .read()
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default();
        live.extend(
            groups
                .iter()
                // A joining node's copy runs its bundle before it serves.
                .filter(|g| g.applied() > 0 && !g.installing())
                .filter_map(|g| g.read_local(|m, _| m.state.bundle.clone())),
        );
        live
    }

    /// Deletes the compiled artifacts in `<data_dir>/components` no app uses any more (see
    /// `Self::live_bundles` and what this node keeps prepared), and those of another
    /// wasmtime or engine config, each once unmodified for
    /// [`calimero_app_engine_wasmtime::CACHE_SWEEP_GRACE`], so a release just installed keeps
    /// its artifact until an app is made from it. Blocking file work: run off the async
    /// workers.
    pub fn sweep_component_cache(&self) -> calimero_app_engine_wasmtime::CacheSweep {
        self.engines.sweep(self.live_bundles())
    }

    /// Whether `app`'s running component is prepared and kept on this node. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn has_prepared(&self, app: &AppRecord) -> bool {
        self.engines.is_prepared(&self.running_bundle(app))
    }

    /// How many times this node ran the engine's `prepare`. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn prepares(&self) -> u64 {
        self.engines.prepares()
    }

    fn budget(&self) -> Budget {
        self.config.budget.unwrap_or_else(Budget::call)
    }

    /// Run one invocation of `app_id` against `state` and its blobs at `applied`.
    /// `extras` says what else the run reaches: other apps synchronously through
    /// [`NodeXcall`] (with the run's own key), and the app's outbound gate (outbound
    /// HTTP to URLs its manifest declares, its owner approved and the operator allows).
    fn run_component(
        &self,
        prepared: &Prepared,
        app_id: &str,
        (state, blobs): (Arc<dyn calimero_app_host::StateView>, Blobs),
        applied: u64,
        invocation: Invocation,
        extras: RunExtras,
    ) -> Ran {
        let mut budget = self.budget();
        if extras.attempt {
            let limits = self.attempt_limits();
            budget.fuel = budget.fuel.min(limits.fuel);
            budget.wall_clock = budget.wall_clock.min(limits.clock);
        }
        // The run's wall clock, which its host calls keep too (`HostCore::with_deadline`).
        let started = Instant::now();
        let deadline = started + budget.wall_clock;
        let http = extras.outbound.then(|| {
            let meter = self.meter(app_id, &prepared.hash);
            Arc::new(TimedHttp {
                inner: Arc::new(NodeHttp(self.outbound_for(
                    app_id,
                    &prepared.hash,
                    self.usage.outbound(&meter.app, &meter.billed),
                    &extras.secrets,
                    Duration::from_millis(calimero_primitives::outbound::TIMEOUT_MS),
                    None,
                    // A call reports no units: only its requests count.
                    &crate::secret_use::RunSpend::new(Arc::clone(&self.secret_ceilings)),
                ))),
                timeout: CALL_FETCH_TIMEOUT,
                deadline,
                ahead: extras.ahead.clone(),
                cut: Arc::default(),
            })
        });
        // Whom this run serves, for the apps it calls (each call runs as them only with
        // their grant, `Node::caller_for`): its own caller when that is a person.
        let forward = forwarded(&invocation.caller);
        let incoming_budget = extras.xcall_budget;
        let via = extras.via.clone();
        let max_usage = extras.max_usage;
        let xcalls = extras.key.and_then(|key| {
            let node = self.this.lock().ok()?.upgrade()?;
            let handle = tokio::runtime::Handle::try_current().ok()?;
            Some(Arc::new(NodeXcall {
                node,
                source: app_id.to_owned(),
                key,
                handle,
                read_only: extras.read_only,
                person: forward.clone(),
                ran: prepared.hash.clone(),
                deadline,
                ahead: extras.ahead.clone(),
                of_action: false,
                cut: Arc::default(),
            }) as Arc<dyn calimero_app_host::XcallHost>)
        });
        let this = self.this.lock().map(|w| w.clone()).unwrap_or_default();
        let directory = Arc::new(SysDirectory::new(this, app_id.to_owned()));
        // Open on a system state not known to be caught up is not told: a read then fails
        // `Unavailable` (a logged run is retried) instead of resting on a stale "on".
        let open = self.egress_open(app_id, &prepared.hash, extras.egress_epoch);
        let files = NodeFiles::new(self, app_id, Arc::clone(&blobs), invocation.kind)
            .with_body(extras.body.clone())
            .with_received(&extras.received)
            .reading((!open || extras.egress_fenced).then_some(open));
        let pending = files.pending();
        let files = Arc::new(files);
        let (owner, release) = self
            .sys(|s| {
                s.apps.records.get(app_id).map(|a| {
                    let release = (a.release.as_ref())
                        .map(|r| format!("{}@{}", r.package, r.version))
                        .unwrap_or_default();
                    (a.owner.clone(), release)
                })
            })
            .unwrap_or_default();
        let (kind, method) = (invocation.kind, invocation.method.clone());
        // Events to visitors, and a visitor emitter on a `caller` event, enter entries only once
        // every replica decodes them.
        let visitor_events = self.feature_logged(Feature::VisitorEvents);
        let visitor = match &invocation.caller {
            calimero_app_host::Caller::Visitor { key, .. } if visitor_events => Some(key.clone()),
            _ => None,
        };
        match HostCore::new(app_id, state, applied, invocation, directory)
            .and_then(|host| host.with_via(via))
            .map(|host| {
                host.with_max_usage(max_usage.map(|u| calimero_app_host::Units {
                    fuel: u.fuel,
                    wall_ms: u.wall_ms,
                }))
            }) {
            Ok(host) => {
                let host = host
                    .with_deadline(deadline)
                    .with_mac_key(crate::backup::app_mac_key(&self.cluster_key, app_id))
                    .with_files(files.clone())
                    .with_logs(self.config.app_logs)
                    .with_visitor_audience(visitor_events);
                let host = if extras.attempt {
                    host.with_attempt(started + self.attempt_limits().host_calls)
                } else {
                    host
                };
                let host = match extras.runs {
                    Some(runs) => host
                        .with_compute(Arc::clone(&prepared.abi), runs)
                        .with_compute_component(extras.compute_component)
                        .with_release(release.clone()),
                    None => host,
                };
                let host = match xcalls {
                    Some(xcalls) => host.with_xcall_host(xcalls),
                    None => host,
                };
                let host = match http {
                    Some(http) => host.with_http(http),
                    None => host,
                };
                let host = if extras.read_set {
                    host.with_read_set()
                } else {
                    host
                };
                let mut out = self.engines.app().invoke(prepared, host, budget);
                let read_set = out.read_set.take();
                let (opened, from) = (files.opened(), files.opened_from());
                // An attempt has none: writing one ends it.
                print_app_logs(app_id, kind, &method, &out.logs);
                // A joined file lists segments the app holds already: nothing to store.
                let joined: Vec<&str> = out.joined.iter().map(|j| j.id.as_str()).collect();
                let blobs: Vec<Blob> = (out.new_files.iter_mut())
                    .filter(|f| !joined.contains(&f.id.as_str()))
                    .flat_map(blobs_of)
                    .collect();
                files.forget_made(&blobs);
                let mut outcome = Outcome::from_host(out);
                outcome.name_app(&owner, &release);
                for e in (outcome.events.iter_mut())
                    .filter(|e| e.audience == crate::types::Audience::Caller)
                {
                    e.visitor.clone_from(&visitor);
                }
                // An outbox row names the person its run served, and carries its chain's
                // budget.
                let judged = forward.is_some() && self.feature_logged(Feature::DeclaredXcalls);
                for x in &mut outcome.xcalls {
                    x.on_behalf_of.clone_from(&forward);
                    if judged {
                        x.declared = self.declared_by(app_id, &x.app, &x.method, &prepared.hash);
                    }
                }
                share_budget(incoming_budget, &mut outcome.xcalls);
                outcome.keep_queue = !outcome.xcalls.is_empty();
                Ran {
                    outcome,
                    blobs,
                    _pending: Some(pending),
                    read_set,
                    opened,
                    from,
                }
            }
            Err(e) => Ran {
                outcome: Outcome::trap(TrapKind::Fault, &e.to_string()),
                blobs: Vec::new(),
                _pending: None,
                read_set: None,
                opened: Vec::new(),
                from: Vec::new(),
            },
        }
    }

    /// [`Self::run_component`] for a run that becomes a log entry (call, tick,
    /// `init`, a compute run's result), which runs inside `Group::propose_led_staged`'s run
    /// step: under the group's proposal lock, not the applied state's read lock (it runs on
    /// a [`LoggedRun`] taken in the read step).
    ///
    /// It is attempted on the async worker under a small cap, since leaving the worker can
    /// cost more than the run. An attempt that traps, by the cap or by its own fault, is
    /// discarded and billed to nobody, and the run is made in full, for up to its deadline,
    /// off the async workers ([`Node::metered`]).
    #[allow(clippy::too_many_arguments)]
    fn run_logged(
        &self,
        meter: &Meter,
        prepared: &Prepared,
        app_id: &str,
        state: (Arc<dyn calimero_app_host::StateView>, Blobs),
        applied: u64,
        invocation: Invocation,
        extras: RunExtras,
    ) -> Ran {
        #[cfg(feature = "testing")]
        let _runs = self.probes.logged_runs.fetch_add(1, Ordering::Relaxed);
        let (bundle, method) = (&prepared.hash, &invocation.method);
        if self.engines.may_attempt(app_id, bundle, method) {
            let (ran, run) = crate::usage::measure(|| {
                self.run_component(
                    prepared,
                    app_id,
                    (Arc::clone(&state.0), Arc::clone(&state.1)),
                    applied,
                    invocation.clone(),
                    RunExtras {
                        attempt: true,
                        ..extras.clone()
                    },
                )
            });
            let finished = ran.outcome.status != Status::Trap;
            let light = finished && run.wall < self.attempt_limits().long;
            self.engines.attempted(app_id, bundle, method, light);
            #[cfg(feature = "testing")]
            self.note_attempt(&ran, extras.ahead.is_some());
            if finished {
                self.count_run(meter, invocation.kind, run, ran.outcome.peak_memory);
                return ran;
            }
            if let Some(runs) = &extras.runs {
                runs.forget_fault();
            }
        }
        self.metered(
            meter,
            invocation.kind,
            || self.run_component(prepared, app_id, state, applied, invocation, extras),
            |ran| ran.outcome.peak_memory,
        )
    }

    /// The entry that logs `cmd`, once the files it marks are on a majority of the voters and
    /// counted against the quota, and what was stored for it. A replaced entry marks none.
    fn logged_entry(
        &self,
        app_id: &str,
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))] mut cmd: ComponentCmd,
        blobs: &[Blob],
    ) -> Result<(Vec<u8>, Stored), ApiError> {
        #[cfg(feature = "testing")]
        if matches!(cmd, ComponentCmd::Call(_) | ComponentCmd::ComputeFinal(_))
            && self
                .probes
                .conflict_next_call
                .swap(false, Ordering::Relaxed)
        {
            match &mut cmd {
                ComponentCmd::Call(call) => call.base_index += 1,
                ComponentCmd::ComputeFinal(entry) => entry.base_index += 1,
                _ => {}
            }
        }
        #[cfg(feature = "testing")]
        if let ComponentCmd::ComputeFinal(entry) = &mut cmd {
            if self.probes.conflict_finals.load(Ordering::Relaxed) {
                entry.base_index += 1;
            }
        }
        let (bytes, replaced) = entry_bytes(&mut cmd);
        if matches!(cmd, ComponentCmd::ComputeFinal(_))
            && bytes.len() > calimero_log::MAX_ENTRY_BYTES
        {
            return Err(final_too_large());
        }
        let charged = new_file_bytes(&cmd)
            .ok_or_else(|| ApiError::internal("the sizes of the new files overflow"))?;
        let call_units = stored_outcome(&cmd).map_or(0, |o| o.usage.call_units);
        if replaced && charged == 0 {
            self.forget_local(blobs);
            let stored = Stored {
                call_units,
                ..Stored::default()
            };
            return Ok((bytes, stored));
        }
        let kept;
        let blobs = if replaced {
            kept = marked_blobs(&cmd, blobs);
            self.forget_local(&unmarked(&kept, blobs));
            &kept
        } else {
            blobs
        };
        // Counted first: a refused charge sends no bytes anywhere.
        if charged > 0 {
            if let Err(e) = self.charge_files(app_id, charged) {
                self.forget_local(blobs);
                return Err(e);
            }
        }
        if let Err(e) = self.persist_files(app_id, blobs) {
            self.discard(
                app_id,
                Stored {
                    charged,
                    ..Stored::default()
                },
            );
            return Err(e);
        }
        let segments: Vec<String> = blobs.iter().map(|b| b.id.clone()).collect();
        // A body's segments stay out of the sweep, but are not undone with the entry: a call
        // that conflicts runs again on them.
        let body: Vec<String> = (entry_held(&cmd).into_iter())
            .flat_map(|m| m.segments.clone())
            .collect();
        let stored = Stored {
            charged,
            call_units,
            _pin: Some(self.pin_segments(&[segments.clone(), body].concat())),
            ..stored_of_blobs(blobs)
        };
        Ok((bytes, stored))
    }

    /// [`Node::discard`] after a failed proposal, unless the entry may still commit
    /// (a new leader can append it): only `NotLeader` and `TooLarge` mean it never will.
    /// A proposal past its deadline (`TimedOut`) is discarded once its entry's late answer
    /// says it never will ([`calimero_log::Late`]: never handed to Raft, or a newer leader
    /// took over first, the late form of `NotLeader`), so a write cut short under a lost
    /// quorum does not keep its file bytes charged and its staged segments stored. A stop
    /// before that answer leaves them, as a crash would (the charge is a delta, not
    /// recomputed from state).
    fn discard_failed(&self, app_id: &str, stored: Stored, error: &WriteError) {
        match error {
            WriteError::NotLeader { .. } | WriteError::TooLarge { .. } => {
                self.discard(app_id, stored);
            }
            WriteError::TimedOut { late, .. } => {
                let Some(node) = self.shared() else {
                    return;
                };
                let settled = late.settled();
                let app_id = app_id.to_owned();
                self.spawn_until_stopped(async move {
                    if settled.await == Some(false) {
                        node.discard(&app_id, stored);
                    }
                });
            }
            WriteError::Unavailable(_) => {}
        }
    }

    /// The next `(id_term, id_seq)` for a run this node leads in `term`, the first two
    /// parts of the run's unique ids. `term` comes from the leadership check that
    /// admitted the proposal (`calimero_log::Group::propose_led`, no round of its own);
    /// `logged` is the highest pair the app's applied state carries, which, after
    /// `propose_led`'s once-per-term catch-up, includes every entry this node
    /// appended in `term`. The counter continues from the larger of this node's
    /// memory and the log, so a node that leads the same term again after a
    /// restart never reissues an id.
    ///
    /// A poisoned lock is recovered, not answered with a fixed pair (which every later
    /// run would share): the map holds plain counters, each changed by one assignment.
    ///
    /// The id's term is the Raft term plus the head's `id_term_base`, which a
    /// restore into a new group sets past every term the restored state carries.
    fn next_id(
        &self,
        group: GroupId,
        term: u64,
        head: &crate::component::ComponentHead,
    ) -> (u64, u64) {
        let term = term.saturating_add(head.id_term_base);
        let logged = head.last_id;
        let mut ids = self
            .id_seqs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = ids.entry(group).or_insert((term, 0));
        if entry.0 != term {
            *entry = (term, 0);
        }
        if logged.0 == term {
            entry.1 = entry.1.max(logged.1);
        }
        entry.1 += 1;
        (term, entry.1)
    }

    /// The timestamp of a component's next entry: never before the last one applied.
    fn stamp(&self, m: &AppMachine) -> u64 {
        (m.state.component.head.last_ts_ms + 1).max(self.clock.now_ms())
    }

    /// `init` of a component app, on this node, the app group's leader.
    ///
    /// Run from the reconcile pass, so its write waits [`crate::node::SYSTEM_WRITE_TIMEOUT`] from
    /// when it is proposed (after the bundle is prepared), then answers `503` and the pass goes
    /// on; the init run itself keeps its own wall clock.
    pub(super) async fn init_component(
        &self,
        g: &Group<AppMachine>,
        app: &AppRecord,
    ) -> Result<crate::app::Applied, ApiError> {
        if !app.components.is_app() {
            return self.init_compute_only(g, app).await;
        }
        // A component the engine refuses fails `init` for good (reported as
        // INIT_FAILED); anything else is retried by `reconcile`.
        // The bundle the group names if an upgrade gave it one before init applied
        // (its first bundle's init timed out), else the app record's.
        let (bundle, compute_bundle) = g
            .read_local(|m, _| {
                let head = &m.state.component.head;
                m.state
                    .bundle
                    .clone()
                    .map(|b| (b, head.compute_bundle.clone()))
            })
            .unwrap_or_else(|| (app.bundle.clone(), app.compute_bundle.clone()));
        let prepared = match self.prepared_for(&bundle).await {
            Ok(p) => Ok(p),
            Err(e) if e.code == BAD_BUNDLE => Err(format!("component refused: {}", e.message)),
            Err(e) => return Err(e),
        };
        let owner = Caller::Account {
            account: app.owner.clone(),
        };
        let args = args_bytes(&app.init_args);
        if args.len() > MAX_ARGS_BYTES {
            return Err(args_too_large());
        }
        let mut timed_out = false;
        let mut not_stored = None;
        let mut persisted = Stored::default();
        let meter = self.meter(&app.app_id, &bundle);
        let p = g
            .propose_led_staged(
                |stage, leadership| {
                    let (m, applied) = match stage {
                        Stage::Read(m, applied) => (m, applied),
                        Stage::Run(run) => {
                            let LoggedRun {
                                state,
                                applied,
                                base_index,
                                ts_ms,
                                id_term,
                                id_seq,
                                runs,
                                ..
                            } = run;
                            let ran = match &prepared {
                                Ok(prepared) => self.run_logged(
                                    &meter,
                                    prepared,
                                    &app.app_id,
                                    state,
                                    applied,
                                    Invocation {
                                        kind: InvocationKind::Init,
                                        method: "init".into(),
                                        args: args.clone(),
                                        caller: crate::types::host_caller(&owner),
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
                                        compute_component: compute_bundle.is_some(),
                                        ..RunExtras::default()
                                    },
                                ),
                                Err(why) => Ran {
                                    outcome: Outcome::trap(TrapKind::Fault, why),
                                    blobs: Vec::new(),
                                    _pending: None,
                                    read_set: None,
                                    opened: Vec::new(),
                                    from: Vec::new(),
                                },
                            };
                            let mut outcome = ran.outcome;
                            if outcome.is_retryable() {
                                // A retryable run is not logged: reconcile runs init again.
                                timed_out = true;
                                return Staged::Done(Proposal::Reply(Vec::new()));
                            }
                            timed_out = false;
                            // A component the engine refused never ran.
                            if prepared.is_ok() {
                                self.price(&mut outcome.usage);
                            }
                            let cmd = ComponentCmd::Init {
                                bundle: bundle.clone(),
                                compute_bundle: compute_bundle.clone(),
                                job_delivery: prepared
                                    .as_ref()
                                    .ok()
                                    .and_then(|p| p.abi.job_delivery_method().map(str::to_owned)),
                                base_index,
                                ts_ms,
                                id_term,
                                id_seq,
                                outcome: Box::new(outcome),
                            };
                            return Staged::Done(
                                match self.logged_entry(&app.app_id, cmd, &ran.blobs) {
                                    Ok((entry, stored)) => {
                                        persisted = stored;
                                        Proposal::Append(entry)
                                    }
                                    Err(e) => {
                                        not_stored = Some(e);
                                        Proposal::Reply(Vec::new())
                                    }
                                },
                            );
                        }
                    };
                    not_stored = None;
                    if m.state.initialized || m.state.init_error.is_some() {
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    let ts_ms = self.stamp(m);
                    let (id_term, id_seq) =
                        self.next_id(g.id(), leadership.term, &m.state.component.head);
                    Staged::Run(LoggedRun {
                        state: (m.view(), m.blob_view()),
                        applied,
                        base_index: m.state.last_index,
                        ts_ms,
                        id_term,
                        id_seq,
                        runs: m.runs_provider(None),
                        compute_component: m.state.component.head.compute_bundle.is_some(),
                        secrets: m.instance_secrets(),
                        egress_epoch: m.state.component.blobs.egress_epoch(),
                        unreferenced: 0,
                        event_budget: None,
                    })
                },
                crate::node::system_write_deadline(),
            )
            .await
            .map_err(|e| {
                self.discard_failed(&app.app_id, std::mem::take(&mut persisted), &e);
                status_of(&e)
            })?;
        if timed_out {
            return Err(timeout_error());
        }
        if let Some(e) = not_stored {
            return Err(e);
        }
        if !p.appended {
            return Err(ApiError::conflict("already initialized"));
        }
        let a: Applied =
            serde_json::from_slice(&p.output).map_err(|e| ApiError::internal(&e.to_string()))?;
        let call_units = persisted.call_units;
        if recorded_nothing(&a) {
            self.discard(&app.app_id, persisted);
        }
        let a = to_host_applied(a);
        self.count_conflict(&a);
        if prepared.is_ok() && !a.conflict {
            self.usage.called(&meter, RunKind::Mutation);
            self.usage
                .add_call_units(&meter, RunKind::Mutation, call_units);
        }
        Ok(a)
    }

    /// The first entry of a compute-only app's group: it names no app component, so nothing runs;
    /// the entry only gives the group its executor, which holds files and runs.
    async fn init_compute_only(
        &self,
        g: &Group<AppMachine>,
        app: &AppRecord,
    ) -> Result<crate::app::Applied, ApiError> {
        let p = g
            .propose_led(
                |m, _, leadership| {
                    if m.state.initialized || m.state.init_error.is_some() {
                        return Proposal::Reply(Vec::new());
                    }
                    let (id_term, id_seq) =
                        self.next_id(g.id(), leadership.term, &m.state.component.head);
                    let mut cmd = ComponentCmd::Init {
                        bundle: app.bundle.clone(),
                        compute_bundle: app.compute_bundle.clone(),
                        job_delivery: None,
                        base_index: m.state.last_index,
                        ts_ms: self.stamp(m),
                        id_term,
                        id_seq,
                        outcome: Box::default(),
                    };
                    Proposal::Append(entry_bytes(&mut cmd).0)
                },
                crate::node::system_write_deadline(),
            )
            .await
            .map_err(|e| status_of(&e))?;
        if !p.appended {
            return Err(ApiError::conflict("already initialized"));
        }
        let a: Applied =
            serde_json::from_slice(&p.output).map_err(|e| ApiError::internal(&e.to_string()))?;
        Ok(to_host_applied(a))
    }

    /// One round of timer ticks, every [`TIMER_POLL`]: for each component
    /// app group this node leads, a task proposes the due ticks, unless the
    /// previous round for that app is still running.
    pub fn tick_timers(self: &Arc<Self>) {
        let led = self.led_component_groups();
        for (group, g) in led {
            let Ok(mut ticking) = self.ticking.lock() else {
                return;
            };
            if !ticking.insert(group) {
                continue;
            }
            drop(ticking);
            let node = Arc::clone(self);
            self.spawn_until_stopped(async move {
                node.tick_app(&g).await;
                if let Ok(mut t) = node.ticking.lock() {
                    let _was = t.remove(&group);
                }
            });
        }
    }

    /// The component app groups this node leads.
    pub(super) fn led_component_groups(&self) -> Vec<(GroupId, Arc<Group<AppMachine>>)> {
        self.apps
            .read()
            .map(|a| {
                a.iter()
                    .filter(|(_, g)| g.status().is_leader && !g.installing())
                    .filter(|(_, g)| {
                        g.read_local(|m, _| m.state.executor() == Some(Executor::Component))
                    })
                    .map(|(id, g)| (*id, Arc::clone(g)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Propose the latest due slot of each of the app's timers not yet applied
    /// (one catch-up tick for a gap). Nothing runs before the app is initialized; forgotten blobs are
    /// collected for every app, a compute-only one included.
    async fn tick_app(&self, g: &Arc<Group<AppMachine>>) {
        self.sweep_files(g).await;
        let id = g.read_local(|m, _| m.app_id.clone());
        if self.sys(|s| {
            s.apps
                .records
                .get(&id)
                .is_none_or(|a| !a.components.is_app())
        }) {
            return;
        }
        let Some((app_id, bundle, install, applied)) = g.read_local(|m, _| {
            let bundle = m.state.bundle.clone().filter(|_| m.state.initialized)?;
            Some((
                m.app_id.clone(),
                bundle,
                m.state.component.head.install_ts_ms,
                m.state.component.head.timers.clone(),
            ))
        }) else {
            return;
        };
        let Ok(prepared) = self.prepared_behind(&bundle).await else {
            return;
        };
        self.deliver_xcalls(g, &app_id, &prepared).await;
        self.deliver_job_files(g, &app_id).await;
        self.start_actions(g, &app_id, &prepared);
        let now = self.clock.now_ms();
        for (timer, method) in &prepared.abi.methods {
            if method.kind != MethodKind::Timer {
                continue;
            }
            let Some(slot) = method
                .every
                .and_then(|every| due_slot(install, every, now))
                .filter(|slot| applied.get(timer).is_none_or(|last| last < slot))
            else {
                continue;
            };
            // A tick may read its organization's roles and teams. Behind, none runs: the next
            // poll finds the slot still due.
            if !self.caught_up_for(&app_id, None, None).await {
                return;
            }
            if let Err(e) = self.tick(g, &app_id, &prepared, timer, slot).await {
                debug!(app = %app_id, timer, slot, error = %e, "tick not proposed");
            }
        }
    }

    /// Whether `group` was last checked at least `every_ms` ago, and notes this check.
    fn sweep_check_due(&self, group: GroupId, every_ms: u64) -> bool {
        let now = self.clock.now_ms();
        let Ok(mut checked) = self.swept.lock() else {
            return false;
        };
        let due = checked
            .get(&group)
            .is_none_or(|last| last.saturating_add(every_ms) <= now);
        if due {
            let _prev = checked.insert(group, now);
        }
        due
    }

    /// Collects the bytes of the files the app forgot, which gives their quota back, and logs a
    /// sweep when files are due for release: for every component app, a compute-only one too.
    async fn sweep_files(&self, g: &Group<AppMachine>) {
        let (collect, every_ms) =
            g.read_local(|m, _| (m.state.component.head.collect.clone(), m.sweep_every_ms()));
        if !collect.is_empty() {
            self.collect_component_blobs(g, collect).await;
        }
        if !self.sweep_check_due(g.id(), every_ms) {
            return;
        }
        let logged = g
            .propose_led(
                |m, _, _| {
                    let ts_ms = self.stamp(m);
                    #[cfg(feature = "testing")]
                    let _scan = self.probes.sweep_scans.fetch_add(1, Ordering::Relaxed);
                    if !m.state.initialized || !m.sweep_due(ts_ms) {
                        return Proposal::Reply(Vec::new());
                    }
                    Proposal::Append(crate::component::encode_entry(&ComponentCmd::Sweep {
                        ts_ms,
                    }))
                },
                crate::node::app_write_deadline(),
            )
            .await;
        if let Err(e) = logged {
            debug!(error = %e, "sweep not logged; tried again next round");
        }
    }

    /// Run `timer` for `slot` on this node, the app group's leader, and log it.
    /// A tick that times out is not logged: the next poll proposes the
    /// same slot again, unless a later one is due by then.
    async fn tick(
        &self,
        g: &Group<AppMachine>,
        app_id: &str,
        prepared: &Prepared,
        timer: &str,
        slot: u64,
    ) -> Result<(), WriteError> {
        let meter = self.meter(app_id, &prepared.hash);
        let mut persisted = Stored::default();
        // What each run that timed out used, a rebuild's included: a rebuild burns fuel again
        // and does not give back what the run before it burned.
        let mut timed_out = Vec::new();
        let egress_fenced = self.egress_fenced(app_id, &prepared.hash).await;
        let proposed = g
            .propose_led_staged(|stage, leadership| {
                let (m, applied) = match stage {
                    Stage::Read(m, applied) => (m, applied),
                    Stage::Run((run, previous_ms)) => {
                        let LoggedRun {
                            state,
                            applied,
                            base_index,
                            ts_ms,
                            id_term,
                            id_seq,
                            runs,
                            compute_component,
                            secrets,
                            egress_epoch,
                            event_budget,
                            ..
                        } = run;
                        let ran = self.run_logged(
                            &meter,
                            prepared,
                            app_id,
                            state,
                            applied,
                            Invocation {
                                kind: InvocationKind::Timer,
                                method: timer.to_owned(),
                                args: Vec::new(),
                                caller: calimero_app_host::Caller::System,
                                entry_ts_ms: ts_ms,
                                id_term,
                                id_seq,
                                seed: calimero_identity::random::<32>(),
                                timer: Some(TimerCtx {
                                    scheduled_ms: slot,
                                    previous_ms,
                                }),
                                compute: None,
                            },
                            RunExtras {
                                ahead: None,
                                key: Some(format!("tick:{timer}:{slot}")),
                                outbound: true,
                                runs: Some(runs),
                                compute_component,
                                read_only: false,
                                via: None,
                                max_usage: None,
                                secrets,
                                egress_epoch,
                                egress_fenced,
                                xcall_budget: None,
                                read_set: false,
                                body: None,
                                received: Vec::new(),
                                attempt: false,
                            },
                        );
                        let mut outcome = ran.outcome;
                        if outcome.is_retryable() {
                            debug!(app = %app_id, timer, slot, "tick hit its wall clock or the node was unavailable; proposed again");
                            if outcome.timed_out() {
                                timed_out.push(outcome.usage);
                            }
                            return Staged::Done(Proposal::Reply(Vec::new()));
                        }
                        self.price(&mut outcome.usage);
                        let cmd = ComponentCmd::Tick(Box::new(TickEntry {
                            timer: timer.to_owned(),
                            scheduled_ms: slot,
                            previous_ms,
                            ts_ms,
                            base_index,
                            id_term,
                            id_seq,
                            outcome,
                            event_budget,
                        }));
                        return Staged::Done(match self.logged_entry(app_id, cmd, &ran.blobs) {
                            Ok((entry, stored)) => {
                                persisted = stored;
                                Proposal::Append(entry)
                            }
                            Err(e) => {
                                debug!(app = %app_id, timer, slot, error = %e, "tick files not stored; proposed again");
                                Proposal::Reply(Vec::new())
                            }
                        });
                    }
                };
                // An upgrade applied since the round read the ABI: the next poll
                // reads the new one.
                if m.tick_applied(timer, slot)
                    || m.state.bundle.as_deref() != Some(prepared.hash.as_str())
                {
                    return Staged::Done(Proposal::Reply(Vec::new()));
                }
                let previous_ms = m.state.component.head.timers.get(timer).copied();
                let ts_ms = self.stamp(m);
                let (id_term, id_seq) =
                    self.next_id(g.id(), leadership.term, &m.state.component.head);
                Staged::Run((LoggedRun {
                    state: (m.view(), m.blob_view()),
                    applied,
                    base_index: m.state.last_index,
                    ts_ms,
                    id_term,
                    id_seq,
                    runs: m.runs_provider(None),
                    compute_component: m.state.component.head.compute_bundle.is_some(),
                    secrets: m.instance_secrets(),
                    egress_epoch: m.state.component.blobs.egress_epoch(),
                    unreferenced: 0,
                    event_budget: self.event_budget(m),
                }, previous_ms))
            }, crate::node::app_write_deadline())
            .await;
        // A tick that was retryable (wall clock or node unavailable) was not logged and runs
        // again; what each run that timed out used is logged on its own, whatever the proposal
        // came to.
        for usage in timed_out {
            self.log_unlogged_run(g, &meter, RunKind::FollowUp, usage)
                .await;
        }
        let p = proposed
            .inspect_err(|e| self.discard_failed(app_id, std::mem::take(&mut persisted), e))?;
        if p.appended {
            self.usage.called(&meter, RunKind::FollowUp);
            let applied: Applied = serde_json::from_slice(&p.output)
                .map_err(|e| WriteError::Unavailable(e.to_string()))?;
            if !applied.conflict {
                self.usage
                    .add_call_units(&meter, RunKind::FollowUp, persisted.call_units);
            }
            if recorded_nothing(&applied) {
                self.discard(app_id, persisted);
            }
        }
        Ok(())
    }

    /// What the logged cluster version lets a call's entry carry: `rows_on` whether it brings
    /// `CallEgressRows`, `page_key` whether the key's class may be read past `page:`
    /// (`PageKeyRetention`), `ring_events` whether a `node:` key's record may point at the
    /// event ring (`RingReplayEvents`). The system leader's background raise activates them.
    fn call_entry_gates(&self, req: &CallRequest) -> EntryGates {
        let page_key = (req.idempotency_key.as_deref())
            .is_some_and(|k| k.starts_with(crate::idempotency::PAGE_KEY_PREFIX))
            && self.feature_logged(Feature::PageKeyRetention);
        EntryGates {
            rows_on: self.feature_logged(Feature::CallEgressRows),
            page_key,
            ring_events: self.feature_logged(Feature::RingReplayEvents),
        }
    }

    /// The event byte limit the next entry of `m`'s app stamps: once the logged cluster version
    /// brings it, and until the app's state holds it.
    fn event_budget(&self, m: &AppMachine) -> Option<u64> {
        m.event_budget_to_stamp()
            .filter(|_| self.feature_logged(Feature::EventByteBudget))
    }

    /// The event byte limit a restored app starts with, if its backup has none.
    pub(crate) fn seeded_event_budget(&self) -> Option<u64> {
        self.feature_logged(Feature::EventByteBudget)
            .then_some(crate::app::EVENT_RING_BYTES)
    }

    /// Run a component's call on this node, which must be the app group's leader; with the files
    /// its run opened, which a call that did not run (a replay, a refusal) has none of. `charged`
    /// is set once the call has been counted among its caller's egress starts, whatever number
    /// of runs it takes.
    async fn call_local_component(
        &self,
        g: &Group<AppMachine>,
        req: &CallRequest,
        charged: &AtomicBool,
    ) -> Result<(Applied, Opened), LocalError> {
        let bundle = g
            .read_local(|m, _| m.component_bundle())
            .ok_or_else(|| WriteError::Unavailable("the app is not initialized yet".into()))?;
        let prepared = self
            .prepared_for(&bundle)
            .await
            .map_err(|e| WriteError::Unavailable(e.message))?;
        self.prepare_linked(&req.app_id).await;
        // Another node leads: it may be caught up where this one is not, so it is asked first.
        if !g.status().is_leader {
            let leader = g.leader().await;
            return Err(WriteError::NotLeader { leader }.into());
        }
        // A client is told at once; the node's own work is tried again.
        let behind = || match req.sys_index {
            Some(_) => LocalError::Refused(crate::node::not_caught_up()),
            None => WriteError::Unavailable("not caught up to judge this call".into()).into(),
        };
        // The caller's standing (org role, teams, read-only rows) is read below, from root and
        // from the app's organization, and a run may read anyone's: never from copies older than
        // those its gate judged it on (`CallRequest::sys_index`, `CallRequest::org_index`), nor,
        // for an action, a delivery or a call as the app, which carry none, than a round run now.
        if !self
            .caught_up_for(&req.app_id, req.sys_index, req.org_index)
            .await
        {
            return Err(behind());
        }
        #[cfg(feature = "testing")]
        files::checkpoint(&self.probes.judge_hold).await;
        let app = self.app_here(&req.app_id);
        if self.left_for(&req.app_id, g.id()) {
            return Err(WriteError::Unavailable(crate::node::ANOTHER_GROUP.into()).into());
        }
        #[cfg(feature = "testing")]
        if matches!(req.caller, Caller::Visitor { .. }) && req.body.is_some() {
            crate::testing::park_visitor_body(&self.config.data_dir).await;
        }
        // A visitor's link is judged again here, on the state the round covers: revoked,
        // expired or turned off since the gate, it admits nobody.
        let visitor_out = match &req.caller {
            Caller::Visitor { link, .. } => {
                let app = self.authoritative_app(&req.app_id);
                app.is_none_or(|a| self.admitting_link(&a, link).is_none())
            }
            _ => false,
        };
        let reached = match (&app, req.caller.account()) {
            (Some(app), Some(account)) => {
                crate::api::reaches(self, app, Some(account), req.site.as_ref())
            }
            _ => true,
        };
        if visitor_out || !reached {
            // Left its organization since the wait above: not judged yet, so not refused for good.
            if (app.as_ref()).is_some_and(|a| crate::api::own_record(self, a).is_none()) {
                return Err(behind());
            }
            // Its body was stored for a link that admitted it: refused as the gate refuses one.
            if visitor_out && app.is_some() && req.body.is_some() {
                return Err(LocalError::Refused(crate::node::link_no_longer_admits()));
            }
            let unreached = Applied::unlogged(
                g.applied(),
                Outcome {
                    status: Status::AppError,
                    error: Value::String(NOT_REACHED.into()),
                    ..Outcome::default()
                },
            );
            return Ok((unreached, Opened::fresh()));
        }
        let held = req
            .body
            .as_ref()
            .filter(|b| body_refusal(&prepared, &req.method, b).is_none());
        if let (Some(app), Some(body)) = (&app, held) {
            // The body was stored on a majority, which need not have this follower.
            let status = g.status();
            if !status.is_leader {
                let leader = status.leader.and_then(|id| {
                    self.sys(|s| s.fleet.nodes.get(&id).map(|n| (id, n.addr.clone())))
                });
                return Err(LocalError::Write(WriteError::NotLeader { leader }));
            }
            if let Caller::Visitor { link, .. } = &req.caller {
                self.visitor_body_refusal(&prepared, req, link, body)
                    .map_err(LocalError::Refused)?;
            }
            self.hold_body(app, &req.caller, body)
                .await
                .map_err(LocalError::Refused)?;
            self.place_segments(&req.app_id, &unlisted(g, [body]), files::PUSH_WAIT)
                .await
                .map_err(|_| LocalError::Refused(bytes_unavailable()))?;
        }
        // A read-only member's call runs, but one that would write keys or emit
        // events is refused (v1 discarded such writes; a client is told).
        let read_only = match &app {
            Some(app) => crate::api::read_only_in(self, app, req.caller.account()),
            None => false,
        };
        // A developer over its daily fuel cap (`max_fuel_per_developer_per_day`) is
        // refused before a client's call, a delivered xcall or a synchronous xcall runs;
        // a retry of a call that committed still replays, below. An action's own calls
        // are not refused: the action was started by a call that was checked, as an event
        // handler's run is.
        let over_quota = match &app {
            Some(app) if req.action.is_none() => self.fuel_quota_refusal(app),
            _ => None,
        };
        // A delivered xcall only within one organization (or one owner's personal apps),
        // judged again here on this replica's system state.
        let source = req
            .xcall
            .as_ref()
            .map(|from| from.source.as_str())
            .or(req.sync_from.as_deref());
        if let Some(source) = source {
            if !self.sys(|s| same_boundary(s, source, &req.app_id)) {
                return Err(LocalError::Refused(app_refusal("Forbidden")));
            }
            self.xcall_egress(source, &req.app_id)
                .map_err(LocalError::Refused)?;
        }
        // A delivery refused below brings no bytes here.
        let refs_held = match &app {
            Some(app) if self.refs_refusal(&prepared, req).is_none() => {
                let new = unlisted(g, &req.refs);
                if let Some(voters) = &req.refs_on {
                    self.note_placed(&req.app_id, &new, voters);
                }
                self.hold_refs(app, &req.refs).await
                    && (!g.status().is_leader
                        || (self
                            .place_segments(&req.app_id, &new, files::PUSH_WAIT)
                            .await)
                            .is_ok())
            }
            _ => false,
        };
        let kind = if source.is_some() {
            InvocationKind::XcallDeliver
        } else {
            InvocationKind::Call
        };
        let args = args_bytes(&req.args);
        let mut refused = None;
        let meter = self.meter(&req.app_id, &bundle);
        let mut answered = false;
        let mut persisted = Stored::default();
        let mut opened = Opened::fresh();
        let mut replayed = false;
        // The run that built the entry, and when the entry was proposed: a logged
        // call's two phases (`calimero_call_phase_duration_seconds`).
        let mut ran_for = None;
        let mut proposed_at = None;
        let mut moved_runs = false;
        // What each run that timed out used: not logged as the call, logged on its own after
        // it. A rebuild (a reply built ahead of the log, or on a state older than the read
        // index) runs the call again and burns fuel again, and does not give back what the run
        // before it burned, so every run is kept.
        let mut timed_out = Vec::new();
        // Whether the last build's reply logs them: in its own turn, so its answer does not wait
        // for the runs queued behind it.
        let mut usage_logged = false;
        let egress_fenced = self.egress_fenced(&req.app_id, &bundle).await;
        let gates = self.call_entry_gates(req);
        let mut build = |stage: Stage<'_, AppMachine, LoggedRun>, basis: Basis| {
            let leadership = basis.leadership;
            let (m, applied) = match stage {
                Stage::Read(m, applied) => (m, applied),
                Stage::Run(run) => {
                    let LoggedRun {
                        state,
                        applied,
                        base_index,
                        ts_ms,
                        id_term,
                        id_seq,
                        runs,
                        compute_component,
                        secrets,
                        egress_epoch,
                        unreferenced,
                        event_budget,
                    } = run;
                    let starts_action = prepared
                        .abi
                        .methods
                        .get(&req.method)
                        .is_some_and(|m| matches!(m.kind, MethodKind::Action { .. }));
                    // A body held already is charged already: its entry only makes it the app's.
                    let body_held = req.body.as_ref().is_some_and(|b| {
                        parse_hex32(&b.mark.id).is_some_and(|id| state.1.contains_key(&id))
                    });
                    // Refs held already are charged already: its entry only adds their sources.
                    let received: Vec<CallBody> = (req.refs.iter())
                        .map(|b| CallBody {
                            known: parse_hex32(&b.mark.id)
                                .is_some_and(|id| state.1.contains_key(&id)),
                            ..b.clone()
                        })
                        .collect();
                    let new = received.iter().filter(|b| !b.known).count();
                    // Judged past the replay: one of a call that committed needs no bytes.
                    if new > 0 && !refs_held {
                        refused = Some(files::files_unavailable());
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    let records = Arc::clone(&state.1);
                    let (max_blobs, backlog) = self.received_limits();
                    if new > 0 && over_blob_limit(max_blobs, state.1.len(), new) {
                        refused = Some(ApiError::new(
                            429,
                            "QUOTA_EXCEEDED",
                            "the app holds as many blobs as it may",
                        ));
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    let overflows = received.iter().any(|b| {
                        parse_hex32(&b.mark.id)
                            .is_some_and(|id| sources_overflow(&state.1, &id, &b.sources))
                    });
                    if overflows {
                        refused = Some(ApiError::new(
                            429,
                            "QUOTA_EXCEEDED",
                            "a file may come from only so many apps",
                        ));
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    if new > 0 && unreferenced.saturating_add(new) > backlog {
                        refused = Some(ApiError::new(
                            429,
                            "QUOTA_EXCEEDED",
                            "the sending app has as many refs here as it may leave unreferenced",
                        ));
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    // The voters changed since the push: tried again, which pushes outside this lock.
                    let segments = unlisted(g, req.body.iter().chain(&req.refs));
                    if !self.is_placed(&req.app_id, &segments) {
                        return Staged::Done(run_again(applied));
                    }
                    let ran = if starts_action {
                        // Started, not run here: logged as started, run by the action runner.
                        // Named as an action a run starts is (`HostCore::start_action`).
                        let id = calimero_app_host::action_id(
                            &crate::backup::app_mac_key(&self.cluster_key, &req.app_id),
                            &format!("{id_term}.{id_seq}.0"),
                        );
                        Ran {
                            outcome: Outcome {
                                status: Status::Ok,
                                result: json!({ "actionId": id }),
                                actions: vec![crate::component::action::ActionOut {
                                    id,
                                    method: req.method.clone(),
                                    args: req.args.clone(),
                                }],
                                ..Outcome::default()
                            },
                            blobs: Vec::new(),
                            _pending: None,
                            read_set: None,
                            opened: Vec::new(),
                            from: Vec::new(),
                        }
                    } else {
                        let started = Instant::now();
                        // Built ahead of the log, the run reaches no other app and sends no
                        // request: it rests on calls not yet committed.
                        let ahead = basis.ahead.then(|| Arc::new(AtomicBool::new(false)));
                        let ran = self.run_logged(
                            &meter,
                            &prepared,
                            &req.app_id,
                            state,
                            applied,
                            Invocation {
                                kind,
                                method: req.method.clone(),
                                args: args.clone(),
                                caller: crate::types::host_caller(&req.caller),
                                entry_ts_ms: ts_ms,
                                id_term,
                                id_seq,
                                seed: calimero_identity::random::<32>(),
                                timer: None,
                                compute: None,
                            },
                            RunExtras {
                                ahead: ahead.clone(),
                                // The caller is part of the key: two callers' calls under the
                                // same key are two calls of the target.
                                key: Some(format!(
                                    "call:{}:{}",
                                    // SAFETY: guaranteed by `Caller`'s shape (an enum of
                                    // strings); an empty caller would merge two callers' keys.
                                    serde_json::to_string(&req.caller)
                                        .expect("a caller always serializes"),
                                    req.idempotency_key.as_deref().unwrap_or_default()
                                )),
                                // A read-only member's run reaches no outbound host, and
                                // views other apps without calling them.
                                outbound: !read_only,
                                read_only,
                                runs: Some(runs),
                                compute_component,
                                via: req.via.clone(),
                                max_usage: req.max_usage,
                                secrets,
                                egress_epoch,
                                egress_fenced,
                                xcall_budget: req
                                    .xcall
                                    .as_ref()
                                    .and_then(|x| x.budget)
                                    .or(req.chain_budget),
                                read_set: false,
                                body: req.body.clone(),
                                // A delivery names its file even when the app holds those bytes already.
                                received: (received.iter())
                                    .filter(|b| !b.known || req.delivery.is_some())
                                    .cloned()
                                    .collect(),
                                attempt: false,
                            },
                        );
                        ran_for = Some(started.elapsed());
                        if ahead.is_some_and(|a| a.load(Ordering::Acquire)) {
                            // It tried to leave the group: built again on the applied state once
                            // the calls in flight committed (`propose_pipelined` builds a reply
                            // made ahead of the log again), where the effect is real.
                            return Staged::Done(Proposal::Reply(Vec::new()));
                        }
                        ran
                    };
                    // A trap carries no app data, so no file's bytes.
                    let sent = ran.outcome.status.carries_app_data();
                    let egressed = app
                        .as_ref()
                        .filter(|_| sent)
                        .and_then(|app| self.egressed_by_call(app, req, &ran.opened));
                    if let Err(e) = require_row_logged(egressed.is_some(), gates.rows_on) {
                        refused = Some(e);
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    if let Some(e) = egressed
                        .as_ref()
                        .and_then(|row| call_row_refusal(row, &req.caller))
                    {
                        refused = Some(e);
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    if egressed.is_some() && !charged.load(Ordering::Acquire) {
                        // Counted before the entry exists, so a flood of calls writes no rows.
                        if let Err(e) = self.charge_egress_start(&req.app_id, &req.caller) {
                            refused = Some(e);
                            return Staged::Done(Proposal::Reply(Vec::new()));
                        }
                        charged.store(true, Ordering::Release);
                    }
                    let any = sent && !ran.opened.is_empty();
                    opened = Opened {
                        files: any.then(|| ran.opened.clone()),
                        from: any.then(|| ran.from.clone()),
                        logged: egressed.is_some(),
                        judged: true,
                    };
                    let mut outcome = ran.outcome;
                    outcome.charge_job_copies(&records);
                    // A retryable run (wall clock or node unavailable) is not logged and does not spend the
                    // key.
                    if outcome.is_retryable() {
                        if outcome.timed_out() && outcome.usage != RunUsage::default() {
                            let mut usage = outcome.usage;
                            self.price(&mut usage);
                            timed_out.push(usage);
                        }
                        usage_logged = true;
                        let a = Applied::unlogged(applied, outcome);
                        return Staged::Done(Proposal::ReplyAfter {
                            output: crate::app::applied_bytes(a.index, &a),
                            entries: self.unlogged_runs(ts_ms, &timed_out),
                        });
                    }
                    answered = true;
                    moved_runs = moves_runs(&outcome);
                    // A view reached through a call (an API node that read an older ABI)
                    // still may not write for a read-only member. Events and files are
                    // logged side effects too: an emit-only run is refused like
                    // one that writes keys.
                    if read_only && writes(&outcome) {
                        return Staged::Done(Proposal::Reply(crate::app::applied_bytes(
                            applied,
                            &read_only_refusal(applied),
                        )));
                    }
                    self.price(&mut outcome.usage);
                    let body = (req.body.clone())
                        .filter(|_| outcome.status == Status::Ok && !starts_action)
                        .map(|b| CallBody {
                            known: body_held,
                            ..b
                        });
                    let received = if outcome.status == Status::Ok {
                        received
                    } else {
                        Vec::new()
                    };
                    let cmd = ComponentCmd::Call(Box::new(CallEntry {
                        method: req.method.clone(),
                        args: req.args.clone(),
                        caller: req.caller.clone(),
                        idempotency_key: req.idempotency_key.clone(),
                        consent: req.consent.clone(),
                        ts_ms,
                        base_index,
                        id_term,
                        id_seq,
                        outcome,
                        xcall: req.xcall.clone(),
                        delivery: req.delivery.clone(),
                        base_digest: Some(hex::encode(basis.digest)),
                        body,
                        received,
                        body_hash: body_hash(req),
                        egressed,
                        opened: opened.from.clone().filter(|_| gates.rows_on),
                        page_key: gates.page_key,
                        judged: gates.rows_on,
                        ring_events: gates.ring_events,
                        event_budget,
                        via: req.via.clone(),
                        max_usage: req.max_usage,
                    }));
                    // The files are on a majority of the replicas before the entry that marks
                    // them is proposed; if not, nothing is logged and the key is not spent.
                    return Staged::Done(match self.logged_entry(&req.app_id, cmd, &ran.blobs) {
                        Ok((entry, stored)) => {
                            persisted = stored;
                            proposed_at = Some(Instant::now());
                            Proposal::Append(entry)
                        }
                        Err(e) => {
                            answered = false;
                            refused = Some(e);
                            Proposal::Reply(Vec::new())
                        }
                    });
                }
            };
            usage_logged = false;
            refused = None;
            answered = false;
            replayed = false;
            opened = Opened::fresh();
            moved_runs = false;
            ran_for = None;
            proposed_at = None;
            // A retry of a call that committed is its recorded answer, whatever
            // the bundle runs now: the replay comes before the ABI check.
            if let Some(key) = &req.idempotency_key {
                if let Some(spent) = m.component_record(&req.caller, key) {
                    let sent = body_hash(req);
                    if let Err(e) = may_replay(&spent, sent.as_deref(), &req.method, &req.args) {
                        refused = Some(e);
                        return Staged::Done(Proposal::Reply(Vec::new()));
                    }
                    // The replay is judged on the apps the saved answer's files came from.
                    opened = Opened::of_record(&spent);
                    replayed = true;
                    let prev = spent.applied;
                    return Staged::Done(Proposal::Reply(crate::app::applied_bytes(
                        prev.index, &prev,
                    )));
                }
            }
            // A message applied here already answers as delivered (the target keeps the
            // highest message it applied from each source).
            if let Some(from) = &req.xcall {
                if m.state.component.head.xcall.seen(from) {
                    let seen = Applied::unlogged(
                        applied,
                        Outcome {
                            status: Status::Ok,
                            ..Outcome::default()
                        },
                    );
                    return Staged::Done(Proposal::Reply(crate::app::applied_bytes(
                        seen.index, &seen,
                    )));
                }
            }
            if let Some(e) = &over_quota {
                refused = Some(e.clone());
                return Staged::Done(Proposal::Reply(Vec::new()));
            }
            // An upgrade applied since the checks: run it again on the new bundle.
            if m.state.bundle.as_deref() != Some(bundle.as_str()) {
                return Staged::Done(run_again(applied));
            }
            // The ABI checks again, against the bundle this replica runs.
            if let Err(e) = abi_check(
                &prepared,
                &req.method,
                &req.caller,
                false,
                req.consent.is_some(),
                req.action.is_some(),
                false,
                req.delivery.is_some(),
            ) {
                refused = Some(e);
                return Staged::Done(Proposal::Reply(Vec::new()));
            }
            if let Some(e) = delivery_refusal(m, req) {
                refused = Some(e);
                return Staged::Done(Proposal::Reply(Vec::new()));
            }
            // The body the API node forwarded is judged again against the bundle this leader runs.
            if let Some(e) = req
                .body
                .as_ref()
                .and_then(|b| body_refusal(&prepared, &req.method, b))
            {
                refused = Some(e);
                return Staged::Done(Proposal::Reply(Vec::new()));
            }
            if let Some(e) = self.refs_refusal(&prepared, req) {
                refused = Some(e);
                return Staged::Done(Proposal::Reply(Vec::new()));
            }
            // A read-only member reaches views only: any other method is refused
            // before it runs, so no run burns the developer's fuel uncounted.
            let view = prepared
                .abi
                .methods
                .get(&req.method)
                .is_some_and(|m| m.kind == MethodKind::View);
            if read_only && !view {
                return Staged::Done(Proposal::Reply(crate::app::applied_bytes(
                    applied,
                    &read_only_refusal(applied),
                )));
            }
            let ts_ms = self.stamp(m);
            let (id_term, id_seq) = self.next_id(g.id(), leadership.term, &m.state.component.head);
            Staged::Run(LoggedRun {
                state: (m.view(), m.blob_view()),
                applied,
                base_index: m.state.last_index,
                ts_ms,
                id_term,
                id_seq,
                runs: m.runs_provider(None),
                compute_component: m.state.component.head.compute_bundle.is_some(),
                secrets: m.instance_secrets(),
                egress_epoch: m.state.component.blobs.egress_epoch(),
                unreferenced: {
                    let sender = (req
                        .xcall
                        .as_ref()
                        .map(|from| format!("app:{}", from.source)))
                    .or_else(|| {
                        req.delivery
                            .as_ref()
                            .map(|from| format!("job:{}", from.job))
                    });
                    sender.map_or(0, |s| m.state.component.blobs.unreferenced_from(&s))
                },
                event_budget: self.event_budget(m),
            })
        };
        #[cfg(feature = "testing")]
        files::checkpoint(&self.probes.propose_hold).await;
        // Built before the calls ahead of it commit; every replica refuses such a call on a
        // state it did not run on (`CallEntry::base_digest`).
        let proposed = g
            .propose_pipelined(&mut build, crate::node::app_write_deadline())
            .await;
        match &proposed {
            Ok(p) if usage_logged => {
                for (usage, _) in timed_out.iter().zip(&p.left).filter(|(_, logged)| **logged) {
                    self.usage
                        .add_call_units(&meter, RunKind::Mutation, usage.call_units);
                }
            }
            _ => {
                for usage in timed_out {
                    self.log_unlogged_run(g, &meter, RunKind::Mutation, usage)
                        .await;
                }
            }
        }
        let p = proposed
            .inspect_err(|e| self.discard_failed(&req.app_id, std::mem::take(&mut persisted), e))?;
        if let Some(e) = refused {
            return Err(LocalError::Refused(e));
        }
        if p.appended {
            if let Some(took) = ran_for {
                crate::metrics::call_phase(CallPhase::Run, took);
            }
            if let Some(at) = proposed_at {
                crate::metrics::call_phase(CallPhase::Commit, at.elapsed());
            }
        }
        let a: Applied = serde_json::from_slice(&p.output)
            .map_err(|e| LocalError::Write(WriteError::Unavailable(e.to_string())))?;
        if p.appended && moved_runs {
            self.kick_runs();
        }
        if p.appended && a.conflict {
            let _prev = self
                .conflicts
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if p.appended && !a.conflict {
            self.usage
                .add_call_units(&meter, RunKind::Mutation, persisted.call_units);
        }
        if p.appended && recorded_nothing(&a) {
            self.discard(&req.app_id, persisted);
        }
        if answered && !a.conflict {
            self.usage.called(&meter, RunKind::Mutation);
        }
        // Only a run whose entry was logged, or a replay of one, answers with what it opened.
        if !replayed && (!(p.appended && answered) || a.conflict) {
            opened = Opened::fresh();
        }
        Ok((a, opened))
    }

    /// `app`'s usage book (what it used per UTC day), read at the app group's read
    /// index, so it counts every call acknowledged before the request arrived,
    /// whichever node answers: this node's replica once it applied the index the
    /// app's leader named ([`Self::usage_fresh_here`]), else a replica that did
    /// (`internal/usage`), else, best effort, the first replica's applied state
    /// (this node's first). An app recorded before components (SDK 0.12, no longer
    /// run) has none. See
    /// [Reads](https://calimero-network.github.io/core/protocol/reads/#usage).
    pub async fn app_usage(&self, app: &AppRecord) -> Result<UsageBook, ApiError> {
        if app.executor != Executor::Component {
            return Ok(UsageBook::default());
        }
        let here = self.replica_group(app);
        let mut leader = None;
        if let Some(g) = &here {
            match self.usage_fresh_here(app, g).await {
                Ok(book) => return Ok(book),
                Err(addr) => leader = addr,
            }
        }
        let mut stale = here.map(|g| g.read_local(|m, _| m.state.component.head.usage.clone()));
        let body = json!({ "app": app.app_id });
        let others: Vec<String> = self.sys(|s| {
            app.replicas
                .iter()
                .filter(|id| **id != self.config.node_id)
                .filter_map(|id| s.fleet.nodes.get(id).map(|n| n.addr.clone()))
                .collect()
        });
        // The leader first: it answers from its own state, with no wait to apply.
        let others = leader
            .iter()
            .cloned()
            .chain(others.into_iter().filter(|a| leader.as_ref() != Some(a)));
        for addr in others {
            let Ok(v) = self.peer_forward(&addr, "internal/usage", &body).await else {
                continue;
            };
            let Ok(book) = serde_json::from_value::<UsageBook>(v["usage"].clone()) else {
                continue;
            };
            // A peer before this release answers its applied state and no `fresh`.
            if v["fresh"].as_bool() == Some(true) {
                return Ok(book);
            }
            stale.get_or_insert(book);
        }
        stale.ok_or_else(|| ApiError::unavailable("no replica answered"))
    }

    /// `app`'s usage book from this node's replica `g` at the app group's read
    /// index: read on a confirmed leader, or on a follower once it applied the
    /// index the leader named (`internal/app/index`, as a strong view's replica
    /// does in `Node::view_once`); one heartbeat round of the app's group, no
    /// log entry. When this replica cannot answer fresh within `Config::read_wait`,
    /// the error names the leader's address, if known, to ask instead.
    pub async fn usage_fresh_here(
        &self,
        app: &AppRecord,
        g: &Group<AppMachine>,
    ) -> Result<UsageBook, Option<String>> {
        let usage = |m: &AppMachine, _: u64| m.state.component.head.usage.clone();
        match g.read_strong(usage).await {
            Ok(book) => Ok(book),
            Err(WriteError::NotLeader {
                leader: Some((id, addr)),
            }) if id != self.config.node_id && !addr.is_empty() => {
                match self.app_read_index(&addr, &app.app_id, g.id()).await {
                    Some(index) if g.wait_applied(index, self.config.read_wait).await => {
                        Ok(g.read_local(usage))
                    }
                    _ => Err(Some(addr)),
                }
            }
            Err(_) => Err(None),
        }
    }

    /// What each component app this node replicates used on `day`, by app id: what a
    /// peer asks for in [`Self::refresh_usage`].
    #[must_use]
    pub fn replicas_usage_on(&self, day: u64) -> HashMap<String, DayUsage> {
        let apps: Vec<AppRecord> = self.sys(|s| {
            s.apps
                .records
                .values()
                .filter(|a| a.executor == Executor::Component)
                .cloned()
                .collect()
        });
        apps.iter()
            .filter_map(|a| {
                let g = self.replica_group(a)?;
                let used = g.read_local(|m, _| m.state.component.head.usage.on(day));
                Some((a.app_id.clone(), used))
            })
            .collect()
    }

    /// One round of [`USAGE_REFRESH`]: ask every peer at once what the apps it
    /// replicates used today, and keep the answers. A peer that does not answer
    /// within the interval keeps its last figures. Nothing is asked while no fuel
    /// cap is set.
    pub async fn refresh_usage(&self) {
        if self.sys(|s| s.fleet.quotas.max_fuel_per_developer_per_day) == 0 {
            return;
        }
        let day = utc_day(self.clock.now_ms());
        let peers: Vec<(u64, String)> = self.sys(|s| {
            s.fleet
                .nodes
                .values()
                .filter(|n| n.id != self.config.node_id && !s.fleet.removed_nodes.contains(&n.id))
                .map(|n| (n.id, n.addr.clone()))
                .collect()
        });
        let body = json!({ "day": day });
        let answers = futures_util::future::join_all(peers.into_iter().map(|(id, addr)| {
            let body = &body;
            async move {
                let asked = self.peer_post(&addr, "internal/usage/today", body);
                let answer = match tokio::time::timeout(USAGE_REFRESH, asked).await {
                    Ok(Ok(v)) => serde_json::from_value::<HashMap<String, DayUsage>>(v).ok(),
                    Ok(Err(e)) => {
                        debug!(peer = id, error = %e, "usage not refreshed; keeping the last");
                        None
                    }
                    Err(_) => {
                        debug!(peer = id, "usage not refreshed in time; keeping the last");
                        None
                    }
                };
                (id, answer)
            }
        }))
        .await;
        let Ok(mut known) = self.peer_usage.lock() else {
            return;
        };
        if known.day != day {
            *known = PeerUsage {
                day,
                peers: HashMap::new(),
            };
        }
        for (id, answer) in answers {
            if let Some(apps) = answer {
                known.peers.entry(id).or_default().extend(apps);
            }
        }
    }

    /// What `developer`'s component apps used today (UTC, on app time), for the API:
    /// each app's book read from a replica, all apps at once. The developer
    /// is `usage::developer`'s, the identity usage is billed to: the owner of
    /// the deployment an app was created from (an organization's id, or
    /// `account:{id}`), else the app's organization or `account:{owner}`
    /// (`usage::account_payer`). An app no replica answers for counts as nothing.
    /// See [Quotas](https://calimero-network.github.io/core/protocol/limits/#quotas).
    pub async fn developer_usage_today(&self, developer: &str) -> DayUsage {
        let today = utc_day(self.clock.now_ms());
        let apps = self.developer_apps(developer);
        let days = futures_util::future::join_all(apps.iter().map(|app| async move {
            match self.app_usage(app).await {
                Ok(book) => book.on(today),
                Err(e) => {
                    debug!(app = %app.app_id, error = %e, "usage not known; counted as none");
                    DayUsage::default()
                }
            }
        }))
        .await;
        let mut total = DayUsage::default();
        for day in &days {
            total.add(day);
        }
        total
    }

    /// The component apps `developer` is billed for (`usage::Billed::of`).
    fn developer_apps(&self, developer: &str) -> Vec<AppRecord> {
        self.sys(|s| {
            s.apps
                .records
                .values()
                .filter(|a| {
                    a.executor == Executor::Component
                        && crate::usage::Billed::of(s, a).developer == developer
                })
                .cloned()
                .collect()
        })
    }

    /// `developer`'s fuel today as the cap sees it, without asking any peer: the apps
    /// this node replicates read from the replica, the others, and one whose replica installs a
    /// snapshot, from the last [`Self::refresh_usage`] (so up to [`USAGE_REFRESH`] old).
    fn developer_fuel_cached(&self, developer: &str) -> u64 {
        let today = utc_day(self.clock.now_ms());
        let apps = self.developer_apps(developer);
        // Read before the lock is taken: a read of a replica may wait for its apply.
        let here: Vec<Option<u64>> = (apps.iter())
            .map(|app| self.replica_group(app))
            .map(|g| Some(g?.read_local(|m, _| m.state.component.head.usage.on(today).fuel)))
            .collect();
        let known = self.peer_usage.lock().ok();
        (apps.iter().zip(here))
            .map(|(app, here)| {
                let there = || (known.as_ref()).map_or(0, |k| k.of(&app.app_id, today).fuel);
                here.unwrap_or_else(there)
            })
            .fold(0, u64::saturating_add)
    }

    /// The refusal of a new call to `app` when its developer (the identity usage
    /// is billed to, `usage::developer`) is at or over `max_fuel_per_developer_per_day`
    /// (0: no limit, nothing is read). Reads no peer
    /// ([`Self::developer_fuel_cached`]). Only a client's call or an xcall is refused:
    /// `init`, timer ticks, event handlers and an action's own calls still run, and
    /// they still count toward the developer's day.
    /// See [Quotas](https://calimero-network.github.io/core/protocol/limits/#quotas).
    pub(super) fn fuel_quota_refusal(&self, app: &AppRecord) -> Option<ApiError> {
        let limit = self.sys(|s| s.fleet.quotas.max_fuel_per_developer_per_day);
        if limit == 0 {
            return None;
        }
        let developer = self.sys(|s| crate::usage::Billed::of(s, app).developer);
        let used = self.developer_fuel_cached(&developer);
        (used >= limit).then(|| {
            super::rejected(crate::system::Rejection::quota(&format!(
                "fuel per developer per day ({used} of {limit})"
            )))
        })
    }

    /// The ABI checks the host makes before invoking a component, from
    /// the bundle's own ABI, default-deny: a method the ABI does not
    /// name is `UnknownMethod`; `init` and timers are never reached this way
    /// (`WrongKind`); a `confirm` method never runs as a view (`ConfirmNotAView`)
    /// and a call to one needs a consent; only views run as views (`NotAView`);
    /// anonymous callers reach only `public` methods (`401 UNAUTHENTICATED`),
    /// the System caller only `allowSystem` ones and only an action's own views and
    /// calls (`from_action`) reach `allowAction` ones (`Forbidden`).
    ///
    /// The ABI is the one of the bundle the app group runs
    /// ([`Self::running_bundle`]), not the directory's record of it, which an
    /// upgrade writes second. The replica that runs the call or view makes the same
    /// checks again against exactly the bundle it runs. See
    /// [What the node enforces](https://calimero-network.github.io/core/build/app-abi/#what-the-node-enforces).
    pub async fn abi_gate(
        &self,
        app: &AppRecord,
        method: &str,
        caller: &Caller,
        view: bool,
        consented: bool,
        from_action: bool,
    ) -> Result<(), ApiError> {
        let prepared = self.prepared_for(&self.running_bundle(app)).await?;
        abi_check(
            &prepared,
            method,
            caller,
            view,
            consented,
            from_action,
            false,
            false,
        )?;
        self.public_rate(&prepared, app, method, caller)
    }

    /// `429 TOO_MANY_CALLS` once a caller without an account (anonymous, or a visitor through
    /// a public link) would pass the rate the method's release declares
    /// (`#[app::public(rate)]`), counted on this node for all such callers together.
    fn public_rate(
        &self,
        prepared: &Prepared,
        app: &AppRecord,
        method: &str,
        caller: &Caller,
    ) -> Result<(), ApiError> {
        if !matches!(caller, Caller::Public | Caller::Visitor { .. }) {
            return Ok(());
        }
        let Some(rate) = prepared.abi.methods.get(method).and_then(|m| m.rate) else {
            return Ok(());
        };
        if self
            .api_limits
            .public_rates()
            .take(&app.app_id, method, rate)
        {
            Ok(())
        } else {
            Err(ApiError::new(
                429,
                "TOO_MANY_CALLS",
                "this public method's rate is spent: wait and ask again",
            ))
        }
    }

    /// [`Self::abi_gate`] for the view `req` names, with the public route's rule.
    pub(crate) async fn abi_gate_view(
        &self,
        app: &AppRecord,
        req: &ViewRequest,
    ) -> Result<(), ApiError> {
        let prepared = self.prepared_for(&self.running_bundle(app)).await?;
        let from_action = req.action.is_some();
        let (method, caller) = (&req.method, &req.caller);
        abi_check(
            &prepared,
            method,
            caller,
            true,
            false,
            from_action,
            req.public_view,
            false,
        )?;
        self.public_rate(&prepared, app, method, caller)
    }

    /// The bundle `app` runs: the app group's own record on this replica, else (this
    /// node does not host the app, or it is not initialized here yet) the directory's.
    /// Only a hint off the replica that runs: that one checks against its own state.
    #[must_use]
    pub fn running_bundle(&self, app: &AppRecord) -> String {
        self.app_group(app.group)
            .filter(|g| has_copy(g))
            .and_then(|g| g.read_local(|m, _| m.state.bundle.clone()))
            .unwrap_or_else(|| app.bundle.clone())
    }

    /// Run a component app's call wherever the app's leader is.
    pub async fn call_component(&self, req: &CallRequest) -> Result<Applied, ApiError> {
        Ok(self.call_component_reading(req).await?.0)
    }

    /// [`Self::call_component`], and the files the call's run opened with `bytes.open`.
    pub(crate) async fn call_component_reading(
        &self,
        req: &CallRequest,
    ) -> Result<(Applied, Opened), ApiError> {
        // The loop below retries forwards that timed out and calls that raced a
        // leader change; a call that did commit must replay, not run again.
        // A call that came with a key may be a retry of one that committed, which
        // replays whatever the bundle runs now; only the replica that runs it
        // can tell, after the replay, so the ABI is checked here only for a call
        // that came without one.
        let came_keyed = req.idempotency_key.is_some();
        let keyed;
        let req = if req.idempotency_key.is_some() {
            req
        } else {
            let mut r = req.clone();
            r.idempotency_key = Some(format!(
                "{}{}",
                crate::app::NODE_KEY_PREFIX,
                calimero_identity::b64url(&calimero_identity::random::<16>())
            ));
            keyed = r;
            &keyed
        };
        if args_bytes(&req.args).len() > MAX_ARGS_BYTES {
            return Err(args_too_large());
        }
        let mut app = self.app(&req.app_id).await?;
        self.refuse_while_restoring(&app).await?;
        crate::types::require_app_component(&app)?;
        if !came_keyed {
            self.abi_gate(
                &app,
                &req.method,
                &req.caller,
                false,
                req.consent.is_some(),
                req.action.is_some(),
            )
            .await?;
        }
        let body = serde_json::to_value(req).map_err(|e| ApiError::internal(&e.to_string()))?;
        let charged = AtomicBool::new(false);
        // Every try is bounded, but 30 of them that each wait on a peer that does not answer
        // (a forward's `FORWARD_TIMEOUT`) held the request for minutes: the tries stop at
        // `APP_WRITE_TIMEOUT`.
        let until = tokio::time::Instant::now() + self.request_wait();
        let mut last = ApiError::unavailable("the call could not be logged in time; try again");
        let mut tried = Vec::new();
        for _attempt in 0..30 {
            if tokio::time::Instant::now() >= until {
                break;
            }
            if self.left_for(&req.app_id, app.group) {
                app = self.app(&req.app_id).await?;
                self.refuse_while_restoring(&app).await?;
            }
            // A conflict (the diff was built on state a leader change replaced)
            // applied nothing and recorded no idempotency key: run it again.
            let target = if let Some(g) = self.replica_group(&app) {
                match self.call_local_component(&g, req, &charged).await {
                    Ok((a, _)) if a.conflict => None,
                    Ok(ran) => return Ok(ran),
                    Err(LocalError::Refused(e)) => return Err(e),
                    Err(LocalError::Write(e @ WriteError::TooLarge { .. })) => {
                        return Err(entry_refused(&e))
                    }
                    // The group did not commit within `APP_WRITE_TIMEOUT` (its leader lost its
                    // quorum, say): `503` now, not another try that waits as long. The entry
                    // may still commit: a caller that sent a key replays it by retrying with
                    // that key; one that sent none was given a node key it never sees, so its
                    // retry is a new call (send a key for a call that must not run twice).
                    Err(LocalError::Write(e @ WriteError::TimedOut { .. })) => {
                        return Err(status_of(&e))
                    }
                    Err(LocalError::Write(WriteError::NotLeader {
                        leader: Some((id, addr)),
                    })) if id != self.config.node_id && !addr.is_empty() => Some(addr),
                    Err(LocalError::Write(e)) => {
                        debug!(error = %e, "call not yet possible here");
                        last = status_of(&e);
                        None
                    }
                }
            } else {
                self.next_replica(&app, &mut tried)
            };
            if let Some(addr) = target {
                match self.peer_forward(&addr, "internal/call", &body).await {
                    Ok(v) => {
                        let ran = applied_with_opened(v)?;
                        if !ran.0.conflict {
                            return Ok(ran);
                        }
                    }
                    Err(e) => match e.downcast::<ApiError>() {
                        Ok(api) if api.code != "UNAVAILABLE" => return Err(api),
                        Ok(api) => last = api,
                        Err(_) => {}
                    },
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Err(last)
    }

    /// The most blobs an app holds and the most refs one app may leave unreferenced in another.
    fn received_limits(&self) -> (usize, usize) {
        #[cfg(feature = "testing")]
        if let Some(limits) = crate::testing::received_limits_override(&self.config.data_dir) {
            return limits;
        }
        (MAX_COMPONENT_BLOBS, MAX_UNREFERENCED_PER_SOURCE)
    }

    /// Why the leader refuses the refs a delivery carries: not an xcall delivery, a method that
    /// takes none, a mark that is not a file's, or bytes the source may not send to this app now.
    fn refs_refusal(&self, prepared: &Prepared, req: &CallRequest) -> Option<ApiError> {
        if req.refs.is_empty() {
            return None;
        }
        if req.delivery.is_some() {
            // Judged with the leader's state by `delivery_refusal`.
            return None;
        }
        let Some(from) = &req.xcall else {
            return Some(ApiError::bad_request(
                "BAD_BODY",
                "refs come only with a delivery",
            ));
        };
        if let Err(e) = self.xcall_bytes(&from.source, &req.app_id) {
            return Some(e);
        }
        let uploader = format!("app:{}", from.source);
        let named = |b: &CallBody| {
            b.uploader == uploader
                && !b.known
                && b.sources.len() <= MAX_REF_SOURCES
                && b.sources.contains(&from.source)
                && b.sources.windows(2).all(|w| w[0] < w[1])
        };
        if !req.refs.iter().all(named) {
            return Some(ApiError::bad_request(
                "BAD_BODY",
                "a ref names another uploader than the sending app, or sources without it",
            ));
        }
        req.refs
            .iter()
            .find_map(|b| body_refusal(prepared, &req.method, b))
    }

    /// Why the leader refuses a visitor's body, judged again on its own state: the logged
    /// cluster version does not bring `visitorBodies` (`409`), the method takes no visitor's body
    /// in the release it runs (`403`), the link no longer admits visitors (revoked or expired
    /// since the gate stored the body, `401`), or the body is larger than the method or the link
    /// allows (`413`) ([Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
    fn visitor_body_refusal(
        &self,
        prepared: &Prepared,
        req: &CallRequest,
        link: &str,
        body: &CallBody,
    ) -> Result<(), ApiError> {
        self.require_logged(Feature::VisitorBodies)?;
        let Some(max) = (prepared.abi.methods.get(&req.method)).and_then(|m| m.visitor_body) else {
            return Err(ApiError::forbidden(
                "this method takes no request body from a visitor",
            ));
        };
        let app = self.authoritative_app(&req.app_id);
        let admitting = app.and_then(|a| self.admitting_link(&a, link));
        let link_max = admitting
            .map(|l| l.max_body_bytes)
            .ok_or_else(crate::node::link_no_longer_admits)?;
        if body.mark.size > max.min(link_max) {
            return Err(crate::node::part_too_large());
        }
        Ok(())
    }

    /// The body's segment on this node, fetched from a replica when missing, checked against the
    /// mark and the caller's uploader name: `400 BAD_BODY` on a mismatch, `503` if no replica has it.
    async fn hold_body(
        &self,
        app: &AppRecord,
        caller: &Caller,
        body: &CallBody,
    ) -> Result<(), ApiError> {
        let bad = || ApiError::bad_request("BAD_BODY", "the body's mark is not the call's body");
        let mark = &body.mark;
        let [hash] = mark.segments.as_slice() else {
            return Err(bad());
        };
        let bytes = self
            .segment_from(hash, &self.other_replicas(app))
            .await
            .map_err(|_| bytes_unavailable())?;
        // The sender the body names is the call's caller: its account, or the visitor's link
        // and key.
        let (uploader, visitor) = match caller {
            Caller::Account { account } => (Some(account.clone()), None),
            Caller::ApiKey { account, .. } => (Some(account.clone()), None),
            Caller::Visitor { link, key } => (
                Some(crate::component::link_uploader(link)),
                Some(key.as_str()),
            ),
            _ => (None, None),
        };
        let sound = mark.size == bytes.len() as u64
            && hex::encode(&mark.sha256.0) == *hash
            && uploader.as_deref() == Some(body.uploader.as_str())
            && body.visitor.as_deref() == visitor;
        sound.then_some(()).ok_or_else(bad)
    }

    /// Answer an internal call of a component app (from a peer): run it here,
    /// without forwarding further.
    pub(super) async fn call_here_component(
        &self,
        app: &AppRecord,
        req: &CallRequest,
    ) -> Result<(Applied, Opened), ApiError> {
        if args_bytes(&req.args).len() > MAX_ARGS_BYTES {
            return Err(args_too_large());
        }
        // The ABI is checked by `call_local_component`, after the replay.
        let g = self
            .app_group(app.group)
            .filter(|g| has_copy(g))
            .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
        match self
            .call_local_component(&g, req, &AtomicBool::new(false))
            .await
        {
            Ok(ran) => Ok(ran),
            Err(LocalError::Refused(e)) => Err(e),
            Err(LocalError::Write(WriteError::NotLeader {
                leader: Some((id, addr)),
            })) if id != self.config.node_id && !addr.is_empty() => {
                let body =
                    serde_json::to_value(req).map_err(|e| ApiError::internal(&e.to_string()))?;
                let v = self
                    .peer_forward(&addr, "internal/call", &body)
                    .await
                    .map_err(|e| {
                        e.downcast::<ApiError>()
                            .unwrap_or_else(|e| ApiError::unavailable(&e.to_string()))
                    })?;
                applied_with_opened(v)
            }
            Err(LocalError::Write(e @ WriteError::TooLarge { .. })) => Err(entry_refused(&e)),
            Err(LocalError::Write(e)) => Err(status_of(&e)),
        }
    }

    /// A component's view on this replica: it holds its version of the state
    /// and runs outside the machine's lock; it sees the last applied entry's time,
    /// and runs the bundle that state belongs to, whose ABI it is checked against.
    /// See [Time and randomness](https://calimero-network.github.io/core/protocol/execution/#time-and-randomness).
    pub(super) async fn view_local_component(
        &self,
        g: &Group<AppMachine>,
        req: &ViewRequest,
    ) -> Result<ViewAnswer, ApiError> {
        if req.method == RUN_VIEW {
            return self.run_view(g, req);
        }
        if req.method == JOB_RECEIPT_VIEW {
            return self.job_receipt_view(g, req);
        }
        if req.method == crate::node::SECRETS_VIEW {
            let (all, applied) = g.read_local(|m, applied| (m.instance_secrets(), applied));
            let result: serde_json::Map<String, Value> = all
                .into_iter()
                .map(|(name, s)| {
                    (
                        name,
                        json!({ "fingerprint": s.fingerprint, "setBy": s.set_by, "setAt": s.set_at }),
                    )
                })
                .collect();
            return Ok(ViewAnswer {
                index: applied,
                status: Status::Ok,
                result: Value::Object(result),
                error: Value::Null,
                timeout: false,
                stream: Vec::new(),
                opened: Vec::new(),
            });
        }
        Ok(self.view_component(g, req, false).await?.answer)
    }

    /// A view of a component on this replica, as of what it has applied. With `record`,
    /// the run's read set comes back too (a watched view), with the app's last entry the
    /// state it read includes.
    pub(crate) async fn view_component(
        &self,
        g: &Group<AppMachine>,
        req: &ViewRequest,
        record: bool,
    ) -> Result<ViewRun, ApiError> {
        let bundle = g
            .read_local(|m, _| m.component_bundle())
            .ok_or_else(|| ApiError::unavailable("the app is not initialized yet"))?;
        let prepared = self.prepared_for(&bundle).await?;
        abi_check(
            &prepared,
            &req.method,
            &req.caller,
            true,
            false,
            req.action.is_some(),
            req.public_view,
            false,
        )?;
        self.prepare_linked(&req.app_id).await;
        if record
            && !prepared
                .abi
                .methods
                .get(&req.method)
                .is_some_and(|m| m.subscribable)
        {
            return Err(ApiError::bad_request(
                "NOT_SUBSCRIBABLE",
                &format!("{} is not a subscribable view", req.method),
            ));
        }
        // `Node::view` refused these already; a view that reached this replica
        // another way is held to the same limit before it runs.
        let args = args_bytes(&req.args);
        if args.len() > MAX_ARGS_BYTES {
            return Err(args_too_large());
        }
        let setup = Instant::now();
        // The state and its blobs as of one applied index; an upgrade
        // applied since the bundle was read runs on its own bundle next time.
        let signer = self.job_receipt_signer(&req.app_id);
        let receipt_signer: crate::component::ReceiptSigner = Arc::new(move |source, evidence| {
            let signed = signer
                .sign(if evidence { 2 } else { 1 }, source)
                .map_err(|e| e.to_string())?;
            serde_json::to_string(&signed).map_err(|e| e.to_string())
        });
        let (bundle_now, state, applied, ts_ms, last_entry, egress_epoch, runs) =
            g.read_local(|m, applied| {
                (
                    m.component_bundle(),
                    (m.view(), m.blob_view()),
                    applied,
                    m.state.component.head.last_ts_ms,
                    m.state.last_index,
                    m.state.component.blobs.egress_epoch(),
                    // A view starts nothing, but reads a job's status and receipt from the records.
                    m.runs_provider_signing(None, Some(receipt_signer.clone())),
                )
            });
        if bundle_now.as_deref() != Some(bundle.as_str()) {
            return Err(ApiError::unavailable("the app was upgraded; retry"));
        }
        let node = self
            .this
            .lock()
            .ok()
            .and_then(|w| w.upgrade())
            .ok_or_else(|| ApiError::unavailable("the node is shutting down"))?;
        // A replica behind may still hold the switch on: the leader confirms it, and a view that
        // cannot be confirmed is `503`, not answered as off; its own code, as a view retries
        // `UNAVAILABLE` 30 times, each waiting `read_wait` for this very check.
        let egress_epoch = match egress_epoch {
            Some(epoch) => {
                let app = node.app(&req.app_id).await?;
                let open = node
                    .egress_open_now(&app)
                    .await
                    .map_err(|e| ApiError::new(503, crate::api::EGRESS_UNCONFIRMED, &e.message))?;
                open.then_some(epoch)
            }
            None => None,
        };
        let (app_id, invocation) = (
            req.app_id.clone(),
            Invocation {
                kind: InvocationKind::View,
                method: req.method.clone(),
                args,
                caller: crate::types::host_caller(&req.caller),
                entry_ts_ms: ts_ms,
                id_term: 0,
                id_seq: 0,
                seed: [0; 32],
                timer: None,
                compute: None,
            },
        );
        let meter = self.meter(&req.app_id, &bundle);
        let via = req.via.clone();
        // A view may run up to its deadline: off the async workers, in place
        // (`off_workers`, as a logged run is) rather than handed to a blocking thread.
        let handed = Instant::now();
        crate::metrics::run_phase(crate::metrics::RunPhase::Prepare, handed - setup);
        let (out, run) = crate::node::off_workers(move || {
            crate::metrics::run_phase(crate::metrics::RunPhase::Dispatch, handed.elapsed());
            crate::usage::measure(|| {
                node.run_component(
                    &prepared,
                    &app_id,
                    state,
                    applied,
                    invocation,
                    RunExtras {
                        ahead: None,
                        key: Some("view".to_owned()),
                        outbound: false,
                        runs: Some(runs),
                        compute_component: false,
                        read_only: false,
                        via,
                        max_usage: None,
                        secrets: crate::component::InstanceSecrets::new(),
                        egress_epoch,
                        egress_fenced: true,
                        xcall_budget: None,
                        read_set: record,
                        body: None,
                        received: Vec::new(),
                        attempt: false,
                    },
                )
            })
        });
        let (opened, read_set) = (out.opened, out.read_set);
        let out = out.outcome;
        self.usage.ran(&meter, run, out.peak_memory);
        crate::metrics::wasm_run(InvocationKind::View, run.wall);
        if !out.is_retryable() {
            self.usage.called(&meter, RunKind::View);
            let units = crate::usage::read_units(out.usage.fuel);
            self.usage.add_call_units(&meter, RunKind::View, units);
        }
        Ok(ViewRun {
            answer: ViewAnswer {
                index: applied,
                timeout: out.is_retryable(),
                status: out.status,
                result: out.result,
                error: out.error,
                stream: out.stream,
                opened,
            },
            read_set,
            last_entry,
        })
    }

    /// A component's bytes egress or export command on its leader (`__bytes_egress`,
    /// `__egressed`, `__exported`), built by the API after judging who may.
    pub(super) async fn component_blob_cmd(
        &self,
        g: &Group<AppMachine>,
        req: &CallRequest,
    ) -> Result<crate::app::Applied, WriteError> {
        let p = g
            .propose_led(
                |m, _, _| {
                    let cmd = match req.method.as_str() {
                        "__bytes_egress" => ComponentCmd::BytesEgress {
                            on: req.args["on"].as_bool().unwrap_or(false),
                            by: req.args["by"].as_str().unwrap_or_default().to_owned(),
                            epoch: req.args["epoch"].as_u64().unwrap_or_default(),
                            ts_ms: self.stamp(m),
                        },
                        "__egressed" => ComponentCmd::Egressed {
                            refs: serde_json::from_value(req.args["refs"].clone())
                                .unwrap_or_default(),
                            by: req.args["by"].as_str().unwrap_or_default().to_owned(),
                            bytes: req.args["bytes"].as_u64().unwrap_or_default(),
                            ts_ms: self.stamp(m),
                        },
                        _ => ComponentCmd::Exported {
                            refs: serde_json::from_value(req.args["refs"].clone())
                                .unwrap_or_default(),
                            ref_count: req.args["refCount"].as_u64().unwrap_or_default(),
                            whole: req.args["whole"].as_bool().unwrap_or_default(),
                            by: req.args["by"].as_str().unwrap_or_default().to_owned(),
                            bytes: req.args["bytes"].as_u64().unwrap_or_default(),
                            ts_ms: self.stamp(m),
                        },
                    };
                    Proposal::Append(crate::component::encode_entry(&cmd))
                },
                crate::node::app_write_deadline(),
            )
            .await?;
        let a: Applied = serde_json::from_slice(&p.output)
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        Ok(to_host_applied(a))
    }

    /// An instance's own secret on its leader: `__secret_set { name, value, fingerprint, by,
    /// at }` or `__secret_clear { name }`, built by the API after judging who may and that the
    /// release declares the name.
    pub(super) async fn component_secret_cmd(
        &self,
        g: &Group<AppMachine>,
        req: &CallRequest,
    ) -> Result<crate::app::Applied, WriteError> {
        let name = req.args["name"].as_str().unwrap_or_default().to_owned();
        let cmd = if req.method == "__secret_set" {
            ComponentCmd::SecretSet {
                name,
                secret: crate::component::InstanceSecret {
                    value: crate::component::SecretValue(
                        req.args["value"].as_str().unwrap_or_default().to_owned(),
                    ),
                    fingerprint: req.args["fingerprint"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    set_by: req.args["by"].as_str().unwrap_or_default().to_owned(),
                    set_at: req.args["at"].as_u64().unwrap_or_default(),
                },
            }
        } else {
            ComponentCmd::SecretClear { name }
        };
        let p = g
            .propose_led(
                |_, _, _| Proposal::Append(crate::component::encode_entry(&cmd)),
                crate::node::app_write_deadline(),
            )
            .await?;
        let a: Applied = serde_json::from_slice(&p.output)
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        let mut applied = to_host_applied(a);
        #[cfg(feature = "testing")]
        crate::testing::secret_change_held(&self.config.data_dir).await;
        // A restore logged by now may not have read this one, and its new group is without it.
        let there = Box::pin(self.app_now(&req.app_id, &[])).await;
        if !there.is_ok_and(|(app, _org)| app.group == g.id()) {
            applied.status = Status::AppError;
            applied.error = json!(
                "the app is being restored or undone, or this could not be told, so the change \
                 may be lost: make it again once the app takes calls"
            );
        }
        Ok(applied)
    }

    /// Start the app's pending actions ([`Self::run_actions`]) once this node caught up on the
    /// app's organization, whose roles and teams they read: in a task of its own, one per app, so
    /// the wait holds no worker, timer or delivery. Behind, none starts, nothing is logged and no
    /// attempt counts: the next round tries again.
    fn start_actions(&self, g: &Arc<Group<AppMachine>>, app_id: &str, prepared: &Prepared) {
        let none_due = self.action_slots.available_permits() == 0
            || self.due_actions(g, app_id, prepared).is_empty();
        let Some(node) = self.this.lock().ok().and_then(|w| w.upgrade()) else {
            return;
        };
        let first = |mut s: std::sync::MutexGuard<'_, HashSet<String>>| s.insert(app_id.to_owned());
        if none_due || !self.actions_starting.lock().is_ok_and(first) {
            return;
        }
        let (g, app_id, prepared) = (Arc::clone(g), app_id.to_owned(), prepared.clone());
        self.spawn_until_stopped(async move {
            if node.caught_up_for(&app_id, None, None).await && g.status().is_leader {
                node.run_actions(&g, &app_id, &prepared);
            }
            if let Ok(mut s) = node.actions_starting.lock() {
                let _was = s.remove(&app_id);
            }
        });
    }

    /// Whether an action of app `app` runs on this node now. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn runs_an_action(&self, app: &str) -> bool {
        self.actions_running.lock().is_ok_and(|r| r.runs(app))
    }

    /// The app's pending actions a worker may take now.
    fn due_actions(
        &self,
        g: &Group<AppMachine>,
        app_id: &str,
        prepared: &Prepared,
    ) -> Vec<DueAction> {
        let pending = g.read_local(|m, _| m.pending_actions());
        if pending.is_empty() {
            return Vec::new();
        }
        let now = self.clock.now_ms();
        let own = self.meter(app_id, &prepared.hash).billed.developer;
        let due = |record: ActionRecord| {
            let key = (app_id.to_owned(), record.id.clone());
            let retry = self.action_retry.lock().ok()?.get(&key).copied();
            if retry.is_some_and(|at| now < at) {
                return None;
            }
            let wall_secs = action_wall_secs(prepared, &record.method);
            let owner = match crate::component::action::charged_app(app_id, &record) {
                app if app == app_id => own.clone(),
                sender => self.meter(sender, &prepared.hash).billed.developer,
            };
            let secs = wall_secs.unwrap_or_default();
            let runner = self.actions_running.lock().ok()?;
            let waits = runner.would_admit(&key, &owner, secs, now) == Admit::Wait;
            (!waits).then_some(DueAction {
                key,
                owner,
                wall_secs,
                record,
            })
        };
        pending.into_iter().filter_map(due).collect()
    }

    /// Start the app's pending actions this node is not running yet, as its leader, in the
    /// node's worker pool: each runs off the async workers and logs its end. See
    /// [Actions](https://calimero-network.github.io/core/protocol/execution/#actions-component-apps).
    fn run_actions(
        self: &Arc<Self>,
        g: &Arc<Group<AppMachine>>,
        app_id: &str,
        prepared: &Prepared,
    ) {
        let now = self.clock.now_ms();
        for due in self.due_actions(g, app_id, prepared) {
            let DueAction {
                key,
                owner,
                wall_secs,
                record,
            } = due;
            let admitted = self.actions_running.lock().map_or(Admit::Wait, |mut r| {
                r.admit(key.clone(), &owner, wall_secs.unwrap_or_default(), now)
            });
            let (permit, refused) = match admitted {
                Admit::Wait => continue,
                Admit::Refuse(why) => (None, Some(why)),
                Admit::Run => match Arc::clone(&self.action_slots).try_acquire_owned() {
                    Ok(permit) => (Some(permit), None),
                    Err(_) => {
                        if let Ok(mut r) = self.actions_running.lock() {
                            r.done(&key, now, 0);
                        }
                        return;
                    }
                },
            };
            let (node, g, prepared) = (Arc::clone(self), Arc::clone(g), prepared.clone());
            self.spawn_until_stopped(async move {
                let started = node.clock.now_ms();
                node.run_action(&g, &prepared, record, wall_secs, refused)
                    .await;
                drop(permit);
                let ended = node.clock.now_ms();
                if let Ok(mut r) = node.actions_running.lock() {
                    r.done(&key, ended, ended.saturating_sub(started));
                }
            });
        }
    }

    /// One attempt at an action, then its end logged: done; an attempt that
    /// timed out (retried later as `attempt_end` decides); or failed, which also runs the
    /// app's `onActionFailed`. One the runner `refused` fails with that reason, unrun;
    /// `wall_secs` is `None` for a method the release no longer has.
    async fn run_action(
        self: &Arc<Self>,
        g: &Group<AppMachine>,
        prepared: &Prepared,
        record: ActionRecord,
        wall_secs: Option<u32>,
        refused: Option<String>,
    ) {
        let app_id = g.read_local(|m, _| m.app_id.clone());
        let (failed, retry, used) = match (refused, wall_secs) {
            (Some(why), _) => (Some(why), false, None),
            (None, Some(wall_secs)) => {
                let out = self
                    .attempt_action(&app_id, prepared, &record, wall_secs)
                    .await;
                // An attempt the node could not serve (`Unavailable`) is the node's shortfall: it
                // is retried like a timeout, but neither charged nor counted.
                let mut used = (!out.is_retryable() || out.timed_out()).then_some(out.usage);
                if let Some(used) = &mut used {
                    self.price(used);
                }
                let (failed, retry) = attempt_end(&out, record.attempts, wall_secs);
                (failed, retry, used)
            }
            (None, None) => (Some("method removed".to_owned()), false, None),
        };
        // The end names its attempt and carries its usage.
        let id = record.id.clone();
        let ended = g
            .propose_led(
                |m, _, _| {
                    // Ended already (another leader logged it): nothing to add.
                    if m.action_record(&id).is_none() {
                        return Proposal::Reply(Vec::new());
                    }
                    Proposal::Append(crate::component::encode_entry(&ComponentCmd::ActionEnd {
                        id: id.clone(),
                        failed: failed.clone(),
                        retry,
                        ts_ms: self.stamp(m),
                        attempt: Some(record.attempts),
                        usage: used,
                    }))
                },
                crate::node::app_write_deadline(),
            )
            .await;
        // The end stood: the entry applied and was this attempt's (not one another leader
        // ended first). Then an attempt that ran counts as an action call on this node.
        let stood = ended.as_ref().is_ok_and(|p| {
            p.appended
                && serde_json::from_slice::<Applied>(&p.output)
                    .is_ok_and(|a| a.status == Status::Ok)
        });
        if let (true, Some(used)) = (stood, used) {
            let meter = self.meter(&app_id, &prepared.hash);
            self.usage.called(&meter, RunKind::Action);
            self.usage
                .add_call_units(&meter, RunKind::Action, used.call_units);
        }
        if stood && retry {
            self.action_streams.pause(&app_id, &id);
        } else if stood {
            self.action_streams.end(&app_id, &id, failed.clone());
        } else {
            // Ended by another leader, or this node no longer leads: its watchers go there.
            self.action_streams.forget(&app_id, &id);
        }
        let key = (app_id.clone(), id.clone());
        if let Ok(mut r) = self.action_retry.lock() {
            if retry {
                let _prev = r.insert(key, self.clock.now_ms() + retry_after_ms(record.attempts));
            } else {
                let _was = r.remove(&key);
            }
        }
        // Only an end that took tells the app: one of an attempt another leader ended first
        // (now refused at apply) left the action pending.
        if let (true, Some(why)) = (stood, failed) {
            self.on_action_failed(&app_id, prepared, &record, &why)
                .await;
        }
    }

    /// Run `record` once on the engine, off the async workers, as `kind = action` with
    /// the starter's caller, storage off, views and calls through this node and outbound
    /// HTTP through the gate, all within the `wall_secs` the action declares.
    async fn attempt_action(
        self: &Arc<Self>,
        app_id: &str,
        prepared: &Prepared,
        record: &ActionRecord,
        wall_secs: u32,
    ) -> Outcome {
        let this = self.this.lock().map(|w| w.clone()).unwrap_or_default();
        let directory = Arc::new(SysDirectory::new(this, app_id.to_owned()));
        let budget = Budget {
            wall_clock: Budget::action(wall_secs).wall_clock,
            ..self.budget()
        };
        // The action's wall clock, which its host calls keep too (`HostCore::with_deadline`).
        let deadline = Instant::now() + budget.wall_clock;
        let cut = Arc::<AtomicBool>::default();
        let _cut_with_this = CutOnDrop(Arc::clone(&cut));
        let runner = Arc::new(NodeAction {
            node: Arc::clone(self),
            app_id: app_id.to_owned(),
            caller: record.caller.clone(),
            key: record.id.clone(),
            handle: tokio::runtime::Handle::current(),
            deadline,
            cut: Arc::clone(&cut),
        });
        let xcalls = Arc::new(NodeXcall {
            node: Arc::clone(self),
            source: app_id.to_owned(),
            key: format!("action:{}", record.id),
            handle: tokio::runtime::Handle::current(),
            read_only: false,
            // An action serves who started it, as the call that started it did.
            person: served(&record.caller),
            ran: prepared.hash.clone(),
            deadline,
            ahead: None,
            of_action: true,
            cut: Arc::clone(&cut),
        });
        let meter = self.meter(app_id, &prepared.hash);
        // What the action reports counts toward the operator's limited secrets its requests
        // carry, too ([The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)).
        let spend = crate::secret_use::RunSpend::new(Arc::clone(&self.secret_ceilings));
        let units = self
            .usage
            .units(&meter.app, &meter.billed)
            .tapped(spend.tap());
        #[cfg(feature = "testing")]
        crate::testing::action_starts(&self.config.public_url).await;
        // An action runs outside the machine's lock: the instance's own secrets as applied here,
        // after an install that holds them, since without them the deployment's would be used.
        let own_secrets = self
            .hosted_even_empty(app_id)
            .map(|g| g.read_local(|m, _| m.instance_secrets()))
            .unwrap_or_default();
        let texts =
            self.action_streams
                .begin(app_id, &record.id, record.caller.account(), record.attempts);
        let http = Arc::new(TimedHttp {
            inner: Arc::new(NodeHttp(self.outbound_for(
                app_id,
                &prepared.hash,
                self.usage.outbound(&meter.app, &meter.billed),
                &own_secrets,
                budget.wall_clock,
                texts,
                &spend,
            ))),
            timeout: budget.wall_clock,
            deadline,
            ahead: None,
            cut: Arc::clone(&cut),
        });
        let invocation = Invocation {
            kind: InvocationKind::Action,
            method: record.method.clone(),
            args: args_bytes(&record.args),
            caller: crate::types::host_caller(&record.caller),
            entry_ts_ms: record.started_ms,
            id_term: 0,
            id_seq: 0,
            seed: [0; 32],
            timer: None,
            compute: None,
        };
        let (wasm, prepared, app) = (self.engines.app_arc(), prepared.clone(), app_id.to_owned());
        let cluster_key = self.cluster_key;
        let (keep_logs, method) = (self.config.app_logs, record.method.clone());
        let ran = tokio::task::spawn_blocking(move || {
            crate::usage::measure(|| {
                match HostCore::new(
                    &app,
                    Arc::new(std::collections::BTreeMap::new()),
                    0,
                    invocation,
                    directory,
                ) {
                    Ok(host) => {
                        let host = host.with_units(units);
                        let out = wasm.invoke_cancellable(
                            &prepared,
                            host.with_deadline(deadline)
                                .with_cut(Arc::clone(&cut))
                                .with_mac_key(crate::backup::app_mac_key(&cluster_key, &app))
                                .with_action(runner)
                                .with_http(http)
                                .with_xcall_host(xcalls)
                                .with_logs(keep_logs),
                            budget,
                            cut,
                        );
                        print_app_logs(&app, InvocationKind::Action, &method, &out.logs);
                        Outcome::from_host(out)
                    }
                    Err(e) => Outcome::trap(TrapKind::Fault, &e.to_string()),
                }
            })
        })
        .await;
        match ran {
            Ok((mut out, run)) => {
                self.usage.ran(&meter, run, out.peak_memory);
                crate::metrics::wasm_run(InvocationKind::Action, run.wall);
                out.keep_queue = !out.xcalls.is_empty();
                out
            }
            Err(e) => Outcome::trap(TrapKind::Fault, &e.to_string()),
        }
    }

    /// The app's `onActionFailed`, if its ABI has a call by that name: told which action
    /// failed and why, as the action's caller ([`Self::tell_app`]).
    async fn on_action_failed(
        &self,
        app_id: &str,
        prepared: &Prepared,
        record: &ActionRecord,
        why: &str,
    ) {
        const HANDLER: &str = "onActionFailed";
        if !prepared
            .abi
            .methods
            .get(HANDLER)
            .is_some_and(|m| m.kind == MethodKind::Call)
        {
            return;
        }
        let req = CallRequest {
            idempotency_key: Some(format!(
                "{}action-failed-{}",
                crate::app::NODE_KEY_PREFIX,
                record.id
            )),
            ..CallRequest::new(
                app_id.to_owned(),
                HANDLER.to_owned(),
                json!({ "actionId": record.id, "method": record.method, "reason": why }),
                record.caller.clone(),
            )
        };
        self.tell_app(req).await;
    }

    /// Deliver the head of `source`'s outbox, in order, at most [`DELIVER_BATCH`] messages
    /// a round. A message that cannot be delivered yet waits its backoff and
    /// blocks the ones after it; past [`XCALL_WINDOW_MS`] it is dead-lettered. See
    /// [Retries and dead letters](https://calimero-network.github.io/core/protocol/xcall/#retries-and-dead-letters).
    async fn deliver_xcalls(&self, g: &Group<AppMachine>, source: &str, prepared: &Prepared) {
        for _ in 0..DELIVER_BATCH {
            let Some(msg) = g.read_local(|m, _| {
                let h = &m.state.component.head.xcall;
                (h.first < h.next).then(|| m.outgoing(h.first)).flatten()
            }) else {
                return;
            };
            // Checked after the read: a round begun before a pause delivers nothing queued after it.
            #[cfg(feature = "testing")]
            if crate::testing::xcalls_paused(&self.config.data_dir) {
                return;
            }
            let key = (source.to_owned(), msg.seq);
            let now = self.clock.now_ms();
            let waiting = self
                .xcall_retry
                .lock()
                .ok()
                .and_then(|r| r.get(&key).copied());
            if waiting.is_some_and(|(_, next_at)| now < next_at) {
                return;
            }
            let dead = match self.deliver_one(g, source, &msg).await {
                Ok(dead) => dead,
                Err(why) if now >= msg.sent_ms.saturating_add(XCALL_WINDOW_MS) => {
                    Some(format!("not delivered within an hour: {why}"))
                }
                Err(why) => {
                    let attempts = waiting.map_or(0, |(a, _)| a) + 1;
                    debug!(app = %source, seq = msg.seq, error = %why, "xcall retried later");
                    if let Ok(mut r) = self.xcall_retry.lock() {
                        let _prev = r.insert(key, (attempts, now + backoff_ms(attempts)));
                    }
                    return;
                }
            };
            let seq = msg.seq;
            let reason = dead.clone();
            let done = g
                .propose_led(
                    |m, _, _| {
                        Proposal::Append(crate::component::encode_entry(&ComponentCmd::XcallDone {
                            seq,
                            dead: reason.clone(),
                            ts_ms: self.stamp(m),
                        }))
                    },
                    crate::node::app_write_deadline(),
                )
                .await;
            if let Ok(mut r) = self.xcall_retry.lock() {
                let _was = r.remove(&key);
            }
            if done.is_err() {
                return;
            }
            if let Some(reason) = dead {
                self.on_xcall_failed(source, prepared, &msg, &reason).await;
            }
        }
    }

    /// Deliver the app's pending job files to its job delivery method, oldest first, at most
    /// [`DELIVER_BATCH`] a round. One that cannot be delivered yet waits its backoff and blocks
    /// the ones after it; past [`XCALL_WINDOW_MS`] from its queueing it ends `TIMEOUT`.
    /// Each names the method the head marks as it is built, never one an upgrade replaced.
    async fn deliver_job_files(&self, g: &Group<AppMachine>, app_id: &str) {
        for _ in 0..DELIVER_BATCH {
            #[cfg(feature = "testing")]
            self.deliveries_held().await;
            let Some((from, queued_ms, method, call)) = g.read_local(|m, _| {
                let (from, delivery) = m.next_delivery()?;
                let call = m.delivery_call(&from);
                let method = m.state.component.head.job_delivery.clone();
                Some((from, delivery.queued_ms, method, call))
            }) else {
                self.forget_backoff(app_id);
                return;
            };
            let now = self.clock.now_ms();
            let waiting =
                (self.delivery_retry.lock().ok()).and_then(|r| Backoff::of(r.get(app_id), &from));
            if waiting.is_some_and(|(_, next_at)| now < next_at) {
                return;
            }
            let settled = match (method, call) {
                (None, _) => Settled::Dead(NO_DELIVERY_METHOD),
                (_, None) => Settled::Dead(FILE_GONE),
                (Some(method), Some((args, copy))) => {
                    let refs = copy.into_iter().collect();
                    let req = CallRequest {
                        idempotency_key: Some(format!(
                            "{}job-deliver-{}-{}",
                            crate::app::NODE_KEY_PREFIX,
                            from.job,
                            from.index
                        )),
                        delivery: Some(from.clone()),
                        refs,
                        ..CallRequest::new(app_id.to_owned(), method, args, Caller::System)
                    };
                    let ran = self.call_component(&req).await.map(|a| a.timeout);
                    settle(&ran, queued_ms, now)
                }
            };
            if settled == Settled::Retry {
                let attempts = waiting.map_or(0, |(a, _)| a) + 1;
                let next_at = now + backoff_ms(attempts);
                if let Ok(mut r) = self.delivery_retry.lock() {
                    let _prev = r.insert(
                        app_id.to_owned(),
                        Backoff {
                            from,
                            attempts,
                            next_at,
                        },
                    );
                }
                return;
            }
            if let Settled::Dead(code) = settled {
                let done = g
                    .propose_led(
                        |m, _, _| {
                            if !m.may_end_delivery(&from, code) {
                                return Proposal::Reply(Vec::new());
                            }
                            Proposal::Append(crate::component::encode_entry(
                                &ComponentCmd::JobDeliveryDone {
                                    job: from.job.clone(),
                                    index: from.index,
                                    code: code.to_owned(),
                                    ts_ms: self.stamp(m),
                                },
                            ))
                        },
                        crate::node::app_write_deadline(),
                    )
                    .await;
                // An ending apply did not take means the head moved since the read: the next
                // round reads it again.
                let ended = done.is_ok_and(|p| {
                    p.appended
                        && serde_json::from_slice::<Applied>(&p.output)
                            .is_ok_and(|a| a.status == Status::Ok)
                });
                if !ended {
                    return;
                }
            }
            self.forget_backoff(app_id);
        }
    }

    /// Drops `app`'s delivery backoff: its delivery ended, here or by any other path.
    fn forget_backoff(&self, app: &str) {
        if let Ok(mut r) = self.delivery_retry.lock() {
            let _was = r.remove(app);
        }
    }

    /// Whether the egress of an xcall's `source` is off now ([`Node::no_egress`]); `503` while
    /// this node cannot see where it moved to, so a queued message waits.
    fn sender_off(&self, source: &str) -> Result<bool, ApiError> {
        match self.no_egress(source) {
            Some(NoEgress::Unplaced) => Err(ApiError::unavailable(
                "this node cannot see yet which organization the sending app moved to",
            )),
            off => Ok(off.is_some()),
        }
    }

    /// `403` for an xcall from `source` to `target` that [`egress_refusal`] refuses now.
    fn xcall_egress(&self, source: &str, target: &str) -> Result<(), ApiError> {
        let off = self.sender_off(source)?;
        let why = self.sys(|s| egress_refusal(s, off, target));
        why.map_or(Ok(()), |why| Err(ApiError::forbidden(why)))
    }

    /// `403` for byte refs from `source` to `target` that [`xcall_bytes_refusal`] refuses now.
    fn xcall_bytes(&self, source: &str, target: &str) -> Result<(), ApiError> {
        let off = self.sender_off(source)?;
        let why = self.sys(|s| xcall_bytes_refusal(s, off, source, target));
        why.map_or(Ok(()), |why| Err(ApiError::forbidden(why)))
    }

    /// One delivery attempt: `Ok(None)` the target answered (whatever it answered),
    /// `Ok(Some(reason))` it never can (dead letter), `Err` try again later.
    async fn deliver_one(
        &self,
        g: &Group<AppMachine>,
        source: &str,
        msg: &Outgoing,
    ) -> Result<Option<String>, String> {
        let target = self.sys(|s| s.apps.records.get(&msg.app).cloned());
        let Some(target) = target else {
            return Ok(Some("the target app does not exist".into()));
        };
        if !self.sys(|s| same_boundary(s, source, &target.app_id)) {
            return Ok(Some("the apps are not in the same organization".into()));
        }
        match self.xcall_egress(source, &target.app_id) {
            Ok(()) => {}
            Err(e) if e.status >= 500 => return Err(e.message),
            Err(e) => return Ok(Some(e.message)),
        }
        if target.executor != Executor::Component {
            return Ok(Some("the target app is not a component".into()));
        }
        // As the person the sending run served, where they granted the source this method
        // of the target, judged now (a grant taken back since stops it); else as the app.
        // Judged before any bytes move: a refused message pushes nothing.
        let (caller, via) = match self
            .caller_for(
                source,
                &target.app_id,
                &msg.method,
                msg.on_behalf_of.as_ref(),
                true,
                msg.declared,
            )
            .await
        {
            Ok(caller) => caller,
            Err(e) if e.status >= 500 => return Err(e.message),
            Err(e) => return Ok(Some(format!("{}: {}", e.code, e.message))),
        };
        let resolved =
            g.read_local(|m, _| delivery_refs(&msg.refs, &m.state.component.blobs, source));
        let refs = match resolved {
            Ok(refs) => refs,
            Err(why) => return Ok(Some(why.to_owned())),
        };
        let marks: Vec<FileMark> = refs.iter().map(|r| r.mark.clone()).collect();
        let refs: Vec<CallBody> = (refs.iter())
            .map(|r| CallBody {
                mark: r.mark.clone(),
                uploader: format!("app:{source}"),
                visitor: None,
                sources: r.via(source),
                known: false,
            })
            .collect();
        let mut refs_on = None;
        if !refs.is_empty() {
            // The system may have changed since the send: a release or link that no longer
            // lets the bytes through stops them; the target's replicas hold them before it runs.
            match self.xcall_bytes(source, &target.app_id) {
                Ok(()) => {}
                Err(e) if e.status >= 500 => return Err(e.message),
                Err(e) => return Ok(Some(e.message)),
            }
            match self.push_marks_to(source, &target.app_id, &marks).await {
                Ok(voters) => refs_on = Some(voters),
                Err(e) => return Err(e.message),
            }
        }
        let req = CallRequest {
            idempotency_key: Some(format!(
                "{}xcall-{source}-{}",
                crate::app::NODE_KEY_PREFIX,
                msg.seq
            )),
            xcall: Some(XcallFrom {
                source: source.to_owned(),
                seq: msg.seq,
                budget: msg.budget,
            }),
            via,
            refs,
            refs_on,
            ..CallRequest::new(
                target.app_id.clone(),
                msg.method.clone(),
                msg.args.clone(),
                caller,
            )
        };
        match self.call_component(&req).await {
            Ok(a) if a.timeout => Err("the target timed out".into()),
            Ok(_) => Ok(None),
            Err(e) if e.status >= 500 => Err(e.message),
            // Bytes the target refused were never received: the sender is told.
            Err(e) if !msg.refs.is_empty() => Ok(Some(format!("{}: {}", e.code, e.message))),
            // One of the two apps moved after the check above: the next attempt judges that.
            Err(e)
                if !self.sys_caught_up().await
                    || !self.sys(|s| same_boundary(s, source, &target.app_id)) =>
            {
                Err(e.message)
            }
            // A refusal (an unknown method, a method that does not allow the source) is
            // the target's final answer, like an app error.
            Err(_) => Ok(None),
        }
    }

    /// The source's `onXcallFailed`, if its ABI has one the system may call: told which
    /// message was dead-lettered and why ([`Self::tell_app`]). The run takes the message's
    /// budget, so the xcalls it sends share that chain's
    /// ([Chain budget](https://calimero-network.github.io/core/protocol/xcall/#chain-budget)).
    async fn on_xcall_failed(
        &self,
        source: &str,
        prepared: &Prepared,
        msg: &Outgoing,
        reason: &str,
    ) {
        const HANDLER: &str = "onXcallFailed";
        if !prepared
            .abi
            .methods
            .get(HANDLER)
            .is_some_and(|m| m.allow_system && m.kind == MethodKind::Call)
        {
            return;
        }
        let req = CallRequest {
            idempotency_key: Some(format!(
                "{}xcall-failed-{}",
                crate::app::NODE_KEY_PREFIX,
                msg.seq
            )),
            chain_budget: msg.budget,
            ..CallRequest::new(
                source.to_owned(),
                HANDLER.to_owned(),
                json!({
                    "app": msg.app,
                    "method": msg.method,
                    "reason": reason,
                }),
                Caller::System,
            )
        };
        self.tell_app(req).await;
    }

    /// Run a failure handler of an app. One the cluster cannot serve now is tried again in the
    /// background, for as long as a message is ([`XCALL_WINDOW_MS`]); its idempotency key keeps
    /// it to one run.
    async fn tell_app(&self, req: CallRequest) {
        let told = |ran: Result<Applied, ApiError>| match ran {
            Ok(_) => true,
            Err(e) => {
                debug!(app = %req.app_id, handler = %req.method, error = %e.message, "a failure handler did not run");
                e.status < 500
            }
        };
        if told(self.call_component(&req).await) {
            return;
        }
        let Some(node) = self.shared() else {
            return;
        };
        self.spawn_until_stopped(async move {
            let until = Instant::now() + Duration::from_millis(XCALL_WINDOW_MS);
            let mut attempts = 1;
            while Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(backoff_ms(attempts))).await;
                match node.call_component(&req).await {
                    Err(e) if e.status >= 500 => attempts += 1,
                    _ => return,
                }
            }
        });
    }

    /// Collect the bytes of blobs the app forgot (idle past their time), at most
    /// [`COLLECT_BATCH`] a round, and log that they are done. `collect_blob` keeps the bytes
    /// another app still holds.
    async fn collect_component_blobs(&self, g: &Group<AppMachine>, queued: Vec<String>) {
        let ids: Vec<String> = queued.into_iter().take(COLLECT_BATCH).collect();
        for id in &ids {
            if let Ok(raw) = hex::decode(id) {
                if let Ok(raw) = <[u8; 32]>::try_from(raw.as_slice()) {
                    self.collect_blob(&raw).await;
                }
            }
        }
        let cmd = ComponentCmd::BlobsCollected { ids };
        let logged = g
            .propose_led(
                |_, _, _| Proposal::Append(crate::component::encode_entry(&cmd)),
                crate::node::app_write_deadline(),
            )
            .await;
        match logged {
            // Released by the entry that really took the files off the queue, so a repeat frees nothing.
            Ok(p) => {
                let freed = serde_json::from_slice::<Applied>(&p.output)
                    .ok()
                    .and_then(|a| a.result["freed"].as_u64());
                let app_id = g.read_local(|m, _| m.app_id.clone());
                self.refund_files(&app_id, freed.unwrap_or(0)).await;
            }
            Err(e) => debug!(error = %e, "collected blobs not logged; collected again next round"),
        }
    }

    /// Switch a component app to another component, code only, on this node, the
    /// app group's leader. A named migration is refused (`MigrationsNotSupported`):
    /// a migration rebuilds the state, and this node runs code-only upgrades. Who may
    /// upgrade was judged by the API, on the group running `judged_on`: if it has moved
    /// since (another upgrade got there first), it is refused (`BundleMoved`). The entry names
    /// `restore_point`, the one taken for it.
    pub(super) async fn upgrade_component(
        &self,
        g: &Group<AppMachine>,
        bundle: &str,
        compute_bundle: Option<&str>,
        migrate: Option<&str>,
        judged_on: Option<&JudgedOn>,
        restore_point: Option<RestorePointFile>,
    ) -> Result<crate::app::Applied, WriteError> {
        let refuse = |code: &str, message: &str| crate::app::Applied {
            index: g.applied(),
            status: Status::AppError,
            result: Value::Null,
            error: json!({ "code": code, "fields": { "message": message } }),
            events: Vec::new(),
            conflict: false,
        };
        if migrate.is_some() {
            return Ok(refuse(
                "MigrationsNotSupported",
                "no migrations in this version: an upgrade swaps the code and keeps the state",
            ));
        }
        let target = match self.prepared_for(bundle).await {
            Ok(target) => target,
            Err(e) if e.code == BAD_BUNDLE => return Ok(refuse(BAD_BUNDLE, &e.message)),
            Err(e) => return Err(WriteError::Unavailable(e.message)),
        };
        let restore_point =
            restore_point.filter(|_| self.feature_logged(Feature::NamedRestorePoints));
        let p = g
            .propose_led(|m, _, _| {
                // `base_index` holds this to the state read here, so a race retries into it.
                let runs = m.state.bundle.as_deref();
                let runs_compute = m.state.component.head.compute_bundle.as_deref();
                // Already there: nothing runs. A record naming other code catches up (the repair
                // for the refusal below); a release sharing the code is an upgrade as any other.
                if runs == Some(bundle) && runs_compute == compute_bundle {
                    let mut done = crate::component::host_answer(m.state.last_index, true, "");
                    if judged_on.is_some_and(|j| !j.is(Some(bundle), compute_bundle)) {
                        let switched = &m.state.component.head.switched;
                        done.result = json!({ "caughtUp": true, "switched": switched });
                    }
                    return Proposal::Reply(crate::app::applied_bytes(done.index, &done));
                }
                // A group that runs nothing yet takes any code but the one it is asked whether
                // it runs already.
                let asked = judged_on.is_some_and(|j| j.is(Some(bundle), compute_bundle));
                let elsewhere = judged_on.is_some_and(|j| !j.is(runs, runs_compute));
                if elsewhere && (runs.is_some() || asked) {
                    let mut refused = crate::component::host_answer(m.state.last_index, false, "");
                    refused.error = json!({
                        "code": "BundleMoved",
                        "fields": {
                            "message": "the app runs other code than the one this upgrade was judged on: upgrade it to the release that ships `runs` first",
                            "runs": runs,
                            "runsCompute": runs_compute,
                        },
                    });
                    return Proposal::Reply(crate::app::applied_bytes(refused.index, &refused));
                }
                let is_result = |name: &String| {
                    target
                        .abi
                        .methods
                        .get(name)
                        .is_some_and(|method| method.compute_result)
                };
                if let Some(lost) = m.active_result_methods().iter().find(|r| !is_result(r)) {
                    let mut refused = crate::component::host_answer(m.state.last_index, false, "");
                    refused.error = json!({
                        "code": RUN_NEEDS_RESULT_METHOD,
                        "fields": { "message": format!(
                            "an active compute run will call {lost}, which the target release does not declare as a result method"
                        ) },
                    });
                    return Proposal::Reply(crate::app::applied_bytes(refused.index, &refused));
                }
                let mut cmd = ComponentCmd::Upgrade {
                    bundle: bundle.to_owned(),
                    compute_bundle: compute_bundle.map(str::to_owned),
                    job_delivery: target.abi.job_delivery_method().map(str::to_owned),
                    base_index: m.state.last_index,
                    restore_point: restore_point.clone(),
                    ts_ms: restore_point.as_ref().map_or(0, |_| self.stamp(m)),
                };
                let (entry, _replaced) = entry_bytes(&mut cmd);
                Proposal::Append(entry)
            }, tokio::time::Instant::now() + self.request_wait())
            .await?;
        let a: Applied = serde_json::from_slice(&p.output)
            .map_err(|e| WriteError::Unavailable(e.to_string()))?;
        let a = to_host_applied(a);
        self.count_conflict(&a);
        Ok(a)
    }
}

/// The code an upgrade was judged on (`__upgrade`'s `from`): the app's bundle and, where the
/// proposer stated it, its compute part (`None`: a node that sent the bundle alone).
pub(crate) struct JudgedOn {
    bundle: String,
    compute: Option<Option<String>>,
}

impl JudgedOn {
    /// `from` as sent. With `strict` (the cluster brings lineages, so every node sends both), a
    /// bare bundle or one without its compute part is refused.
    ///
    /// # Errors
    /// The shape `strict` refuses.
    pub(crate) fn parse(from: &Value, strict: bool) -> Result<Option<Self>, &'static str> {
        let judged = match from {
            Value::String(bundle) => Self {
                bundle: bundle.clone(),
                compute: None,
            },
            Value::Object(o) => {
                let Some(bundle) = o.get("bundle").and_then(Value::as_str) else {
                    return Ok(None);
                };
                Self {
                    bundle: bundle.to_owned(),
                    compute: o
                        .get("computeBundle")
                        .map(|c| c.as_str().map(str::to_owned)),
                }
            }
            _ => return Ok(None),
        };
        if strict && judged.compute.is_none() {
            return Err("an upgrade names the compute part it was judged on beside the bundle");
        }
        Ok(Some(judged))
    }

    /// Whether the group running `bundle` and `compute` is still on this code.
    fn is(&self, bundle: Option<&str>, compute: Option<&str>) -> bool {
        bundle == Some(self.bundle.as_str())
            && self
                .compute
                .as_ref()
                .is_none_or(|c| c.as_deref() == compute)
    }
}

/// The answer to a read-only member's call that is refused (`403 FORBIDDEN`): not
/// logged, nothing applied.
fn read_only_refusal(applied: u64) -> Applied {
    Applied::unlogged(
        applied,
        Outcome {
            status: Status::AppError,
            error: Value::String(super::READ_ONLY.into()),
            ..Outcome::default()
        },
    )
}

/// What an action reaches through the node: views and calls of its own app, as
/// its caller, run on the async runtime while the action's thread waits.
struct NodeAction {
    node: Arc<Node>,
    app_id: String,
    caller: Caller,
    key: String,
    handle: tokio::runtime::Handle,
    /// When the action's wall clock ends: no view or call is waited for past it.
    deadline: Instant,
    /// Set once the node stops: nothing is waited for any more.
    cut: Arc<AtomicBool>,
}

/// How often a run's wait for an answer looks whether the run was cut.
const CUT_LOOK_EVERY: Duration = Duration::from_millis(50);

/// What `rx` answers by `deadline`; `Disconnected` once `cut` is set, as when its sender is gone.
fn answer_by<T>(
    rx: &std::sync::mpsc::Receiver<T>,
    deadline: Instant,
    cut: &AtomicBool,
) -> Result<T, std::sync::mpsc::RecvTimeoutError> {
    use std::sync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
    loop {
        if cut.load(Ordering::Acquire) {
            return Err(Disconnected);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(CUT_LOOK_EVERY)) {
            Err(Timeout) if left > CUT_LOOK_EVERY => {}
            answer => return answer,
        }
    }
}

/// Sets its flag as it drops: an action's attempt that is dropped, as the node stops, logs no end,
/// so its run is cut rather than left to hold the node.
struct CutOnDrop(Arc<AtomicBool>);

impl Drop for CutOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl NodeAction {
    /// Run `fut` on the runtime and wait for it on this (blocking) thread, until the
    /// action's deadline; `None` past it or when the node is shutting down.
    fn wait<T: Send + 'static>(
        &self,
        fut: impl std::future::Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        drop(self.handle.spawn(async move {
            let _sent = tx.send(fut.await);
        }));
        answer_by(&rx, self.deadline, &self.cut).ok()
    }
}

/// A run's answer as `action.view`/`action.call` return it: the JSON result, or the
/// error as JSON text.
fn answer_bytes(status: &Status, result: &Value, error: &Value) -> Result<Vec<u8>, String> {
    if *status == Status::Ok {
        // `Value`'s `Display` is its compact JSON and cannot fail.
        Ok(result.to_string().into_bytes())
    } else {
        Err(error.to_string())
    }
}

impl calimero_app_host::ActionHost for NodeAction {
    fn key(&self) -> String {
        self.key.clone()
    }

    fn view(&self, method: &str, args: &[u8]) -> Result<Vec<u8>, String> {
        let args = parse_args(args)?;
        let req = ViewRequest {
            action: Some(self.key.clone()),
            own_round: true,
            ..ViewRequest::new(
                self.app_id.clone(),
                method.to_owned(),
                args,
                self.caller.clone(),
            )
        };
        let node = Arc::clone(&self.node);
        let (app_id, caller) = (self.app_id.clone(), self.caller.clone());
        // The files it opened are logged for the action's caller before the action sees them.
        let ran = self.wait(async move {
            let a = node.view(&req).await?;
            node.egress_reads(&app_id, &caller, &ACTION_REACH, &a.opened, true)
                .await?;
            Ok::<_, ApiError>(a)
        });
        match ran {
            Some(Ok(a)) if a.timeout => Err("the view timed out".into()),
            Some(Ok(a)) => answer_bytes(&a.status, &a.result, &a.error),
            Some(Err(e)) => Err(e.message),
            None => Err("the action ran out of time, or the node is shutting down".into()),
        }
    }

    fn call(&self, method: &str, args: &[u8], key: &str) -> Result<Vec<u8>, String> {
        let args = parse_args(args)?;
        let req = CallRequest {
            idempotency_key: Some(key.to_owned()),
            action: Some(self.key.clone()),
            ..CallRequest::new(
                self.app_id.clone(),
                method.to_owned(),
                args,
                self.caller.clone(),
            )
        };
        let node = Arc::clone(&self.node);
        let (app_id, caller) = (self.app_id.clone(), self.caller.clone());
        // Judged again once its entry committed, as a client's call is.
        let ran = self.wait(async move {
            let (a, opened) = node.call_component_reading(&req).await?;
            if a.status.carries_app_data() {
                node.egress_recheck(&app_id, &caller, &ACTION_REACH, &opened)
                    .await?;
            }
            Ok::<_, ApiError>(a)
        });
        match ran {
            Some(Ok(a)) if a.timeout => Err("the call timed out".into()),
            Some(Ok(a)) => answer_bytes(&a.status, &a.result, &a.error),
            Some(Err(e)) => Err(e.message),
            None => Err("the action ran out of time, or the node is shutting down".into()),
        }
    }
}

/// Whom a run's calls to other apps may run as ([`Node::caller_for`], with their grant): its
/// own caller when that is an account or an API key. An anonymous caller (public, or a
/// visitor through a link) is carried too, to be refused what needs a grant it cannot hold.
/// A run another app called, and the platform's own, pass no one on: only a person's own
/// grant lets an app act as them.
fn forwarded(caller: &calimero_app_host::Caller) -> Option<Caller> {
    use calimero_app_host::Caller as H;
    match caller {
        H::Account(account) => Some(Caller::Account {
            account: account.clone(),
        }),
        H::ApiKey { key_id, account } => Some(Caller::ApiKey {
            key: key_id.clone(),
            account: account.clone(),
        }),
        H::Public => Some(Caller::Public),
        H::Visitor { link, key } => Some(Caller::Visitor {
            link: link.clone(),
            key: key.clone(),
        }),
        H::App(_) | H::System => None,
    }
}

/// The entry that logs what a run that timed out used.
fn unlogged_run(ts_ms: u64, usage: RunUsage) -> Vec<u8> {
    crate::component::encode_entry(&ComponentCmd::UnloggedRun { ts_ms, usage })
}

/// [`forwarded`] for the caller an action's record names.
fn served(caller: &Caller) -> Option<Caller> {
    match caller {
        Caller::App { .. } | Caller::System => None,
        other => Some(other.clone()),
    }
}

impl Node {
    /// [`unlogged_run`] for each of `runs`, in their order.
    #[cfg_attr(not(feature = "testing"), allow(clippy::unused_self))]
    fn unlogged_runs(&self, ts_ms: u64, runs: &[RunUsage]) -> Vec<Vec<u8>> {
        #[cfg(feature = "testing")]
        if self.probes.oversize_usage.load(Ordering::Relaxed) {
            return vec![vec![0; calimero_log::MAX_ENTRY_BYTES + 1]; runs.len()];
        }
        (runs.iter())
            .map(|usage| unlogged_run(ts_ms, *usage))
            .collect()
    }

    /// Log what a call or tick that hit its wall-clock deadline used, as
    /// `componentUnloggedRun`, so the app's usage book, and with it the developer's daily fuel
    /// cap, counts it ([#4736](https://github.com/calimero-network/core/issues/4736)). Only
    /// this node ran it, so only this node logs it, once; nothing is logged for a run that
    /// used nothing, or when this node is no longer the leader
    /// (the run's CPU and memory are in this node's counters either way).
    async fn log_unlogged_run(
        &self,
        g: &Group<AppMachine>,
        meter: &Meter,
        kind: RunKind,
        mut usage: RunUsage,
    ) {
        if usage == RunUsage::default() {
            return;
        }
        self.price(&mut usage);
        let logged = g
            .propose_led(
                |m, _, _| Proposal::Append(unlogged_run(self.stamp(m), usage)),
                crate::node::app_write_deadline(),
            )
            .await;
        match logged {
            Ok(_) => self.usage.add_call_units(meter, kind, usage.call_units),
            Err(e) => {
                debug!(app = %meter.app, error = %e, "a timed-out run's usage was not logged");
            }
        }
    }

    /// Puts a run's call units on what its entry carries, once every replica counts them.
    fn price(&self, usage: &mut RunUsage) {
        if self.feature_logged(Feature::CallUnits) {
            usage.call_units = crate::usage::write_units(usage.fuel, usage.bytes_written);
        }
    }

    /// Whom `source`'s call of `method` on `target` runs as: `person` (and `via` = `source`)
    /// where they granted `source` that method of `target` (`SystemState::delegates`) and
    /// still reach `target`; else `source` itself, with no person named. Once the cluster
    /// version brings [`Feature::DeclaredXcalls`], a run that serves a person and calls a
    /// method its release lists to call as them (`uses.<ref>.methods`) without that grant is
    /// refused `DELEGATION_REQUIRED`, never run as the app; below it the call runs as the app,
    /// whichever node leads. A method that needs the person's passkey confirmation is refused
    /// at the target (`ConfirmRequired`), as for any call without one.
    ///
    /// `declared` is what the release that ran lists, from an outbox row or from the state's
    /// record of that release's bundle ([`Self::declared_by`]); it needs no fresh state to
    /// answer "not listed". A listed method, a grant, or a release
    /// the state cannot tie to the run is judged at a read index (root and the organization's
    /// tenant group), and a replica that cannot catch up answers `503` rather than refuse or
    /// run as the person or the app on a stale one.
    /// See [As the person](https://calimero-network.github.io/core/protocol/xcall/#as-the-person).
    async fn caller_for(
        &self,
        source: &str,
        target: &str,
        method: &str,
        person: Option<&Caller>,
        write: bool,
        declared: Option<bool>,
    ) -> Result<(Caller, Option<String>), ApiError> {
        let as_app = || {
            (
                Caller::App {
                    app: source.to_owned(),
                },
                None,
            )
        };
        let Some(person) = person.filter(|p| served(p).is_some()) else {
            return Ok(as_app());
        };
        let to = self.app_here(target);
        // The grant, the person's reach and the organization, read as of now.
        let grant = || {
            match person.account() {
                // An anonymous caller holds no account, so no grant.
                None => (false, false),
                Some(account) => {
                    let reaches = (to.as_ref())
                        .is_some_and(|t| crate::api::reaches(self, t, person.account(), None));
                    self.sys(|s| {
                        (
                            s.delegates(account, source, target, method),
                            reaches && key_reaches(s, person, target, method, write),
                        )
                    })
                }
            }
        };
        if !self.feature_logged(Feature::DeclaredXcalls) {
            let (delegated, reaches) = grant();
            return Ok(if delegated && reaches {
                (person.clone(), Some(source.to_owned()))
            } else {
                as_app()
            });
        }
        // A grant follows the release that runs: a method it does not list is the app's.
        if declared == Some(false) {
            return Ok(as_app());
        }
        let fresh = match &to {
            Some(t) => self.caught_up_within_read_wait(&t.org).await,
            None => self.sys_fresh().await,
        };
        // Read after the wait, so a grant taken back or a person removed meanwhile is seen.
        let (delegated, reaches) = grant();
        let declared = match declared {
            Some(declared) => declared,
            None => self.declares(source, target, method).await?,
        };
        #[cfg(feature = "testing")]
        files::checkpoint(&self.probes.caller_hold).await;
        // Moved meanwhile: the round, and what was read after it, are the former organization's.
        let org = |app: Option<AppRecord>| app.map(|a| a.org);
        let fresh = fresh && org(self.authoritative_app(target)) == org(to.clone());
        match verdict(delegated && reaches, declared, fresh) {
            Verdict::Person => Ok((person.clone(), Some(source.to_owned()))),
            Verdict::App => Ok(as_app()),
            Verdict::Stale => Err(ApiError::unavailable(
                "the system state is not caught up to judge this call",
            )),
            Verdict::Refuse => Err(delegation_required(source, target, method, delegated)),
        }
    }

    /// What the state alone says of whether the release that ran `source`, on the bundle `ran`,
    /// lists `method` of `target` (an outbox row records it); `None` where only the manifest
    /// could, or where the state's release is not the one that ran.
    fn declared_by(&self, source: &str, target: &str, method: &str, ran: &str) -> Option<bool> {
        let target = self.canonical_app_id(target);
        self.sys(|s| declared_in(s, source, &target, method, ran))
    }

    /// Whether the release that runs `source` lists `method` of `target` to call as the
    /// person: from its record in the system state, else from its manifest. A manifest that
    /// cannot be read is an error, never "nothing listed".
    async fn declares(&self, source: &str, target: &str, method: &str) -> Result<bool, ApiError> {
        let records = self.sys(|s| {
            let (from, to) = (
                s.apps.records.get(source)?.clone(),
                s.apps.records.get(target)?.clone(),
            );
            let declaration = s.declaration(&from, &to, method);
            Some((from, to, declaration))
        });
        match records {
            None => Ok(false),
            Some((_, _, Declaration::Listed)) => Ok(true),
            Some((_, _, Declaration::Unlisted)) => Ok(false),
            Some((from, to, Declaration::Unrecorded)) => {
                let listed = crate::api::apps::delegable_methods(self, &from, &to).await;
                listed_by_manifest(listed, method)
            }
        }
    }
}

/// The refusal of a listed method the person has not granted, or no longer reaches.
fn delegation_required(source: &str, target: &str, method: &str, delegated: bool) -> ApiError {
    let why = if delegated {
        "the person no longer reaches it, or their key no longer allows it"
    } else {
        "the person has not granted it"
    };
    ApiError::new(
        403,
        DELEGATION_REQUIRED,
        &format!("{source} calls {method} of {target} as the person it serves, and {why}"),
    )
    .with_details(json!({ "target": target, "method": method }))
}

/// What a person's run calling another app does once the feature is on.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Person,
    App,
    Stale,
    Refuse,
}

/// The call's outcome from its facts: everything but "not listed" is judged on a fresh state,
/// and a method the release does not list is the app's whatever was granted.
fn verdict(granted: bool, declared: bool, fresh: bool) -> Verdict {
    match (granted, declared, fresh) {
        (_, true, false) => Verdict::Stale,
        (_, false, false) => Verdict::Stale,
        (_, false, true) => Verdict::App,
        (true, true, true) => Verdict::Person,
        (false, true, true) => Verdict::Refuse,
    }
}

/// Whether a manifest read lists `method`; a manifest that cannot be read is an error, never
/// "nothing listed", so a release the state kept no methods of is not run as the app unjudged.
/// The error is `503` whatever the read answered: the release was installed, so a registry that
/// no longer finds it (`404`) or a peer without its upload yet is passing, and a queued message
/// (`Node::deliver_one`, which dead-letters below `500`) tries again until its window ends.
fn listed_by_manifest(read: Result<Vec<String>, ApiError>, method: &str) -> Result<bool, ApiError> {
    read.map(|listed| listed.iter().any(|m| m == method))
        .map_err(|e| {
            ApiError::unavailable(&format!(
                "the release's manifest could not be read: {}: {}",
                e.code, e.message
            ))
        })
}

/// [`Node::declared_by`] on a state: only a release whose bundle is the one that ran judges.
fn declared_in(
    s: &crate::system::SystemState,
    source: &str,
    target: &str,
    method: &str,
    ran: &str,
) -> Option<bool> {
    let (from, to) = (s.apps.records.get(source)?, s.apps.records.get(target)?);
    let at = s.running_release(from)?;
    let release = s
        .packages
        .records
        .get(&at.package)?
        .versions
        .get(&at.version)?;
    if !release.app_parts().values().any(|bundle| bundle == ran) {
        return None;
    }
    match s.declaration(from, to, method) {
        Declaration::Listed => Some(true),
        Declaration::Unlisted => Some(false),
        Declaration::Unrecorded => None,
    }
}

/// Whether the person `person` names may be served at `target`'s `method` through a
/// delegation: an account always; an API key only within its own scope (its apps or package, its
/// methods, and no write from a read-only key), as `api::gate` holds a direct request, so
/// a delegation never widens what the key reaches. A key no longer on record reaches
/// nothing.
fn key_reaches(
    s: &crate::system::SystemState,
    person: &Caller,
    target: &str,
    method: &str,
    write: bool,
) -> bool {
    let Caller::ApiKey { key, account } = person else {
        return true;
    };
    s.accounts
        .api_keys
        .values()
        .find(|k| &k.key_id == key && &k.account == account)
        .is_some_and(|k| {
            k.expires_at > crate::types::now_secs()
                && s.apps
                    .records
                    .get(target)
                    .is_some_and(|app| s.key_admits(k, app))
                && k.calls(method)
                && !(write && k.read_only)
        })
}

/// What a logged run takes from the applied state in a staged proposal's read step
/// (`calimero_log::Group::propose_led_staged`), owned, so the run itself (its guest, its
/// host calls, its files' push) happens after the state's read lock is released: an entry
/// that commits meanwhile applies, and the app's state is read, while it runs.
/// `base_index` is the app's last entry as read: an entry that applies between the read
/// step and this run's append makes this run's entry a `conflict`, run again.
struct LoggedRun {
    /// The app's state and blobs at `applied` (`AppMachine::view`, an O(1) clone).
    state: (Arc<dyn calimero_app_host::StateView>, Blobs),
    applied: u64,
    base_index: u64,
    ts_ms: u64,
    id_term: u64,
    id_seq: u64,
    runs: Arc<dyn Runs>,
    compute_component: bool,
    secrets: crate::component::InstanceSecrets,
    egress_epoch: Option<u64>,
    /// The refs the sender of the delivery being run left unreferenced in the app.
    unreferenced: usize,
    /// The event byte limit the entry stamps ([`Node::event_budget`]).
    event_budget: Option<u64>,
}

/// What a component run reaches besides its own state, by the kind of run.
#[derive(Clone, Default)]
struct RunExtras {
    /// The run's own key (a call's caller and idempotency key, a tick's slot, a view's
    /// placeholder): with one, the run reaches other apps synchronously ([`NodeXcall`]).
    key: Option<String>,
    /// The app's outbound gate: calls (but a read-only member's), timers and
    /// deliveries; never views or `init`.
    outbound: bool,
    /// The app's active runs: with them, a logged run starts and cancels compute runs.
    runs: Option<Arc<dyn Runs>>,
    /// Whether the app's group runs a release that ships a compute component.
    compute_component: bool,
    /// A read-only member's call: its synchronous xcalls may view, not call, since a
    /// call commits on the target before this run's outcome is judged.
    read_only: bool,
    /// The app a person's call came through, for a call another app made as them
    /// (`CallRequest::via`): `env::via()` here.
    via: Option<String>,
    /// The budget the caller stated (`CallRequest::max_usage`): the most a run group the call
    /// creates may take. No xcall carries it, so no other app spends it.
    max_usage: Option<crate::component::budget::Units>,
    /// The instance's own secret values (`AppMachine::instance_secrets`), read with the
    /// state the run sees, for the outbound gate.
    secrets: crate::component::InstanceSecrets,
    /// A delivered message's budget (`XcallFrom::budget`), which the run's xcalls share;
    /// `None` starts a chain ([`share_budget`]).
    xcall_budget: Option<u32>,
    /// A run built ahead of the log (`calimero_log::Basis::ahead`): its state rests on calls
    /// not yet committed, so it calls no other app and sends no request. The first try sets
    /// the flag and fails, and the call is built again on the applied state.
    ahead: Option<Arc<AtomicBool>>,
    /// Record what the run reads (a watched view's read set).
    read_set: bool,
    /// The `egress_epoch` the owner's bytes egress switch is on under, as applied where the run
    /// reads its state; none while it is off.
    egress_epoch: Option<u64>,
    /// Whether that and the release's declaration rest on a caught-up system state
    /// ([`Node::egress_fenced`]).
    egress_fenced: bool,
    /// A call's byte body (`CallRequest::body`): `bytes.body` here.
    body: Option<CallBody>,
    /// The refs a delivered xcall carries (`CallRequest::refs`): `bytes.received` here.
    received: Vec<CallBody>,
    /// An attempt on the async worker, under the `ATTEMPT_*` caps ([`Node::run_logged`]).
    attempt: bool,
}

/// How long a call, timer or delivery waits for one outbound response: within the
/// 2 s call budget (`calimero_app_host::Budget::call`), so a slow host costs the run an
/// error it handles, not the log a stalled entry; never past the run's own deadline.
/// See [Outbound HTTP from component calls](https://calimero-network.github.io/core/protocol/execution/#outbound-http-from-component-calls).
pub const CALL_FETCH_TIMEOUT: Duration = Duration::from_millis(1_500);

/// [`NodeHttp`] for a run: the gate's answer, or a timeout after `timeout` or at the run's
/// `deadline`, whichever comes first (the host core then ends a run past its deadline
/// `Timeout`). The request may still complete in the background; the run has moved on, and
/// a logged run's entry records the timeout.
struct TimedHttp {
    inner: Arc<NodeHttp>,
    timeout: Duration,
    deadline: Instant,
    /// A run built ahead of the log ([`RunExtras::ahead`]): a send sets it and fails.
    ahead: Option<Arc<AtomicBool>>,
    /// As [`NodeAction::cut`]; never set for a run of the log or a view.
    cut: Arc<AtomicBool>,
}

/// Why a run built ahead of the log reaches no other app and sends no request: it is built
/// again on the applied state, so the guest never sees this in a run that is logged.
const BUILT_AHEAD: &str = "built ahead of the log: run again on the applied state";

impl calimero_app_host::HttpHost for TimedHttp {
    fn send(
        &self,
        request: &calimero_app_host::HttpRequest,
    ) -> Result<calimero_app_host::HttpResponse, String> {
        if let Some(ahead) = &self.ahead {
            ahead.store(true, Ordering::Release);
            return Err(BUILT_AHEAD.to_owned());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let (inner, request) = (Arc::clone(&self.inner), request.clone());
        let _detached = std::thread::Builder::new()
            .name("call-fetch".into())
            .spawn(move || {
                let _sent = tx.send(calimero_app_host::HttpHost::send(&*inner, &request));
            })
            .map_err(|e| e.to_string())?;
        let wait = (self.timeout).min(self.deadline.saturating_duration_since(Instant::now()));
        answer_by(&rx, Instant::now() + wait, &self.cut)
            .unwrap_or_else(|_| Err(format!("no response within {wait:?}")))
    }
}

/// How long a run waits for another app's synchronous answer. Past it the run is told the
/// call timed out; a call may still commit in the target, and the run's retry replays it.
pub const SYNC_XCALL_WAIT: Duration = Duration::from_secs(3);

/// What a component run reaches in other apps (`xcall.call`, `xcall.view`): views and
/// calls of a component app in the same organization (`same_boundary`), as
/// `Caller::App(source)`, run on the async runtime while the run's thread waits at most
/// [`SYNC_XCALL_WAIT`], and never past its own deadline; a batch (`xcall.batch`) runs its
/// requests at once and waits for all of them within one such wait. The target runs a call
/// as a delivery, so it reaches no further.
///
/// Two apps calling each other at the same moment each hold their own call while they
/// wait for the other's: both wait until their deadline and end `Timeout` (not logged, so
/// retried).
struct NodeXcall {
    node: Arc<Node>,
    source: String,
    key: String,
    handle: tokio::runtime::Handle,
    /// A read-only member's run: views only.
    read_only: bool,
    /// The person the run serves: a call or view runs as them where they granted the source
    /// that method of the target (`Node::as_person`).
    person: Option<Caller>,
    /// The bundle the run executes, which says what its release lists.
    ran: String,
    /// When the run's wall clock ends: no answer is waited for past it.
    deadline: Instant,
    /// A run built ahead of the log ([`RunExtras::ahead`]): a call sets it and fails.
    ahead: Option<Arc<AtomicBool>>,
    /// The run is an action, which may last hours.
    of_action: bool,
    /// As [`TimedHttp::cut`].
    cut: Arc<AtomicBool>,
}

/// A pending action a worker may take now (`Node::due_actions`).
struct DueAction {
    key: RunKey,
    /// The developer it counts against.
    owner: String,
    /// The wall clock its method declares; `None` for a method the release no longer has.
    wall_secs: Option<u32>,
    record: ActionRecord,
}

/// The node's refusal of a synchronous xcall, for the guest: the target's ABI refusal as
/// the app error it is (`{code, fields}`), anything else as `{message, error}`, and a
/// `DELEGATION_REQUIRED` refusal with its `details` (the others' name nodes and leaders).
fn refusal_text(e: &ApiError) -> String {
    if e.details.get("code").is_some() {
        return e.details.to_string();
    }
    let mut refusal = json!({ "message": e.message, "error": e.code });
    if e.code == DELEGATION_REQUIRED {
        refusal["details"] = (*e.details).clone();
    }
    refusal.to_string()
}

/// Why a read-only member's run may not call another app synchronously.
const READ_ONLY_SYNC_CALL: &str = "a read-only member's run views other apps, never calls them";

/// A refusal or failure for the guest, as the JSON text `xcall.*` returns.
fn xcall_failure(message: &str) -> String {
    json!({ "message": message }).to_string()
}

/// A synchronous xcall's work, ready to run on the async runtime.
type XcallFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, String>> + Send>>;

impl NodeXcall {
    /// The target's canonical id, if this run may reach it: another component app, in the
    /// caller's boundary (`same_boundary`).
    fn target(&self, app: &str) -> Result<String, String> {
        let target = self.node.canonical_app_id(app);
        if target == self.source {
            return Err(xcall_failure(calimero_app_host::XCALL_SYNC_SELF));
        }
        let ok = self.node.sys(|s| {
            s.apps
                .records
                .get(&target)
                .is_some_and(|a| a.executor == Executor::Component)
                && same_boundary(s, &self.source, &target)
        });
        if !ok {
            // One answer for missing, foreign and wasmer apps: nothing is revealed.
            return Err(xcall_failure("no such app in this organization"));
        }
        (self.node.xcall_egress(&self.source, &target)).map_err(|e| xcall_failure(&e.message))?;
        Ok(target)
    }

    /// The call of `method` of `app` under `key`, checked, as work for the runtime.
    fn prepare_call(
        &self,
        app: &str,
        method: &str,
        args: &[u8],
        key: &str,
    ) -> Result<XcallFuture, String> {
        if self.read_only {
            return Err(xcall_failure(READ_ONLY_SYNC_CALL));
        }
        if let Some(ahead) = &self.ahead {
            ahead.store(true, Ordering::Release);
            return Err(xcall_failure(BUILT_AHEAD));
        }
        let target = self.target(app)?;
        let args = parse_args(args).map_err(|e| xcall_failure(&e))?;
        let node = Arc::clone(&self.node);
        let (source, person, ran) = (self.source.clone(), self.person.clone(), self.ran.clone());
        let (method, key) = (method.to_owned(), key.to_owned());
        let of_action = self.of_action;
        Ok(Box::pin(async move {
            let declared = node.declared_by(&source, &target, &method, &ran);
            let (caller, via) = node
                .caller_for(&source, &target, &method, person.as_ref(), true, declared)
                .await
                .map_err(|e| refusal_text(&e))?;
            // This copy may have stopped since an action started: its target runs its own round.
            let org_index = node.org_index_of_app(&target).filter(|_| !of_action);
            let req = CallRequest {
                idempotency_key: Some(key),
                sync_from: Some(source),
                org_index,
                via,
                ..CallRequest::new(target, method, args, caller)
            };
            match node.call_component(&req).await {
                Ok(a) if a.timeout => Err(xcall_failure("the call timed out")),
                Ok(a) if a.conflict => Err(xcall_failure("the call raced a leader change")),
                Ok(a) => answer_bytes(&a.status, &a.result, &a.error),
                Err(e) => Err(refusal_text(&e)),
            }
        }))
    }

    /// The view `method` of `app`, checked, as work for the runtime.
    fn prepare_view(&self, app: &str, method: &str, args: &[u8]) -> Result<XcallFuture, String> {
        let target = self.target(app)?;
        let args = parse_args(args).map_err(|e| xcall_failure(&e))?;
        let node = Arc::clone(&self.node);
        let (source, person, method, ran) = (
            self.source.clone(),
            self.person.clone(),
            method.to_owned(),
            self.ran.clone(),
        );
        let own_round = self.of_action;
        Ok(Box::pin(async move {
            let declared = node.declared_by(&source, &target, &method, &ran);
            let (caller, via) = node
                .caller_for(&source, &target, &method, person.as_ref(), false, declared)
                .await
                .map_err(|e| refusal_text(&e))?;
            let req = ViewRequest {
                via,
                own_round,
                ..ViewRequest::new(target, method, args, caller)
            };
            match node.view(&req).await {
                Ok(a) if a.timeout => Err(xcall_failure("the view timed out")),
                Ok(a) => answer_bytes(&a.status, &a.result, &a.error),
                Err(e) => Err(refusal_text(&e)),
            }
        }))
    }

    /// Run every one of `work` on the runtime at once and wait for them on this (blocking)
    /// thread, all within one [`SYNC_XCALL_WAIT`] from now and by the run's deadline: the
    /// run waits for the slowest, not for their sum. Each answers in order; one not done by then is told it timed out
    /// (it may still commit in its target, and the run's retry replays it).
    fn wait_all(&self, work: Vec<Result<XcallFuture, String>>) -> Vec<Result<Vec<u8>, String>> {
        let deadline = (Instant::now() + SYNC_XCALL_WAIT).min(self.deadline);
        let waiting: Vec<Result<std::sync::mpsc::Receiver<_>, String>> = work
            .into_iter()
            .map(|w| {
                let fut = w?;
                let (tx, rx) = std::sync::mpsc::channel();
                drop(self.handle.spawn(async move {
                    let _sent = tx.send(fut.await);
                }));
                Ok(rx)
            })
            .collect();
        waiting
            .into_iter()
            .map(|rx| {
                answer_by(&rx?, deadline, &self.cut).unwrap_or_else(|e| match e {
                    std::sync::mpsc::RecvTimeoutError::Timeout => {
                        Err(xcall_failure("the xcall timed out"))
                    }
                    std::sync::mpsc::RecvTimeoutError::Disconnected => {
                        Err(xcall_failure("the node is shutting down"))
                    }
                })
            })
            .collect()
    }

    /// One piece of work, waited for as [`Self::wait_all`] does.
    fn wait_one(&self, work: Result<XcallFuture, String>) -> Result<Vec<u8>, String> {
        self.wait_all(vec![work])
            .pop()
            .unwrap_or_else(|| Err(xcall_failure("the xcall timed out")))
    }
}

impl calimero_app_host::XcallHost for NodeXcall {
    fn key(&self) -> String {
        self.key.clone()
    }

    fn call(&self, app: &str, method: &str, args: &[u8], key: &str) -> Result<Vec<u8>, String> {
        self.wait_one(self.prepare_call(app, method, args, key))
    }

    fn view(&self, app: &str, method: &str, args: &[u8]) -> Result<Vec<u8>, String> {
        self.wait_one(self.prepare_view(app, method, args))
    }

    /// Every request at once, under one deadline. Requests to the same target take turns
    /// on its proposal lock, as two callers' would.
    fn batch(&self, requests: &[calimero_app_host::SyncXcall<'_>]) -> Vec<Result<Vec<u8>, String>> {
        let work = requests
            .iter()
            .map(|r| match r.key {
                Some(key) => self.prepare_call(r.app, r.method, r.args, key),
                None => self.prepare_view(r.app, r.method, r.args),
            })
            .collect();
        self.wait_all(work)
    }
}

fn parse_args(args: &[u8]) -> Result<Value, String> {
    if args.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(args).map_err(|e| format!("arguments are not JSON: {e}"))
}

/// Why a run has no outbound client (`Node::outbound_for`).
#[derive(Clone, Copy)]
pub(super) enum NoOutbound {
    NotEnabled,
    NoSignedRelease,
    NoPrefix,
}

impl NoOutbound {
    fn reason(self) -> &'static str {
        match self {
            Self::NotEnabled => "this node's operator has not turned on outbound requests",
            Self::NoSignedRelease => "this app runs no signed release",
            Self::NoPrefix => "its signed release declares no outbound prefix",
        }
    }
}

/// An action's outbound HTTP through the node's gate: the signed release's
/// declared prefixes, the owner's approval, the operator's hosts, secrets filled in.
struct NodeHttp(Result<Arc<dyn calimero_outbound::OutboundHost>, NoOutbound>);

impl calimero_app_host::HttpHost for NodeHttp {
    fn send(
        &self,
        request: &calimero_app_host::HttpRequest,
    ) -> Result<calimero_app_host::HttpResponse, String> {
        use calimero_primitives::outbound::{OutboundMethod, OutboundRequest, OutboundResponse};
        let gate = self.0.as_ref().map_err(|e| e.reason().to_owned())?;
        let method = match request.method.as_str() {
            "GET" => OutboundMethod::Get,
            "POST" => OutboundMethod::Post,
            "PUT" => OutboundMethod::Put,
            "PATCH" => OutboundMethod::Patch,
            "DELETE" => OutboundMethod::Delete,
            other => return Err(format!("method {other} is not allowed")),
        };
        let out = OutboundRequest {
            method,
            url: request.url.clone(),
            headers: request.headers.clone(),
            body: request.body.clone(),
        };
        let bytes = borsh::to_vec(&out).map_err(|e| e.to_string())?;
        let answer = gate.send(&bytes)?;
        let response: OutboundResponse = borsh::from_slice(&answer).map_err(|e| e.to_string())?;
        Ok(calimero_app_host::HttpResponse {
            status: response.status,
            headers: Vec::new(),
            body: response.body,
        })
    }
}

/// Whether an app holding `held` blobs and files may not take `new` more past `max`.
fn over_blob_limit(max: usize, held: usize, new: usize) -> bool {
    held.saturating_add(new) > max
}

/// An early refusal of a send of byte refs from `source`, whose egress may be `off`, to `target`,
/// at the send and each delivery: the egress gates, not this, keep received bytes in.
pub(crate) fn xcall_bytes_refusal(
    s: &crate::system::SystemState,
    off: bool,
    source: &str,
    target: &str,
) -> Option<&'static str> {
    let (Some(a), Some(b)) = (s.apps.records.get(source), s.apps.records.get(target)) else {
        return Some("the target app does not exist");
    };
    if a.app_id == b.app_id {
        return Some("an app cannot send bytes to itself");
    }
    if a.org != b.org {
        return Some("the apps are not in the same organization");
    }
    if b.executor != Executor::Component {
        return Some("the target app is not a component");
    }
    if !(a.links.values().chain(a.attached.values())).any(|t| *t == b.app_id) {
        return Some("the sending release's uses does not name the target");
    }
    let declares = |app: &AppRecord| s.declares_bytes_egress(app.release.as_ref());
    if declares(b) && !declares(a) {
        return Some("the target declares bytes.egress and the sending release does not");
    }
    egress_refusal(s, off, target)
}

/// Why an xcall may not reach `target` while its sender's egress is `off`: what it
/// hands over could leave through `target`, whose egress is on and whose release may send
/// out ([`crate::system::SystemState::sends_out`]). None while the sender's egress is on.
fn egress_refusal(s: &crate::system::SystemState, off: bool, target: &str) -> Option<&'static str> {
    (off && s.sends_out(s.apps.records.get(target)?))
        .then_some("the sending app's egress is off and the target app may send data out")
}

/// Whether an xcall from `source` may reach `target`: both in one organization.
fn same_boundary(s: &crate::system::SystemState, source: &str, target: &str) -> bool {
    let (Some(a), Some(b)) = (s.apps.records.get(source), s.apps.records.get(target)) else {
        return false;
    };
    a.org == b.org
}

/// A component's answer in the shape the node's own commands (`init`, upgrades)
/// answer with: their callers read the status, the error and the conflict flag.
fn to_host_applied(a: Applied) -> crate::app::Applied {
    crate::app::Applied {
        index: a.index,
        status: a.status,
        result: a.result,
        error: a.error,
        events: Vec::new(),
        conflict: a.conflict,
    }
}

/// A development node's (`Config::app_logs`, `--dev`) view of an app run's log lines: each
/// printed to the node's own log, tagged with the app, the kind and the method. The host
/// collected them only because the node asked; a production node asks for none, so `logs` is
/// empty there and nothing is printed, stored or answered.
fn print_app_logs(app: &str, kind: InvocationKind, method: &str, logs: &[String]) {
    for line in logs {
        tracing::info!(target: "app_log", %app, ?kind, %method, "{line}");
    }
}

#[cfg(test)]
mod judged_on_tests {
    use serde_json::json;

    use super::JudgedOn;

    /// Below the version that brings lineages an earlier node's bare bundle, or an object
    /// without its compute part, is read as it was; from it, only the full shape is.
    #[test]
    fn from_names_the_compute_part_once_lineages_are_on() {
        let bare = json!("b1");
        let partial = json!({ "bundle": "b1" });
        let full = json!({ "bundle": "b1", "computeBundle": null });
        for from in [&bare, &partial, &full] {
            assert!(JudgedOn::parse(from, false).is_ok(), "{from}");
        }
        assert!(JudgedOn::parse(&bare, true).is_err());
        assert!(JudgedOn::parse(&partial, true).is_err());
        let judged = JudgedOn::parse(&full, true).unwrap().unwrap();
        assert!(judged.is(Some("b1"), None));
        assert!(!judged.is(Some("b1"), Some("c1")));
    }
}

#[cfg(test)]
mod tests;
