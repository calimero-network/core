//! The host core: the only code that reads or writes app state, applies access policy or
//! decides what an invocation may do. Engines map WIT calls onto it.
//!
//! [`HostCore`] is built once per invocation, configured with the `with_*` builders, called
//! by the engine for every host call and consumed by [`HostCore::finish`]. This module holds
//! the struct, its builders, the gates every area shares (which kinds may do what, fuel, the
//! deadline) and `finish`; each child module serves one area of the WIT world:
//!
//! | Module          | Host calls                                               |
//! |-----------------|----------------------------------------------------------|
//! | `storage`       | `storage.*`, `range.*`, `rebuild.*`                      |
//! | `run_limit`     | the per-run write and byte caps every write counts against |
//! | `context`       | `context.*`, unique ids, clocks, randomness, `log`       |
//! | `events`        | `emit`                                                   |
//! | `xcall_ops`     | `xcall.send`, `xcall.call`, `xcall.view`, `xcall.batch`  |
//! | `action_ops`    | `start-action`, `action.*`, `wasi:http`                  |
//! | `blob_ops`      | the check that a stored value refers only to held files  |
//! | `search_ops`    | `search.query`, which answers that search moved          |
//! | `crypto_ops`    | `crypto.sign`, `crypto.verify`                           |
//! | `file_ops`      | `files.*`, `writer.*`, `reader.*`                        |
//! | `compute_ops`   | `job.*`, `runs.start`, `runs.cancel`                     |
//!
//! Spec: [App execution](https://calimero-network.github.io/core/protocol/execution/),
//! [The env API](https://calimero-network.github.io/core/build/host-functions/).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use rand_chacha::ChaCha20Rng;
use ring::hmac;
use sha2::{Digest, Sha256};

use crate::abi::Abi;
use crate::action::{ActionHost, ActionStart, HttpExchange, HttpHost, NoHttp};
use crate::files::{Files, NoFiles, FILE_UNAVAILABLE};
use crate::fuel::per_byte;
use crate::overlay::{Buffered, Cursor, Overlay};
use crate::read_set::{CursorRead, ReadSet};
use crate::runs::{ActiveRun, NoRuns, Runs, StartedRun};
use crate::state::StateView;
use crate::time;
use crate::types::{
    Directory, Event, HostDenied, InvalidInvocation, Invocation, InvocationKind, Outcome, Status,
    TrapKind, Usage, Xcall, WALL_CLOCK_EXCEEDED,
};
use crate::units::UnitMeter;
use crate::xcall::XcallHost;

pub(crate) mod action_ops;
pub(crate) mod blob_ops;
pub(crate) mod compute_ops;
pub(crate) mod context;
pub(crate) mod crypto_ops;
pub(crate) mod events;
pub(crate) mod file_ops;
pub(crate) mod job_ops;
pub(crate) mod run_limit;
pub(crate) mod search_ops;
pub(crate) mod storage;
pub(crate) mod xcall_ops;

use file_ops::FileTable;

/// Why an attempt ended, which only its embedder sees.
const ATTEMPT_OVER: &str = "the attempt is over";

/// Why a run whose app's state could not be read ended.
pub const STATE_UNAVAILABLE: &str = "the app's state is not available";

/// The host side of one invocation. Built per run, consumed by [`HostCore::finish`].
///
/// It owns or shares everything it reads, so it is `Send + 'static` and can be a
/// wasmtime `Store`'s data.
pub struct HostCore {
    // --- the invocation and what it reads -------------------------------------------
    app_id: String,
    inv: Invocation,
    /// Committed state at `applied_index`.
    state: Arc<dyn StateView>,
    applied_index: u64,
    dir: Arc<dyn Directory>,
    /// The app a person's call came through ([`HostCore::with_via`]).
    via: Option<String>,
    /// The budget the caller stated for the work this call starts, as the entry records it.
    max_usage: Option<crate::jobs::Units>,

    // --- the node's providers (each defaults to one that offers nothing) ----------
    /// The app's signing key ([`HostCore::with_mac_key`]); never handed to the guest.
    mac_key: Option<hmac::Key>,
    action: Option<Arc<dyn ActionHost>>,
    /// The app's reported usage ([`HostCore::with_units`]); `None`: `action.usage` is refused.
    units: Option<UnitMeter>,
    http: Arc<dyn HttpHost>,
    /// Other apps this run may reach synchronously; `None`: it reaches none.
    xcall_host: Option<Arc<dyn XcallHost>>,
    provider: Arc<dyn Files>,
    runs: Arc<dyn Runs>,
    progress: Option<Progress>,
    /// The running bundle's ABI: which methods `runs.start` may start.
    abi: Arc<Abi>,
    /// Whether the app's running release ships a compute component; `runs.start` needs one.
    compute_component: bool,
    /// The app's running release, `<package>@<version>`; a resume needs its job's.
    release: String,
    /// Whether `log` keeps lines at all (`with_logs`); off unless the embedder asks.
    keep_logs: bool,
    /// Whether `emit` takes a `visitors` audience (`with_visitor_audience`).
    pub(crate) visitor_audience: bool,

    // --- what the run wrote -------------------------------------------------------
    overlay: Overlay,
    /// `put`, `delete` and `add` calls so far ([`run_limit::MAX_WRITES`]).
    writes: u32,
    /// Bytes written so far ([`run_limit::MAX_RUN_BYTES`]).
    run_bytes: usize,
    events: Vec<Event>,
    xcalls: Vec<Xcall>,
    /// Actions this run started.
    started: Vec<ActionStart>,
    /// A logged run's outbound exchanges, recorded for its entry so no replay fetches again.
    http_log: Vec<HttpExchange>,
    files: FileTable,
    starts: Vec<StartedRun>,
    cancels: Vec<String>,
    job_changes: Vec<crate::jobs::JobChange>,
    logs: Vec<String>,
    log_bytes: usize,

    // --- counters and handles -----------------------------------------------------
    unique_ids: u64,
    rng: ChaCha20Rng,
    cursors: BTreeMap<u32, Cursor>,
    next_cursor: u32,
    peak_buffered: Buffered,
    /// Synchronous xcalls made so far ([`crate::MAX_SYNC_XCALLS`]).
    sync_xcalls: u32,
    /// Per (app, method, args hash), the synchronous calls made so far.
    sync_occurrences: BTreeMap<(String, String, Vec<u8>), u32>,
    /// Per (method, args hash), the calls this action made so far.
    occurrences: BTreeMap<(String, Vec<u8>), u32>,
    subcalls: u32,
    http_requests: u32,
    /// The app's active runs, read on the first `runs.start` or `runs.cancel`.
    active: Option<Vec<ActiveRun>>,

    // --- budgets --------------------------------------------------------------------
    /// Fuel the run's host calls owe and the engine has not taken yet (`crate::fuel`).
    host_fuel: Cell<u64>,
    /// When the run's wall clock ends (`with_deadline`); `None`: host calls wait as long as
    /// their hosts do.
    deadline: Option<Instant>,
    /// Set once nobody waits for the run any more (`with_cut`).
    cut: Option<Arc<AtomicBool>>,
    /// Whether a host call met the deadline or the cut: `finish` answers `Timeout`.
    timed_out: bool,
    /// Whether the committed state could not be read: `finish` answers `Unavailable`.
    state_unavailable: Cell<bool>,
    /// When an attempt stops making host calls (`with_attempt`); `None`: a run in full.
    attempt: Option<Instant>,

    // --- live views -----------------------------------------------------------------
    /// What the run read (`with_read_set`); `None`: not recorded.
    read_set: RefCell<Option<ReadSet>>,
    /// While recording, what each open cursor has read so far.
    cursor_reads: BTreeMap<u32, CursorRead>,
}

/// Where a compute run's progress goes: percent (0-100) and a step label.
pub type Progress = Arc<dyn Fn(u8, &str) + Send + Sync>;

impl HostCore {
    /// `state` is the committed state at `applied_index`: the leader's latest for calls,
    /// the index the view reads at for views.
    ///
    /// # Errors
    ///
    /// A timer invocation without its slot, a slot on any other kind, or a compute run on
    /// anything but an action ([`InvalidInvocation`]).
    pub fn new(
        app_id: &str,
        state: Arc<dyn StateView>,
        applied_index: u64,
        inv: Invocation,
        dir: Arc<dyn Directory>,
    ) -> Result<Self, InvalidInvocation> {
        match (inv.kind == InvocationKind::Timer, inv.timer.is_some()) {
            (true, false) => return Err(InvalidInvocation::TimerWithoutSlot),
            (false, true) => return Err(InvalidInvocation::SlotOutsideTimer),
            _ => {}
        }
        if inv.kind != InvocationKind::Action && inv.compute.is_some() {
            return Err(InvalidInvocation::RunOutsideAction);
        }
        let rng = time::entropy(&inv);
        Ok(Self {
            app_id: app_id.to_owned(),
            inv,
            state,
            applied_index,
            dir,
            via: None,
            max_usage: None,
            mac_key: None,
            action: None,
            units: None,
            http: Arc::new(NoHttp),
            xcall_host: None,
            provider: Arc::new(NoFiles),
            runs: Arc::new(NoRuns),
            progress: None,
            abi: Arc::default(),
            compute_component: true,
            release: String::new(),
            keep_logs: false,
            visitor_audience: false,
            overlay: Overlay::default(),
            writes: 0,
            run_bytes: 0,
            events: Vec::new(),
            xcalls: Vec::new(),
            started: Vec::new(),
            http_log: Vec::new(),
            files: FileTable::default(),
            starts: Vec::new(),
            cancels: Vec::new(),
            job_changes: Vec::new(),
            logs: Vec::new(),
            log_bytes: 0,
            unique_ids: 0,
            rng,
            cursors: BTreeMap::new(),
            next_cursor: 0,
            peak_buffered: Buffered::default(),
            sync_xcalls: 0,
            sync_occurrences: BTreeMap::new(),
            occurrences: BTreeMap::new(),
            subcalls: 0,
            http_requests: 0,
            active: None,
            host_fuel: Cell::new(0),
            deadline: None,
            cut: None,
            timed_out: false,
            state_unavailable: Cell::new(false),
            attempt: None,
            read_set: RefCell::new(None),
            cursor_reads: BTreeMap::new(),
        })
    }

    // --- builders ----------------------------------------------------------------------

    /// The key `crypto.sign` and `crypto.verify` use, derived from the cluster key and the
    /// app; without it both are refused.
    #[must_use]
    pub fn with_mac_key(mut self, key: [u8; 32]) -> Self {
        self.mac_key = Some(hmac::Key::new(hmac::HMAC_SHA256, &key));
        self
    }

    /// The app's usage counters `action.usage` adds to; without them it is refused.
    #[must_use]
    pub fn with_units(mut self, units: UnitMeter) -> Self {
        self.units = Some(units);
        self
    }

    /// The node's runner for an action: its key, views and calls.
    #[must_use]
    pub fn with_action(mut self, action: Arc<dyn ActionHost>) -> Self {
        self.action = Some(action);
        self
    }

    /// The other apps this run may reach synchronously (`xcall.call`, `xcall.view`);
    /// without it every one is refused with [`crate::XCALL_SYNC_UNAVAILABLE`].
    #[must_use]
    pub fn with_xcall_host(mut self, host: Arc<dyn XcallHost>) -> Self {
        self.xcall_host = Some(host);
        self
    }

    /// The node's outbound gate for a run's HTTP; without it nothing is sent.
    #[must_use]
    pub fn with_http(mut self, http: Arc<dyn HttpHost>) -> Self {
        self.http = http;
        self
    }

    /// Serves `files` from the node's file store; the default is [`NoFiles`].
    #[must_use]
    pub fn with_files(mut self, files: Arc<dyn Files>) -> Self {
        self.provider = files;
        self
    }

    /// Lets the run start and cancel compute runs: `abi` is the running bundle's, `runs` the
    /// app's records; the default has no compute method and no active run.
    #[must_use]
    pub fn with_compute(mut self, abi: Arc<Abi>, runs: Arc<dyn Runs>) -> Self {
        self.abi = abi;
        self.runs = runs;
        self
    }

    /// Whether the running release ships a compute component (the default is that it does):
    /// without one `runs.start` answers `NO_COMPUTE_COMPONENT`.
    #[must_use]
    pub fn with_compute_component(mut self, present: bool) -> Self {
        self.compute_component = present;
        self
    }

    /// The app's running release, `<package>@<version>`: `jobs.resume` refuses a job submitted
    /// under another.
    #[must_use]
    pub fn with_release(mut self, release: String) -> Self {
        self.release = release;
        self
    }

    /// Receives a compute run's `progress` calls; without it they are dropped.
    #[must_use]
    pub fn with_progress(mut self, progress: Progress) -> Self {
        self.progress = Some(progress);
        self
    }

    /// Keep the app's log lines (`log`, stdout, stderr) on the outcome. They may hold user
    /// data, so the default drops every line: only a development node or a local run asks.
    #[must_use]
    pub fn with_logs(mut self, keep: bool) -> Self {
        self.keep_logs = keep;
        self
    }

    /// Let `emit` take a `visitors` audience. Off by default: a node turns it on only once the
    /// logged cluster version brings `visitorEvents`, so no entry an older node cannot decode is
    /// ever written; off, such an event is the soft `EMIT_VISITORS_NOT_ACTIVE`
    /// ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)).
    #[must_use]
    pub fn with_visitor_audience(mut self, on: bool) -> Self {
        self.visitor_audience = on;
        self
    }

    /// The budget the caller stated (`CallRequest::max_usage`): a job it submits takes at most this.
    #[must_use]
    pub fn with_max_usage(mut self, max_usage: Option<crate::jobs::Units>) -> Self {
        self.max_usage = max_usage;
        self
    }

    /// When the run's wall clock ends. The engine's own deadline counts only while the
    /// guest's code runs, so a host call that may wait (`http_send`, `xcall_*`,
    /// `action_view`, `action_call`) is refused once it has passed and ends the run if it
    /// returns after it: either way the run ends `Trap(Timeout, WALL_CLOCK_EXCEEDED)`, as a
    /// run that overran in its own code does. The embedder hands the same instant to the
    /// hosts that wait, so none waits past it.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Has the run's deadline pass as soon as `cut` is set: a host call that waited meanwhile
    /// ends the run, so the guest never acts on an answer that is missing only because of it.
    #[must_use]
    pub fn with_cut(mut self, cut: Arc<AtomicBool>) -> Self {
        self.cut = Some(cut);
        self
    }

    /// Makes the run an attempt: any trap ends it for its embedder to discard and run again in
    /// full. It traps at its first host call from `until` on, and at any that may wait or
    /// costs much more than its fuel, before that call does anything.
    #[must_use]
    pub fn with_attempt(mut self, until: Instant) -> Self {
        self.attempt = Some(until);
        self
    }

    /// Records what the run reads, for a live view: every key `storage_get` asks for and
    /// every range a cursor scans, cut after the last key returned when the scan stopped
    /// early. `finish` puts it on [`Outcome::read_set`].
    #[must_use]
    pub fn with_read_set(self) -> Self {
        *self.read_set.borrow_mut() = Some(ReadSet::default());
        self
    }

    // --- what the engine reads ----------------------------------------------------------

    /// The invocation being run; the engine reads kind, method and args from it.
    #[must_use]
    pub fn invocation(&self) -> &Invocation {
        &self.inv
    }

    /// The fuel the host calls made since the last take owe; the engine takes it out of the
    /// run's fuel as each call returns and ends the run out of fuel when it cannot pay.
    pub fn take_host_fuel(&mut self) -> u64 {
        self.host_fuel.take()
    }

    /// The most range entries held at once by any cursor of this run.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn peak_buffered(&self) -> usize {
        self.peak_buffered.entries
    }

    /// The most bytes of range keys and values held at once by any cursor of this run.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn peak_buffered_bytes(&self) -> usize {
        self.peak_buffered.bytes
    }

    // --- the end of the run ------------------------------------------------------------

    /// The outcome of the run. Anything but `Ok` drops everything the run would have
    /// changed (diff, events, xcalls, started actions, files, compute starts and cancels);
    /// the result, the app log and the HTTP exchanges are kept. A run that met its
    /// deadline in a host call ends `Timeout`, and one that lost a file to node load, or
    /// could not read its state, ends `Unavailable`, whatever the engine reports. `usage.writes` is the core's own count.
    #[must_use]
    pub fn finish(mut self, status: Status, result: Vec<u8>, usage: Usage) -> Outcome {
        let mut read_set = self.read_set.get_mut().take();
        if let Some(set) = &mut read_set {
            for (_, read) in std::mem::take(&mut self.cursor_reads) {
                read.close(set);
            }
        }
        let (status, result) = self.cap_compute_result(status, result);
        let status = if self.timed_out {
            trap(TrapKind::Timeout, WALL_CLOCK_EXCEEDED)
        } else if self.files.unavailable() {
            trap(TrapKind::Unavailable, FILE_UNAVAILABLE)
        } else if self.state_unavailable.get() {
            trap(TrapKind::Unavailable, STATE_UNAVAILABLE)
        } else {
            status
        };
        let ok = status == Status::Ok;
        let stream = if ok {
            self.files.take_stream()
        } else {
            Vec::new()
        };
        let (new_files, joined) = if ok {
            self.files.into_outputs()
        } else {
            (Vec::new(), Vec::new())
        };
        Outcome {
            status,
            result,
            diff: kept(ok, self.overlay.into_diff()),
            events: kept(ok, self.events),
            xcalls: kept(ok, self.xcalls),
            actions: kept(ok, self.started),
            logs: self.logs,
            http: self.http_log,
            new_files,
            joined,
            stream,
            compute_starts: kept(ok, self.starts),
            compute_cancels: kept(ok, self.cancels),
            job_changes: kept(ok, self.job_changes),
            usage: Usage {
                writes: self.writes,
                ..usage
            },
            read_set,
        }
    }

    // --- policy shared by every area -------------------------------------------------

    /// Whether this action is a compute run ([`crate::ComputeCtx`]).
    pub(crate) fn is_compute(&self) -> bool {
        self.inv.compute.is_some()
    }

    /// Invocations that become log entries and may change state: calls, timer ticks,
    /// `init` and xcall deliveries (spec, env API).
    fn is_logged_write(&self) -> bool {
        self.is_logged_call() || self.inv.kind == InvocationKind::Init
    }

    /// The logged writes that run on someone's behalf, not the bundle's: calls, timer ticks
    /// and xcall deliveries. They start actions and send HTTP; `init` does neither.
    fn is_logged_call(&self) -> bool {
        matches!(
            self.inv.kind,
            InvocationKind::Call | InvocationKind::Timer | InvocationKind::XcallDeliver
        )
    }

    /// The refusal of `what` in this kind of invocation.
    fn denied(&self, what: &str) -> HostDenied {
        HostDenied::new(format!("{what} is not allowed in {:?}", self.inv.kind))
    }

    // --- fuel --------------------------------------------------------------------------

    /// Adds `fuel` to what the run owes for host work.
    fn burn(&self, fuel: u64) {
        self.host_fuel
            .set(self.host_fuel.get().saturating_add(fuel));
    }

    /// `base` plus `bytes` bytes.
    fn burn_call(&self, base: u64, bytes: usize) {
        self.burn(base.saturating_add(per_byte(bytes)));
    }

    /// The bytes a call was handed, owed before it checks anything.
    fn burn_bytes(&self, bytes: usize) {
        self.burn(per_byte(bytes));
    }

    /// Charges the bytes of an answer a call got back from another app or the node, and
    /// hands it on.
    fn answered(&self, answer: Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
        self.burn_bytes(answer.as_ref().map_or_else(String::len, Vec::len));
        answer
    }

    // --- an attempt --------------------------------------------------------------------

    /// What the engine asks before every host call: refused once an attempt's time is up.
    ///
    /// # Errors
    /// The run is an attempt and its time is up.
    pub fn begin_call(&self) -> Result<(), HostDenied> {
        match self.attempt {
            Some(until) if Instant::now() >= until => Err(HostDenied::new(ATTEMPT_OVER)),
            _ => Ok(()),
        }
    }

    /// What a host call that may wait, or costs much more than its fuel, asks first.
    ///
    /// # Errors
    /// The run is an attempt.
    pub fn begin_heavy_call(&self) -> Result<(), HostDenied> {
        match self.attempt {
            Some(_) => Err(HostDenied::new(ATTEMPT_OVER)),
            None => Ok(()),
        }
    }

    // --- the deadline ------------------------------------------------------------------

    /// `HostDenied` once the deadline has passed or the run is cut, and the run marked timed out.
    fn within_deadline(&mut self) -> Result<(), HostDenied> {
        let cut = (self.cut.as_ref()).is_some_and(|c| c.load(Ordering::Acquire));
        if cut || self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.timed_out = true;
            return Err(HostDenied::new(WALL_CLOCK_EXCEEDED));
        }
        Ok(())
    }

    /// Runs `wait`, a host call that may block, within the run's deadline
    /// ([`Self::with_deadline`]): refused if the deadline passed before, denied if it
    /// passed while waiting.
    fn blocking<T>(&mut self, wait: impl FnOnce(&Self) -> T) -> Result<T, HostDenied> {
        self.begin_heavy_call()?;
        self.within_deadline()?;
        let answer = wait(self);
        self.within_deadline()?;
        Ok(answer)
    }

    // --- live views --------------------------------------------------------------------

    /// Notes, while recording, what the run read besides its own state
    /// ([`ReadSet::system_reads`], [`ReadSet::reads_blobs`], [`ReadSet::reads_clock`],
    /// [`ReadSet::reads_caller`]).
    fn note(&self, f: impl FnOnce(&mut ReadSet)) {
        if let Some(set) = self.read_set.borrow_mut().as_mut() {
            f(set);
        }
    }

    /// Marks the read set, while recording, as unable to stand for what the run read.
    fn give_up_read_set(&self, reason: &str) {
        self.note(|set| set.give_up(reason.to_owned()));
    }
}

/// A trap of `kind` with a fixed `detail`.
fn trap(kind: TrapKind, detail: &str) -> Status {
    Status::Trap {
        kind,
        detail: detail.to_owned(),
    }
}

/// `items` if the run ended `Ok`, else nothing: a failed run changes nothing.
fn kept<T>(ok: bool, items: Vec<T>) -> Vec<T> {
    if ok {
        items
    } else {
        Vec::new()
    }
}

/// The SHA-256 of a call's arguments: what tells two calls of one method apart.
fn args_hash(args: &[u8]) -> Vec<u8> {
    Sha256::digest(args).to_vec()
}

/// Counts one more call under `key` and returns how many came before it: the occurrence
/// that keys a retried call to the same answer.
fn next_occurrence<K: Ord>(counts: &mut BTreeMap<K, u32>, key: K) -> u32 {
    let count = counts.entry(key).or_insert(0);
    let occurrence = *count;
    *count += 1;
    occurrence
}
